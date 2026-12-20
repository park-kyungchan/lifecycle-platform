//! Apollo-grade unified continuous delivery planner (`ap deliver plan`):
//! grounded in Palantir Apollo Core (`plans-and-constraints`, `release-channels`,
//! `recalling-releases/roll-off-strategies`, `detached-mode`).
//!
//! Pure constraint evaluation, spoke-mode deferral (`Connected | Intermittent | Detached`),
//! post-install `HealthGate` + `AutoRecall`, and optional `GoogleCloudHook` metadata —
//! zero external crate dependencies.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Minimum free disk space required before executing a release/rollback plan (10 GiB = 10,240 MiB).
pub const DISK_FLOOR_MIB: u64 = 10_240;
/// Soft dispatch floor for new waves/leads (12 GiB = 12,288 MiB), reserving a 2 GiB emergency buffer
/// above `DISK_FLOOR_MIB` so install/rollback never deadlocks (`Carbon Section E #3`).
pub const DISPATCH_DISK_FLOOR_MIB: u64 = 12_288;

/// Connectivity posture of a deployment spoke (Apollo Detached / Intermittent / Connected modes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpokeMode {
    Connected,
    Intermittent,
    Detached,
}

impl SpokeMode {
    /// Local PC and on-demand cloud spokes default to `Intermittent`
    /// (`palantir/docs/apollo/managing-environments/environment-connection-settings.md:37-46`);
    /// always-on VPS spokes default to `Connected`.
    pub fn default_for_spoke(spoke: &str) -> Self {
        let lower = spoke.to_ascii_lowercase();
        if lower == "pc"
            || lower.starts_with("pc-")
            || lower.starts_with("local-pc")
            || lower == "cloud"
            || lower.starts_with("cloud-")
            || lower.starts_with("gce-")
        {
            Self::Intermittent
        } else {
            Self::Connected
        }
    }
}

/// Planned action for a release target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanAction {
    Install,
    Upgrade,
    Rollback,
    NoOp,
}

/// Resolution status of a computed `ReleasePlan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Planned,
    Blocked,
    Deferred,
}

/// Optional Google Cloud deployment/backup hook metadata (no-op when absent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GoogleCloudHook {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gcs_backup_bucket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_registry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_build_project: Option<String>,
}

impl GoogleCloudHook {
    pub fn is_active(&self) -> bool {
        self.gcs_backup_bucket.is_some()
            || self.artifact_registry.is_some()
            || self.cloud_build_project.is_some()
    }
}

/// Observed post-merge CI check status for delivery planning (`specs/ap/deliver.md` R86).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiCheckStatus {
    Passed,
    Pending,
    Failed,
    Unverified,
}

/// Named constraint kinds evaluated by `ConstraintCheck`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintKind {
    DiskFloor,
    ManualSuppression,
    AutoSuppression,
    SchemaCompat,
    ProductDependency,
    SpokeReachability,
    WriteSetConflict,
    SchemaFreeze,
    HostCapacity,
    QuotaFloor,
    AuthorizationHold,
    CiCheck,
}

/// Transparent record of a constraint blocking a `ReleasePlan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockingConstraint {
    pub kind: ConstraintKind,
    pub code: String,
    pub detail: String,
    pub bypassable_by_rollback: bool,
}

/// Upstream product dependency version requirement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductDependency {
    pub product: String,
    pub required_commit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_commit: Option<String>,
}

/// Input request to `ap deliver plan` and `ConstraintCheck::evaluate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanRequest {
    pub product: String,
    #[serde(default = "default_channel")]
    pub channel: String,
    pub spoke: String,
    #[serde(default)]
    pub spoke_mode: Option<SpokeMode>,
    #[serde(default = "default_true")]
    pub spoke_reachable: bool,
    #[serde(default)]
    pub from_commit: Option<String>,
    pub to_commit: String,
    #[serde(default)]
    pub rollback: bool,
    #[serde(default)]
    pub available_disk_mib: Option<u64>,
    #[serde(default)]
    pub manual_suppression: Option<String>,
    #[serde(default)]
    pub auto_suppression: Option<String>,
    #[serde(default)]
    pub from_schema_version: Option<u64>,
    #[serde(default)]
    pub to_schema_version: Option<u64>,
    #[serde(default)]
    pub dependencies: Vec<ProductDependency>,
    #[serde(default)]
    pub google_cloud_hook: Option<GoogleCloudHook>,
    /// Minimum `from_schema_version` bump constraint: when `to_schema_version > from_schema_version`
    /// on a PG17 store, Wave 16 `16.0b` pre-migration backup capability (`pre_migration_backup_ready`)
    /// MUST be verified (SF-8) and pre-migration hold must pause writers.
    #[serde(default)]
    pub pre_migration_backup_ready: Option<bool>,
    #[serde(default)]
    pub pre_migration_hold_active: Option<bool>,
    #[serde(default)]
    pub health_probes: Option<Vec<ProbeResult>>,
    /// Observed post-merge CI status (`Passed | Pending | Failed | Unverified`, `specs/ap/deliver.md` R86).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_check_status: Option<CiCheckStatus>,
    /// Optional offline deliver state directory containing `last.json` (fallback: `AP_DELIVER_STATE`, E-8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_state_dir: Option<String>,
}

fn default_channel() -> String {
    "release".to_owned()
}

fn default_true() -> bool {
    true
}

/// Explicit Apollo release plan produced by `ConstraintCheck::evaluate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleasePlan {
    pub product: String,
    pub channel: String,
    pub spoke: String,
    pub spoke_mode: SpokeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_commit: Option<String>,
    pub to_commit: String,
    pub action: PlanAction,
    pub status: PlanStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defer_reason: Option<String>,
    pub blocking_constraints: Vec<BlockingConstraint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bypassed_constraints: Vec<String>,
    pub health_commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_cloud_hook: Option<GoogleCloudHook>,
}

/// Apollo constraint evaluator.
pub struct ConstraintCheck;

impl ConstraintCheck {
    /// Evaluate all release constraints and spoke connectivity to build a transparent `ReleasePlan`.
    pub fn evaluate(req: &PlanRequest) -> ReleasePlan {
        let spoke_mode = req
            .spoke_mode
            .unwrap_or_else(|| SpokeMode::default_for_spoke(&req.spoke));

        let action = if req.rollback {
            PlanAction::Rollback
        } else {
            match req.from_commit.as_deref() {
                None | Some("") => PlanAction::Install,
                Some(from) if from == req.to_commit => PlanAction::NoOp,
                Some(_) => PlanAction::Upgrade,
            }
        };

        let health_commands = HealthGate::default_commands_for(&req.product);
        let google_cloud_hook = req
            .google_cloud_hook
            .clone()
            .filter(GoogleCloudHook::is_active);

        let mut blocking = Vec::new();
        let mut bypassed = Vec::new();

        // 1. DiskFloor (>= 10240 MiB): applies to any state-mutating plan.
        if action != PlanAction::NoOp
            && let Some(avail) = req.available_disk_mib
            && avail < DISK_FLOOR_MIB
        {
            blocking.push(BlockingConstraint {
                kind: ConstraintKind::DiskFloor,
                code: "disk_floor_unmet".to_owned(),
                detail: format!(
                    "available disk {avail} MiB is below required floor {DISK_FLOOR_MIB} MiB"
                ),
                bypassable_by_rollback: false,
            });
        }

        // 2. ManualSuppression: NEVER bypassed, not even by rollback!
        if let Some(reason) = req
            .manual_suppression
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            blocking.push(BlockingConstraint {
                kind: ConstraintKind::ManualSuppression,
                code: "manual_suppression_active".to_owned(),
                detail: format!("manual suppression active: {reason}"),
                bypassable_by_rollback: false,
            });
        }

        // 3. AutoSuppression: bypassable ONLY by Rollback (Apollo plans-and-constraints.md:86).
        if let Some(reason) = req
            .auto_suppression
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            if action == PlanAction::Rollback {
                bypassed.push(format!("auto_suppression_bypassed_by_rollback:{reason}"));
            } else {
                blocking.push(BlockingConstraint {
                    kind: ConstraintKind::AutoSuppression,
                    code: "auto_suppression_active".to_owned(),
                    detail: format!("automatic suppression active: {reason}"),
                    bypassable_by_rollback: true,
                });
            }
        }

        // 4. SchemaCompat: refuse rollback across a schema version bump, AND refuse forward downgrade,
        //    AND enforce Wave 16 16.0b pre-migration backup readiness on any forward schema bump (SF-8).
        if action == PlanAction::Rollback
            && let (Some(from_ver), Some(to_ver)) = (req.from_schema_version, req.to_schema_version)
            && from_ver != to_ver
        {
            blocking.push(BlockingConstraint {
                kind: ConstraintKind::SchemaCompat,
                code: "schema_rollback_forbidden".to_owned(),
                detail: format!(
                    "cannot rollback across schema bump (installed v{from_ver} -> target v{to_ver})"
                ),
                bypassable_by_rollback: false,
            });
        }
        if action != PlanAction::Rollback
            && let (Some(from_ver), Some(to_ver)) = (req.from_schema_version, req.to_schema_version)
        {
            if to_ver < from_ver {
                blocking.push(BlockingConstraint {
                    kind: ConstraintKind::SchemaCompat,
                    code: "schema_downgrade_forbidden".to_owned(),
                    detail: format!(
                        "forward-only schema: cannot downgrade v{from_ver} -> v{to_ver}"
                    ),
                    bypassable_by_rollback: false,
                });
            } else if to_ver > from_ver {
                if req.pre_migration_backup_ready != Some(true) {
                    blocking.push(BlockingConstraint {
                        kind: ConstraintKind::SchemaCompat,
                        code: "wave16_16_0b_backup_unready".to_owned(),
                        detail: format!(
                            "schema bump v{from_ver} -> v{to_ver} requires Wave 16 16.0b pre-migration PG17 backup probe ready"
                        ),
                        bypassable_by_rollback: false,
                    });
                }
                if req.pre_migration_hold_active != Some(true) {
                    blocking.push(BlockingConstraint {
                        kind: ConstraintKind::SchemaFreeze,
                        code: "pre_migration_hold_missing".to_owned(),
                        detail: format!(
                            "schema bump v{from_ver} -> v{to_ver} requires pre-migration hold pausing archive hook, auto-prune, and pg_dump"
                        ),
                        bypassable_by_rollback: false,
                    });
                }
            }
        }

        // 5. ProductDependency: every declared upstream dependency must match its required commit.
        for dep in &req.dependencies {
            if dep.installed_commit.as_deref() != Some(dep.required_commit.as_str()) {
                let got = dep.installed_commit.as_deref().unwrap_or("absent");
                blocking.push(BlockingConstraint {
                    kind: ConstraintKind::ProductDependency,
                    code: "product_dependency_unmet".to_owned(),
                    detail: format!(
                        "dependency {} requires {} (installed: {})",
                        dep.product, dep.required_commit, got
                    ),
                    bypassable_by_rollback: false,
                });
            }
        }

        // 5.5. CiCheck: fail-closed on non-passing post-merge CI for forward plans; rollback bypasses (Apollo L48, R86).
        if let Some(ci) = req.ci_check_status {
            match (action, ci) {
                (
                    PlanAction::Rollback,
                    CiCheckStatus::Pending | CiCheckStatus::Failed | CiCheckStatus::Unverified,
                ) => {
                    bypassed.push("ci_check".to_owned());
                }
                (PlanAction::NoOp, _) | (_, CiCheckStatus::Passed) => {}
                (_, CiCheckStatus::Pending) => blocking.push(BlockingConstraint {
                    kind: ConstraintKind::CiCheck,
                    code: "deliver_ci_pending".to_owned(),
                    detail: "post-merge CI check is pending".to_owned(),
                    bypassable_by_rollback: true,
                }),
                (_, CiCheckStatus::Failed) => blocking.push(BlockingConstraint {
                    kind: ConstraintKind::CiCheck,
                    code: "deliver_ci_failed".to_owned(),
                    detail: "post-merge CI check failed".to_owned(),
                    bypassable_by_rollback: true,
                }),
                (_, CiCheckStatus::Unverified) => blocking.push(BlockingConstraint {
                    kind: ConstraintKind::CiCheck,
                    code: "deliver_ci_unverified".to_owned(),
                    detail: "post-merge CI check could not be verified".to_owned(),
                    bypassable_by_rollback: true,
                }),
            }
        }

        // 6. Spoke reachability & mode posture:
        //    - Blocking safety constraints (e.g. manual suppression, schema compat) still report Blocked.
        //    - Otherwise, unreachable Intermittent/Detached spokes cleanly yield Deferred (never fatal!).
        //    - Unreachable Connected spokes yield Blocked.
        let (status, defer_reason) = if !blocking.is_empty() {
            (PlanStatus::Blocked, None)
        } else if !req.spoke_reachable {
            match spoke_mode {
                SpokeMode::Intermittent => (
                    PlanStatus::Deferred,
                    Some("spoke_intermittent_offline".to_owned()),
                ),
                SpokeMode::Detached => (
                    PlanStatus::Deferred,
                    Some("spoke_detached_bundle_pending".to_owned()),
                ),
                SpokeMode::Connected => {
                    blocking.push(BlockingConstraint {
                        kind: ConstraintKind::SpokeReachability,
                        code: "spoke_unreachable".to_owned(),
                        detail: format!("connected spoke {} is unreachable", req.spoke),
                        bypassable_by_rollback: false,
                    });
                    (PlanStatus::Blocked, None)
                }
            }
        } else if spoke_mode == SpokeMode::Detached && action != PlanAction::NoOp {
            (
                PlanStatus::Deferred,
                Some("spoke_detached_airgap_export".to_owned()),
            )
        } else {
            (PlanStatus::Planned, None)
        };

        ReleasePlan {
            product: req.product.clone(),
            channel: req.channel.clone(),
            spoke: req.spoke.clone(),
            spoke_mode,
            from_commit: req.from_commit.clone(),
            to_commit: req.to_commit.clone(),
            action,
            status,
            defer_reason,
            blocking_constraints: blocking,
            bypassed_constraints: bypassed,
            health_commands,
            google_cloud_hook,
        }
    }
}

/// Result of one post-install smoke probe command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeResult {
    pub command: String,
    pub exit_code: i32,
    #[serde(default)]
    pub summary: String,
}

/// Post-install AutoRecall verdict produced by `HealthGate` / `AutoRecall`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecallDecision {
    pub product: String,
    pub recalled: bool,
    pub action: PlanAction,
    pub auto_suppress: bool,
    pub failed_probes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Post-install health gate that evaluates smoke probes per product.
pub struct HealthGate;

impl HealthGate {
    /// Default post-install health probe commands for known platform products.
    pub fn default_commands_for(product: &str) -> Vec<String> {
        match product {
            "lifecycle-platform" => vec![
                "ap policy check".to_owned(),
                "ont describe".to_owned(),
                "ap status --brief".to_owned(),
                // The host's PostgreSQL with pgvector (deploy/ap-pg.service): answers, has vector, loopback only.
                "scripts/ap-pg probe".to_owned(),
            ],
            "academy-platform" => vec!["scripts/deliver-host.sh".to_owned()],
            "lifecycle-corpus" => vec!["./check".to_owned()],
            _ => vec!["ap status --brief".to_owned()],
        }
    }

    /// Evaluate observed probe outcomes and decide whether to auto-recall the release.
    pub fn evaluate(product: &str, probes: &[ProbeResult]) -> RecallDecision {
        AutoRecall::decide(product, probes)
    }
}

/// Apollo automatic recall & suppression trigger on failed health gates.
pub struct AutoRecall;

impl AutoRecall {
    pub fn decide(product: &str, probes: &[ProbeResult]) -> RecallDecision {
        if probes.is_empty() {
            return RecallDecision {
                product: product.to_owned(),
                recalled: true,
                action: PlanAction::Rollback,
                auto_suppress: true,
                failed_probes: vec!["<no_probes_executed>".to_owned()],
                reason: Some("health gate received zero probe results".to_owned()),
            };
        }
        let failed: Vec<String> = probes
            .iter()
            .filter(|p| p.exit_code != 0)
            .map(|p| {
                if p.summary.trim().is_empty() {
                    format!("{} (exit {})", p.command, p.exit_code)
                } else {
                    format!("{} (exit {}): {}", p.command, p.exit_code, p.summary.trim())
                }
            })
            .collect();
        if failed.is_empty() {
            RecallDecision {
                product: product.to_owned(),
                recalled: false,
                action: PlanAction::NoOp,
                auto_suppress: false,
                failed_probes: Vec::new(),
                reason: None,
            }
        } else {
            let reason = format!(
                "{} of {} post-install health probes failed for {}",
                failed.len(),
                probes.len(),
                product
            );
            RecallDecision {
                product: product.to_owned(),
                recalled: true,
                action: PlanAction::Rollback,
                auto_suppress: true,
                failed_probes: failed,
                reason: Some(reason),
            }
        }
    }
}

/// Validate a `PlanRequest` before evaluation.
fn validate_request(req: &PlanRequest) -> Result<(), &'static str> {
    if req.product.trim().is_empty() || req.product.len() > 128 {
        return Err("product");
    }
    if req.channel.trim().is_empty() || req.channel.len() > 64 {
        return Err("channel");
    }
    if req.spoke.trim().is_empty() || req.spoke.len() > 128 {
        return Err("spoke");
    }
    if req.to_commit.trim().is_empty() || req.to_commit.len() > 128 {
        return Err("to_commit");
    }
    Ok(())
}

/// Read `ci_check_status` offline from `<state_dir>/last.json` (zero network calls, E-8).
/// Only evidence whose `tip` matches `to_commit` is accepted; stale/mismatched `tip` yields `None`.
fn read_ci_check_status_from_state_dir(state_dir: &str, to_commit: &str) -> Option<CiCheckStatus> {
    let path = std::path::Path::new(state_dir).join("last.json");
    let bytes = std::fs::read(path).ok()?;
    let last: Value = serde_json::from_slice(&bytes).ok()?;
    if last.get("tip").and_then(Value::as_str) != Some(to_commit) {
        return None;
    }
    if last.get("end").and_then(Value::as_str) == Some("refused") {
        match last.get("code").and_then(Value::as_str) {
            Some("deliver_ci_pending") => return Some(CiCheckStatus::Pending),
            Some("deliver_ci_failed") => return Some(CiCheckStatus::Failed),
            Some("deliver_ci_unverified") => return Some(CiCheckStatus::Unverified),
            _ => {}
        }
    }
    if last
        .get("ci_gate")
        .and_then(|g| g.get("state"))
        .and_then(Value::as_str)
        == Some("passed")
    {
        return Some(CiCheckStatus::Passed);
    }
    None
}

/// Execute `ap deliver plan < request.json`: evaluates constraints (and optional post-install
/// health probes) and returns `(json_record, exit_code)`.
///
/// Exit codes:
/// - `0`: `Planned` or `Deferred` (intermittent/detached offline is NEVER a fatal error)
/// - `3`: `Blocked` (or `health_gate.recalled == true`)
/// - `2`: `invalid_input`
pub fn plan_request(bytes: &[u8]) -> (Value, u8) {
    // F4-2: Probe ont PG DDL capability at the entry of plan_request before any `ont pg` call.
    let pg_status = probe_pg_ddl_for_plan();
    let mut req: PlanRequest = match serde_json::from_slice(bytes) {
        Ok(r) => r,
        Err(_) => {
            return (
                json!({"end": "refused", "code": "invalid_input", "detail": {"field": "stdin"}}),
                2,
            );
        }
    };
    if let Err(field) = validate_request(&req) {
        return (
            json!({"end": "refused", "code": "invalid_input", "detail": {"field": field}}),
            2,
        );
    }
    if req.ci_check_status.is_none()
        && let Some(dir) = req
            .deliver_state_dir
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| {
                std::env::var("AP_DELIVER_STATE")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
    {
        req.ci_check_status = read_ci_check_status_from_state_dir(&dir, &req.to_commit);
    }
    let plan = ConstraintCheck::evaluate(&req);
    let recall = req
        .health_probes
        .as_deref()
        .map(|probes| HealthGate::evaluate(&req.product, probes));
    let exit = if plan.status == PlanStatus::Blocked || recall.as_ref().is_some_and(|r| r.recalled)
    {
        3
    } else {
        0
    };
    let mut out = serde_json::to_value(&plan).unwrap_or_else(|_| json!({}));
    if let Some(obj) = out.as_object_mut() {
        if let Some(r) = recall
            && let Ok(rv) = serde_json::to_value(r)
        {
            obj.insert("health_gate".to_owned(), rv);
        }
        if let Some(pg_s) = pg_status {
            obj.insert("pg_ddl".to_owned(), pg_s);
        }
    }
    (out, exit)
}

fn summarize_check_ddl(parsed: &Value) -> Value {
    let held = parsed
        .get("hold_auto_reactivate")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ok = parsed.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let phase = parsed
        .get("phase")
        .and_then(Value::as_str)
        .unwrap_or("legacy_v0");
    let pack_upgrade_required = parsed
        .get("pack_upgrade_required")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let pack_version_newer = parsed
        .get("pack_version_newer")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let skip_env = std::env::var("ONT_SKIP_ENGINE_INDEX_RECONCILE")
        .ok()
        .as_deref()
        == Some("1");
    let engine_indexes_ok = parsed.get("engine_indexes_ok").and_then(Value::as_bool);
    let reconcile_step = if skip_env {
        "skipped_by_env"
    } else if engine_indexes_ok.is_none() {
        "capability_unknown"
    } else if engine_indexes_ok == Some(false) {
        "reconcile_pending"
    } else {
        "always_on_activate"
    };
    json!({
        "phase": phase,
        "ok": ok,
        "pg_ddl_pending": (!ok && !held) || pack_upgrade_required || pack_version_newer,
        "pg_ddl_held_legacy": held,
        "hot_pack_version": parsed.get("hot_pack_version"),
        "expected_hot_pack_version": parsed.get("expected_hot_pack_version"),
        "rollback_reason": parsed.get("rollback_reason"),
        "target_pack_version": parsed.get("target_pack_version"),
        "pack_upgrade_required": pack_upgrade_required,
        "pack_version_newer": pack_version_newer,
        "installed_ddl_digest": parsed.get("installed_ddl_digest"),
        "expected_ddl_digest": parsed.get("expected_ddl_digest"),
        "engine_indexes_ok": engine_indexes_ok,
        "engine_indexes": parsed.get("engine_indexes"),
        "engine_index_reconcile": reconcile_step,
    })
}

fn probe_pg_ddl_for_plan() -> Option<Value> {
    let store_dir = std::env::var("ONT_STORE_DIR")
        .unwrap_or_else(|_| "/var/lib/ontology-platform/ont/v2".to_owned());
    let marker = std::path::Path::new(&store_dir).join("backend.json");
    let bytes = std::fs::read(&marker).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    if v.get("backend").and_then(Value::as_str) != Some("postgresql") {
        return None;
    }
    let ont_dir =
        std::env::var("ONT_INSTALL_BIN_DIR").unwrap_or_else(|_| "/usr/local/bin".to_owned());
    let ont = format!("{ont_dir}/ont");
    let help = std::process::Command::new(&ont).arg("help").output().ok()?;
    let help_text = String::from_utf8_lossy(&help.stdout);
    if !crate::deliver::help_lists_pg_check_ddl(&help_text) {
        return Some(json!({
            "result": "held_legacy",
            "mode": "engine_lacks_pg",
            "readback": "legacy_smoke",
            "pg_ddl_pending": false,
            "pg_ddl_held_legacy": true,
        }));
    }
    let mut domains = serde_json::Map::new();
    match std::process::Command::new(&ont)
        .args([
            "pg",
            "check-ddl",
            "--sql-store",
            &store_dir,
            "--domain",
            "work",
        ])
        .output()
    {
        Ok(out) => match serde_json::from_slice::<Value>(&out.stdout) {
            Ok(parsed) => {
                domains.insert("work".to_owned(), summarize_check_ddl(&parsed));
            }
            Err(_) => {
                domains.insert(
                    "work".to_owned(),
                    json!({"ok": false, "pg_ddl_pending": true, "error": "invalid_check_ddl_json"}),
                );
            }
        },
        Err(_) => {
            domains.insert(
                "work".to_owned(),
                json!({"ok": false, "pg_ddl_pending": true, "error": "probe_failed"}),
            );
        }
    }
    let corpus_bin = format!("{ont_dir}/ont-pg-corpus");
    let corpus_cap = match std::process::Command::new("timeout")
        .args(["10", &corpus_bin, "help"])
        .output()
    {
        Ok(out) => crate::deliver::classify_corpus_help(
            out.status.code(),
            &String::from_utf8_lossy(&out.stdout),
            &String::from_utf8_lossy(&out.stderr),
        ),
        Err(_) => crate::deliver::CorpusDdlCap::Failed,
    };
    match corpus_cap {
        crate::deliver::CorpusDdlCap::Ready => {}
        crate::deliver::CorpusDdlCap::Legacy => {
            domains.insert(
                "corpus".to_owned(),
                json!({
                    "ok": false,
                    "pg_ddl_pending": false,
                    "pg_ddl_held_legacy": true,
                    "mode": "corpus_lacks_pg_ddl",
                }),
            );
            return Some(Value::Object(domains));
        }
        crate::deliver::CorpusDdlCap::Failed => {
            domains.insert(
                "corpus".to_owned(),
                json!({
                    "ok": false,
                    "pg_ddl_pending": true,
                    "error": "corpus_probe_failed",
                }),
            );
            return Some(Value::Object(domains));
        }
    }
    match std::process::Command::new("docker")
        .args(["inspect", "ap-pg", "--format", "{{.Config.Image}}"])
        .output()
    {
        Ok(img_out) if img_out.status.success() => {
            let img = String::from_utf8_lossy(&img_out.stdout).trim().to_owned();
            if img.is_empty() {
                domains.insert(
                    "corpus".to_owned(),
                    json!({"ok": false, "pg_ddl_pending": true, "error": "empty_pg_image"}),
                );
            } else {
                match std::process::Command::new("docker")
                    .args([
                        "run",
                        "--rm",
                        "--network",
                        "none",
                        "--user",
                        "999:999",
                        "-v",
                        "/run/ap-pg/socket:/var/run/postgresql",
                        "-v",
                        &format!("{ont_dir}/ont-pg-corpus:/usr/local/bin/ont-pg-corpus:ro"),
                        &img,
                        "/usr/local/bin/ont-pg-corpus",
                        "check-ddl",
                        "--pg-socket-dir",
                        "/var/run/postgresql",
                        "--pg-port",
                        "5432",
                        "--pg-database",
                        "corpus",
                        "--pg-user",
                        "postgres",
                        "--pg-schema",
                        "corpus",
                        "--domain",
                        "corpus",
                        "--reader-role",
                        "corpus_reader",
                    ])
                    .output()
                {
                    Ok(out) => match serde_json::from_slice::<Value>(&out.stdout) {
                        Ok(parsed) => {
                            domains.insert("corpus".to_owned(), summarize_check_ddl(&parsed));
                        }
                        Err(_) => {
                            domains.insert(
                                "corpus".to_owned(),
                                json!({"ok": false, "pg_ddl_pending": true, "error": "invalid_check_ddl_json"}),
                            );
                        }
                    },
                    Err(_) => {
                        domains.insert(
                            "corpus".to_owned(),
                            json!({"ok": false, "pg_ddl_pending": true, "error": "probe_failed"}),
                        );
                    }
                }
            }
        }
        _ => {
            domains.insert(
                "corpus".to_owned(),
                json!({"ok": false, "pg_ddl_pending": true, "error": "docker_inspect_failed"}),
            );
        }
    }
    Some(Value::Object(domains))
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: specs/ap/deliver.md#R62
    #[test]
    fn cloud_spoke_defaults_to_intermittent_and_offline_defers() {
        assert_eq!(
            SpokeMode::default_for_spoke("cloud"),
            SpokeMode::Intermittent
        );
        assert_eq!(
            SpokeMode::default_for_spoke("cloud-gce"),
            SpokeMode::Intermittent
        );
        assert_eq!(
            SpokeMode::default_for_spoke("gce-checks"),
            SpokeMode::Intermittent
        );
        assert_eq!(SpokeMode::default_for_spoke("vps"), SpokeMode::Connected);

        let body = json!({
            "product": "ont",
            "spoke": "cloud",
            "spoke_reachable": false,
            "to_commit": "1111111111111111111111111111111111111111"
        })
        .to_string();
        let (out, exit) = plan_request(body.as_bytes());
        assert_eq!(exit, 0, "{out}");
        assert_eq!(out["spoke_mode"], "intermittent", "{out}");
        assert_eq!(out["status"], "deferred", "{out}");
        assert_eq!(out["defer_reason"], "spoke_intermittent_offline", "{out}");
        assert_eq!(out["blocking_constraints"], json!([]), "{out}");
    }

    #[test]
    fn summarize_check_ddl_includes_pack_upgrade_and_downgrade_fields() {
        let up = summarize_check_ddl(&json!({
            "phase": "active",
            "ok": false,
            "hold_auto_reactivate": false,
            "hot_pack_version": 1,
            "expected_hot_pack_version": 2,
            "rollback_reason": null,
            "target_pack_version": null,
            "pack_upgrade_required": true,
            "pack_version_newer": false,
            "installed_ddl_digest": "aa",
            "expected_ddl_digest": "bb"
        }));
        assert_eq!(up["pg_ddl_pending"], true);
        assert_eq!(up["pack_upgrade_required"], true);
        assert_eq!(up["pack_version_newer"], false);
        assert_eq!(up["hot_pack_version"], 1);
        assert_eq!(up["expected_hot_pack_version"], 2);

        let down = summarize_check_ddl(&json!({
            "phase": "active",
            "ok": true,
            "hold_auto_reactivate": false,
            "hot_pack_version": 3,
            "expected_hot_pack_version": 2,
            "rollback_reason": null,
            "target_pack_version": null,
            "pack_upgrade_required": false,
            "pack_version_newer": true
        }));
        assert_eq!(down["pg_ddl_pending"], true);
        assert_eq!(down["pack_version_newer"], true);
    }

    // spec: specs/ap/deliver.md#R86
    #[test]
    fn r86_ci_check_constraint_and_rollback_bypass() {
        let base = |ci_check_status, rollback, from_commit| PlanRequest {
            product: "lifecycle-platform".to_owned(),
            channel: "release".to_owned(),
            spoke: "vps".to_owned(),
            spoke_mode: None,
            spoke_reachable: true,
            from_commit,
            to_commit: "2222222222222222222222222222222222222222".to_owned(),
            rollback,
            available_disk_mib: Some(DISK_FLOOR_MIB + 1024),
            manual_suppression: None,
            auto_suppression: None,
            from_schema_version: Some(59),
            to_schema_version: Some(59),
            dependencies: Vec::new(),
            google_cloud_hook: None,
            pre_migration_backup_ready: None,
            pre_migration_hold_active: None,
            health_probes: None,
            ci_check_status,
            deliver_state_dir: None,
        };
        let from = Some("1111111111111111111111111111111111111111".to_owned());

        for status in [None, Some(CiCheckStatus::Passed)] {
            let plan = ConstraintCheck::evaluate(&base(status, false, from.clone()));
            assert_eq!(plan.status, PlanStatus::Planned);
            assert!(plan.blocking_constraints.is_empty());
        }

        for (status, want_code) in [
            (CiCheckStatus::Pending, "deliver_ci_pending"),
            (CiCheckStatus::Failed, "deliver_ci_failed"),
            (CiCheckStatus::Unverified, "deliver_ci_unverified"),
        ] {
            let fwd = ConstraintCheck::evaluate(&base(Some(status), false, from.clone()));
            assert_eq!(fwd.status, PlanStatus::Blocked);
            assert_eq!(fwd.blocking_constraints.len(), 1);
            assert_eq!(fwd.blocking_constraints[0].kind, ConstraintKind::CiCheck);
            assert_eq!(fwd.blocking_constraints[0].code, want_code);
            assert!(fwd.blocking_constraints[0].bypassable_by_rollback);

            let noop = ConstraintCheck::evaluate(&base(
                Some(status),
                false,
                Some("2222222222222222222222222222222222222222".to_owned()),
            ));
            assert_eq!(noop.action, PlanAction::NoOp);
            assert_eq!(noop.status, PlanStatus::Planned);
            assert!(noop.blocking_constraints.is_empty());

            let rb = ConstraintCheck::evaluate(&base(Some(status), true, from.clone()));
            assert_eq!(rb.action, PlanAction::Rollback);
            assert_eq!(rb.status, PlanStatus::Planned);
            assert!(rb.blocking_constraints.is_empty());
            assert_eq!(rb.bypassed_constraints, vec!["ci_check".to_owned()]);
        }
    }

    // spec: specs/ap/deliver.md#R86
    #[test]
    fn r86_plan_request_hydrates_ci_status_offline_from_last_json() {
        let dir = std::env::temp_dir().join(format!(
            "ap-hf2-apollo-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let last = dir.join("last.json");
        let run = |rollback: bool| {
            let body = json!({
                "product": "lifecycle-platform",
                "spoke": "vps",
                "from_commit": "1111111111111111111111111111111111111111",
                "to_commit": "2222222222222222222222222222222222222222",
                "rollback": rollback,
                "deliver_state_dir": dir.to_str().unwrap(),
            })
            .to_string();
            plan_request(body.as_bytes())
        };

        // Missing last.json -> None -> Planned
        let (out, exit) = run(false);
        assert_eq!(exit, 0, "{out}");
        assert_eq!(out["status"], "planned", "{out}");

        // Stale tip in last.json is ignored (does not block a different to_commit).
        std::fs::write(
            &last,
            r#"{"tip":"9999999999999999999999999999999999999999","end":"refused","code":"deliver_ci_failed"}"#,
        )
        .unwrap();
        let (out, exit) = run(false);
        assert_eq!(exit, 0, "{out}");
        assert_eq!(out["status"], "planned", "{out}");

        // Passed (matching tip)
        std::fs::write(
            &last,
            r#"{"tip":"2222222222222222222222222222222222222222","end":"installed","ci_gate":{"state":"passed"}}"#,
        )
        .unwrap();
        let (out, exit) = run(false);
        assert_eq!(exit, 0, "{out}");
        assert_eq!(out["status"], "planned", "{out}");

        // Pending / Failed / Unverified (matching tip)
        for code in [
            "deliver_ci_pending",
            "deliver_ci_failed",
            "deliver_ci_unverified",
        ] {
            std::fs::write(
                &last,
                format!(
                    r#"{{"tip":"2222222222222222222222222222222222222222","end":"refused","code":"{code}"}}"#
                ),
            )
            .unwrap();
            let (out, exit) = run(false);
            assert_eq!(exit, 3, "{code}: {out}");
            assert_eq!(out["status"], "blocked", "{code}: {out}");
            assert_eq!(out["blocking_constraints"][0]["kind"], "ci_check");
            assert_eq!(out["blocking_constraints"][0]["code"], code);
            assert_eq!(
                out["blocking_constraints"][0]["bypassable_by_rollback"],
                true
            );

            let (rb, rb_exit) = run(true);
            assert_eq!(rb_exit, 0, "{code} rollback: {rb}");
            assert_eq!(rb["bypassed_constraints"], json!(["ci_check"]));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
