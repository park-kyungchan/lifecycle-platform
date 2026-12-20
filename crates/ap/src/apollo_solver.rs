//! Shared Apollo 5-Constraint Solver (`apollo_solver`), unifying
//! `deliver_apollo::ConstraintCheck` with orchestrator wave/partition planning,
//! `ReportedState` collection, and `ap orchestrate plan --explain`.
//!
//! Zero external crate dependencies; strictly read-only evaluation.
use crate::deliver_apollo::{
    BlockingConstraint, ConstraintKind, DISK_FLOOR_MIB, DISPATCH_DISK_FLOOR_MIB, PlanAction,
    PlanStatus, SpokeMode,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// Default wave-coalescing debounce window for `deliver-run-on-merge` (P0/rollback bypasses).
pub const DEFAULT_DELIVER_COALESCE_SECONDS: u64 = 180;
/// VPS 2-vCPU load threshold (1.60 = 80% of 2 vCPUs).
pub const VPS_LOAD_THRESHOLD: f64 = 1.60;
/// Canonical schema-freeze lock path written during PG17 soak.
pub const DEFAULT_SCHEMA_FREEZE_PATH: &str = "/var/lib/ontology-platform/ont/v2/schema-freeze.json";

/// Disjoint sequential queue partition key derived deterministically from a wave/unit's write set.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartitionKey {
    Core,
    Content,
    Dashboard,
    Academy,
    Compound(Vec<String>),
}

impl PartitionKey {
    pub fn as_str(&self) -> String {
        match self {
            Self::Core => "repo:lifecycle-platform/core".to_owned(),
            Self::Content => "repo:lifecycle-platform/content".to_owned(),
            Self::Dashboard => "repo:kcpalantir-dashboard".to_owned(),
            Self::Academy => "repo:academy-platform".to_owned(),
            Self::Compound(parts) => format!("compound:[{}]", parts.join("+")),
        }
    }

    /// True only when a partition requires `build.lock` (Rust compile / `ap-deliver` rebuild).
    pub fn requires_build_lock(&self) -> bool {
        match self {
            Self::Core => true,
            Self::Content | Self::Dashboard | Self::Academy => false,
            Self::Compound(parts) => parts.iter().any(|p| p == "repo:lifecycle-platform/core"),
        }
    }

    /// Classify a list of `write_set` path globs into the narrowest disjoint partition.
    /// `kcpalantir-dashboard` and `academy-platform` are dedicated repositories decoupled from
    /// `lifecycle-platform`'s `build.lock`; `lifecycle-platform` itself has two internal
    /// partitions (`core` and `content`, Carbon Section E #2).
    /// Units spanning >=2 partitions receive a fail-closed `Compound` lock.
    pub fn from_write_set(repository: &str, write_set: &[String]) -> Self {
        if repository.contains("academy-platform") {
            return Self::Academy;
        }
        if repository.contains("kcpalantir-dashboard") {
            return Self::Dashboard;
        }
        let mut hit = BTreeSet::new();
        for raw in write_set {
            let p = raw.trim().trim_start_matches("./").trim_start_matches('/');
            if p.is_empty() {
                continue;
            }
            if p.starts_with("content/")
                || p.starts_with("specs/")
                || p.starts_with("docs/")
                || p.starts_with("evals/")
            {
                hit.insert("repo:lifecycle-platform/content".to_owned());
            } else {
                hit.insert("repo:lifecycle-platform/core".to_owned());
            }
        }
        match hit.len() {
            0 => Self::Core,
            1 => match hit.into_iter().next().unwrap_or_default().as_str() {
                "repo:lifecycle-platform/content" => Self::Content,
                _ => Self::Core,
            },
            _ => Self::Compound(hit.into_iter().collect()),
        }
    }
}

/// Active schema-freeze snapshot read from `schema-freeze.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SchemaFreezeState {
    pub active: bool,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soak_until: Option<String>,
    #[serde(default)]
    pub remaining_seconds: u64,
}

/// Fresh host/lock/governance `ReportedState` consumed by the 5-Constraint Apollo Solver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReportedState {
    pub observed_at: String,
    pub vps_root_free_mib: u64,
    pub vps_load_1m: f64,
    pub build_lock_held: bool,
    pub pc_reachable: bool,
    pub pc_mode: SpokeMode,
    pub services_unhealthy: usize,
    pub schema_freeze: SchemaFreezeState,
    #[serde(default)]
    pub active_holds: Vec<String>,
    #[serde(default)]
    pub active_leases: BTreeMap<String, String>,
    /// Write-set paths held strictly by currently active/leased waves or sessions (`SF-03`).
    #[serde(default)]
    pub active_lease_write_sets: BTreeMap<String, Vec<String>>,
    /// Compound-partition drain reservations (`partition_key -> compound_wave_key`, `SF-01`).
    #[serde(default)]
    pub draining_reservations: BTreeMap<String, String>,
    #[serde(default)]
    pub paused_rules: Vec<String>,
    /// Advisory draft overlaps from `sql_write_set_overlap` (never block unleased peers, `SF-03`).
    #[serde(default)]
    pub write_set_overlaps: Vec<String>,
    #[serde(default)]
    pub installed_commits: BTreeMap<String, String>,
    /// Fail-closed read errors encountered while collecting local `ReportedState` (`NIT-02`).
    #[serde(default)]
    pub reported_state_errors: Vec<String>,
}

impl Default for ReportedState {
    fn default() -> Self {
        Self {
            observed_at: "1970-01-01T00:00:00Z".to_owned(),
            vps_root_free_mib: DISPATCH_DISK_FLOOR_MIB,
            vps_load_1m: 0.0,
            build_lock_held: false,
            pc_reachable: true,
            pc_mode: SpokeMode::Intermittent,
            services_unhealthy: 0,
            schema_freeze: SchemaFreezeState::default(),
            active_holds: Vec::new(),
            active_leases: BTreeMap::new(),
            active_lease_write_sets: BTreeMap::new(),
            draining_reservations: BTreeMap::new(),
            paused_rules: Vec::new(),
            write_set_overlaps: Vec::new(),
            installed_commits: BTreeMap::new(),
            reported_state_errors: Vec::new(),
        }
    }
}

impl ReportedState {
    /// Collect live VPS-local `ReportedState` strictly read-only from `/proc`, `statvfs`,
    /// `build.lock`, and `schema-freeze.json`.
    /// `ENOENT` on `schema-freeze.json` means `active: false`; corrupt JSON or I/O errors
    /// record a fail-closed `reported_state_errors` entry (`NIT-02`).
    pub fn collect_local(now_epoch: u64, observed_at: String, freeze_path: &Path) -> Self {
        let mut st = Self {
            observed_at,
            ..Self::default()
        };
        match rustix::fs::statvfs("/") {
            Ok(stat) => {
                let free = (stat.f_bavail as u128).saturating_mul(stat.f_frsize as u128);
                st.vps_root_free_mib = (free / (1024 * 1024)) as u64;
            }
            Err(err) => {
                st.reported_state_errors
                    .push(format!("statvfs_failed:{err}"));
            }
        }
        match fs::read_to_string("/proc/loadavg") {
            Ok(load) => {
                if let Some(first) = load.split_whitespace().next()
                    && let Ok(v) = first.parse::<f64>()
                {
                    st.vps_load_1m = v;
                } else {
                    st.reported_state_errors
                        .push("proc_loadavg_unparseable".to_owned());
                }
            }
            Err(err) => {
                st.reported_state_errors
                    .push(format!("proc_loadavg_unreadable:{err}"));
            }
        }
        if let Ok(file) = fs::OpenOptions::new()
            .read(true)
            .open("/var/lib/agent-platform/build.lock")
        {
            st.build_lock_held = matches!(
                rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive),
                Err(rustix::io::Errno::WOULDBLOCK)
            );
            if !st.build_lock_held {
                let _ = rustix::fs::flock(&file, rustix::fs::FlockOperation::Unlock);
            }
        }
        match fs::read_to_string(freeze_path) {
            Ok(raw) => match serde_json::from_str::<Value>(&raw) {
                Ok(v) if v.is_object() => {
                    let soak_until = match v.get("soak_until") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(s)) => Some(s.to_owned()),
                        Some(_) => {
                            st.reported_state_errors
                                .push("schema_freeze_invalid_soak_until".to_owned());
                            None
                        }
                    };
                    let domains = v["domains"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                    let remaining_seconds = match soak_until.as_deref() {
                        Some(raw_ts) => match crate::watch::epoch(raw_ts) {
                            Some(end) => end.saturating_sub(now_epoch),
                            None => {
                                st.reported_state_errors
                                    .push("schema_freeze_invalid_soak_until".to_owned());
                                0
                            }
                        },
                        None => 0,
                    };
                    st.schema_freeze = SchemaFreezeState {
                        active: remaining_seconds > 0,
                        domains,
                        soak_until,
                        remaining_seconds,
                    };
                }
                Ok(_) => {
                    st.reported_state_errors
                        .push("schema_freeze_not_object".to_owned());
                }
                Err(err) => {
                    st.reported_state_errors
                        .push(format!("schema_freeze_corrupt:{err}"));
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                st.schema_freeze = SchemaFreezeState::default();
            }
            Err(err) => {
                st.reported_state_errors
                    .push(format!("schema_freeze_unreadable:{err}"));
            }
        }
        st
    }
}

/// Compute lexicographically ordered drain reservations for compound waves (`SF-01`).
/// When a compound wave reaches index `0` of its first member partition queue, all of its
/// member partitions are marked `draining_for = <wave_key>` so younger single-partition
/// waves cannot jump ahead and starve the compound wave past the 45m queue-wait breaker.
pub fn compute_drain_reservations(queue: &[(String, String)]) -> BTreeMap<String, String> {
    let mut head_seen: BTreeSet<String> = BTreeSet::new();
    let mut reservations: BTreeMap<String, String> = BTreeMap::new();
    for (wave, partition_key) in queue {
        let mut parts: Vec<String> = atomic_partition_parts(partition_key).into_iter().collect();
        parts.sort();
        if parts.is_empty() {
            continue;
        }
        // Only reserve when NONE of the compound wave's member partitions already has an older
        // queued wave ahead of it (prevents younger compound wave from blocking an older wave!).
        if parts.len() > 1 && parts.iter().all(|p| !head_seen.contains(p)) {
            for p in &parts {
                reservations
                    .entry(p.clone())
                    .or_insert_with(|| wave.clone());
            }
        }
        for p in parts {
            head_seen.insert(p);
        }
    }
    reservations
}

/// Candidate wave/unit submitted to the 5-Constraint Apollo Solver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WavePlanCandidate {
    pub wave: String,
    #[serde(default = "default_repo")]
    pub repository: String,
    #[serde(default)]
    pub write_set: Vec<String>,
    #[serde(default)]
    pub action: PlanActionOverride,
    #[serde(default)]
    pub prefers_pc: bool,
    #[serde(default)]
    pub requires_owner_word: bool,
    #[serde(default)]
    pub owner_word_granted: bool,
    #[serde(default)]
    pub manual_suppression: Option<String>,
    #[serde(default)]
    pub auto_suppression: Option<String>,
    #[serde(default)]
    pub dependencies_installed: Vec<String>,
    #[serde(default)]
    pub required_dependencies: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PlanActionOverride {
    #[default]
    Upgrade,
    Rollback,
}

fn default_repo() -> String {
    "park-kyungchan/lifecycle-platform".to_owned()
}

/// Explainable constraint failure paired with its single concrete `unblock_action`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplainedConstraint {
    pub constraint: String, // C1..C5
    pub blocking: BlockingConstraint,
    pub unblock_action: String,
}

/// Output Plan produced by `OrchestrateConstraintSolver::evaluate_wave`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WavePlan {
    pub wave: String,
    pub partition_key: String,
    pub requires_build_lock: bool,
    pub action: PlanAction,
    pub status: PlanStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defer_reason: Option<String>,
    pub blocking_constraints: Vec<ExplainedConstraint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bypassed_constraints: Vec<String>,
}

fn touches_schema(write_set: &[String]) -> bool {
    write_set.iter().any(|raw| {
        let p = raw.trim().trim_start_matches("./").trim_start_matches('/');
        (p.starts_with("ontology/") && p.ends_with(".schema.json"))
            || p.starts_with("engine/migrations/")
    })
}

fn atomic_partition_parts(key: &str) -> BTreeSet<String> {
    let key = key.split('#').next().unwrap_or(key);
    if let Some(inner) = key
        .strip_prefix("compound:[")
        .and_then(|s| s.strip_suffix(']'))
    {
        inner
            .split('+')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    } else if !key.trim().is_empty() {
        [key.trim().to_owned()].into_iter().collect()
    } else {
        BTreeSet::new()
    }
}

fn paths_overlap(a: &str, b: &str) -> bool {
    let na = a.trim().trim_start_matches("./").trim_start_matches('/');
    let nb = b.trim().trim_start_matches("./").trim_start_matches('/');
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    if na == nb {
        return true;
    }
    let pa = na.trim_end_matches('/');
    let pb = nb.trim_end_matches('/');
    na.ends_with('/') && nb.starts_with(na)
        || nb.ends_with('/') && na.starts_with(nb)
        || nb.starts_with(&format!("{pa}/"))
        || na.starts_with(&format!("{pb}/"))
}

/// Pure deterministic 5-Constraint Apollo Solver (`C1`..`C5`).
pub struct OrchestrateConstraintSolver;

impl OrchestrateConstraintSolver {
    pub fn evaluate_wave(cand: &WavePlanCandidate, state: &ReportedState) -> WavePlan {
        let partition = PartitionKey::from_write_set(&cand.repository, &cand.write_set);
        let pkey = partition.as_str();
        let cand_parts = atomic_partition_parts(&pkey);
        let req_lock = partition.requires_build_lock();
        let action = match cand.action {
            PlanActionOverride::Upgrade => PlanAction::Upgrade,
            PlanActionOverride::Rollback => PlanAction::Rollback,
        };
        let mut blocking = Vec::new();
        let mut bypassed = Vec::new();

        // Fail-closed on unreadable/corrupt ReportedState (`NIT-02`).
        if !state.reported_state_errors.is_empty() {
            blocking.push(ExplainedConstraint {
                constraint: "C3".to_owned(),
                blocking: BlockingConstraint {
                    kind: ConstraintKind::HostCapacity,
                    code: "reported_state_unreadable".to_owned(),
                    detail: format!(
                        "reported state collection failed: {}",
                        state.reported_state_errors.join(", ")
                    ),
                    bypassable_by_rollback: false,
                },
                unblock_action: "Repair unreadable schema-freeze.json or host /proc readings before dispatching.".to_owned(),
            });
        }

        // C1: Write-Set Disjointness restricted strictly to active/leased waves (`SF-03`)
        // plus compound-partition drain reservations (`SF-01`). Unstarted draft overlaps never
        // deadlock each other.
        for (lease_key, holder) in &state.active_leases {
            if holder == &cand.wave {
                continue;
            }
            let lease_parts = atomic_partition_parts(lease_key);
            if cand_parts.intersection(&lease_parts).next().is_some() {
                blocking.push(ExplainedConstraint {
                    constraint: "C1".to_owned(),
                    blocking: BlockingConstraint {
                        kind: ConstraintKind::WriteSetConflict,
                        code: "write_set_overlap".to_owned(),
                        detail: format!(
                            "partition {pkey} intersects leased partition {lease_key} (wave {holder})"
                        ),
                        bypassable_by_rollback: false,
                    },
                    unblock_action: format!(
                        "Wait for active lease {holder} on partition {lease_key} (or remove shared path from write_set)."
                    ),
                });
            }
        }
        for (holder, leased_paths) in &state.active_lease_write_sets {
            if holder == &cand.wave {
                continue;
            }
            if cand
                .write_set
                .iter()
                .any(|p| leased_paths.iter().any(|ov| paths_overlap(ov, p)))
            {
                if action == PlanAction::Rollback {
                    bypassed.push(format!("active_write_set_bypassed_by_rollback:{holder}"));
                } else {
                    blocking.push(ExplainedConstraint {
                        constraint: "C1".to_owned(),
                        blocking: BlockingConstraint {
                            kind: ConstraintKind::WriteSetConflict,
                            code: "write_set_overlap".to_owned(),
                            detail: format!(
                                "write_set collides with active leased wave {holder}"
                            ),
                            bypassable_by_rollback: true,
                        },
                        unblock_action: format!(
                            "Wait for active leased wave {holder} to finish or remove the shared path."
                        ),
                    });
                }
            }
        }
        for part in &cand_parts {
            if let Some(reserved_for) = state.draining_reservations.get(part)
                && reserved_for != &cand.wave
            {
                if action == PlanAction::Rollback {
                    bypassed.push(format!(
                        "drain_reservation_bypassed_by_rollback:{part}:{reserved_for}"
                    ));
                } else {
                    blocking.push(ExplainedConstraint {
                        constraint: "C1".to_owned(),
                        blocking: BlockingConstraint {
                            kind: ConstraintKind::WriteSetConflict,
                            code: "partition_draining_for_compound".to_owned(),
                            detail: format!(
                                "partition {part} is draining for queued compound wave {reserved_for}"
                            ),
                            bypassable_by_rollback: true,
                        },
                        unblock_action: format!(
                            "Wait for compound wave {reserved_for} to drain reserved partition {part}."
                        ),
                    });
                }
            }
        }
        if !state.write_set_overlaps.is_empty()
            && cand.write_set.iter().any(|p| {
                state
                    .write_set_overlaps
                    .iter()
                    .any(|ov| paths_overlap(ov, p))
            })
        {
            // Draft-only sql_write_set_overlap rows are advisory warnings (FIFO queue serializes peers).
            bypassed.push(format!(
                "draft_write_set_overlap_advisory:{}",
                state.write_set_overlaps.join(",")
            ));
        }

        // C2: Suppression & Schema Freeze Window.
        if state.schema_freeze.active && touches_schema(&cand.write_set) {
            let until = state
                .schema_freeze
                .soak_until
                .as_deref()
                .unwrap_or("unknown");
            blocking.push(ExplainedConstraint {
                constraint: "C2".to_owned(),
                blocking: BlockingConstraint {
                    kind: ConstraintKind::SchemaFreeze,
                    code: "schema_freeze_active".to_owned(),
                    detail: format!(
                        "schema-freeze.json active until {until} ({}s left)",
                        state.schema_freeze.remaining_seconds
                    ),
                    bypassable_by_rollback: false,
                },
                unblock_action: format!(
                    "Route as zero-DDL now or wait until schema freeze clears at {until}."
                ),
            });
        }
        // Manual suppression: NEVER bypassed, not even by rollback!
        if let Some(reason) = cand
            .manual_suppression
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            blocking.push(ExplainedConstraint {
                constraint: "C2".to_owned(),
                blocking: BlockingConstraint {
                    kind: ConstraintKind::ManualSuppression,
                    code: "manual_suppression_active".to_owned(),
                    detail: format!("manual suppression active: {reason}"),
                    bypassable_by_rollback: false,
                },
                unblock_action: "Lift the manual hold via Forest Keeper before dispatching."
                    .to_owned(),
            });
        }
        // Auto-suppression: bypassed ONLY by Rollback.
        if let Some(reason) = cand
            .auto_suppression
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            if action == PlanAction::Rollback {
                bypassed.push(format!("auto_suppression_bypassed_by_rollback:{reason}"));
            } else {
                blocking.push(ExplainedConstraint {
                    constraint: "C2".to_owned(),
                    blocking: BlockingConstraint {
                        kind: ConstraintKind::AutoSuppression,
                        code: "auto_suppression_active".to_owned(),
                        detail: format!("automatic suppression active: {reason}"),
                        bypassable_by_rollback: true,
                    },
                    unblock_action:
                        "Fix the underlying finding and run: ap orchestrate resume <rule>."
                            .to_owned(),
                });
            }
        }

        // C3: Reported Capacity — two-tier disk floor (`Section E #3`), build.lock, VPS load.
        // Hard install/rollback floor is DISK_FLOOR_MIB (10,240 MiB, never bypassed).
        // Soft dispatch floor is DISPATCH_DISK_FLOOR_MIB (12,288 MiB, preserving a 2,048 MiB buffer
        // so emergency Rollback can always finish).
        if req_lock && state.vps_root_free_mib < DISK_FLOOR_MIB {
            blocking.push(ExplainedConstraint {
                constraint: "C3".to_owned(),
                blocking: BlockingConstraint {
                    kind: ConstraintKind::DiskFloor,
                    code: "disk_floor_unmet".to_owned(),
                    detail: format!(
                        "available disk {} MiB < hard floor {DISK_FLOOR_MIB} MiB",
                        state.vps_root_free_mib
                    ),
                    bypassable_by_rollback: false,
                },
                unblock_action:
                    "Reclaim disk via ap-archive prune-rebuildable or clean merged wt/ dirs."
                        .to_owned(),
            });
        } else if req_lock
            && state.vps_root_free_mib < DISPATCH_DISK_FLOOR_MIB
            && action != PlanAction::Rollback
        {
            blocking.push(ExplainedConstraint {
                constraint: "C3".to_owned(),
                blocking: BlockingConstraint {
                    kind: ConstraintKind::HostCapacity,
                    code: "dispatch_disk_floor_unmet".to_owned(),
                    detail: format!(
                        "available disk {} MiB < dispatch floor {DISPATCH_DISK_FLOOR_MIB} MiB (2,048 MiB rollback buffer reserved)",
                        state.vps_root_free_mib
                    ),
                    bypassable_by_rollback: true,
                },
                unblock_action:
                    "Reclaim disk to >=12,288 MiB via ap-archive or clean merged wt/ dirs before dispatching new waves."
                        .to_owned(),
            });
        } else if req_lock
            && state.vps_root_free_mib < DISPATCH_DISK_FLOOR_MIB
            && action == PlanAction::Rollback
        {
            bypassed.push(format!(
                "dispatch_disk_floor_bypassed_by_rollback:{}",
                state.vps_root_free_mib
            ));
        }
        if req_lock && state.build_lock_held {
            blocking.push(ExplainedConstraint {
                constraint: "C3".to_owned(),
                blocking: BlockingConstraint {
                    kind: ConstraintKind::HostCapacity,
                    code: "build_lock_held".to_owned(),
                    detail: "/var/lib/agent-platform/build.lock is currently held".to_owned(),
                    bypassable_by_rollback: false,
                },
                unblock_action: "Wait for build.lock holder to exit or run non-Rust partitions (content/dashboard).".to_owned(),
            });
        }
        if req_lock && state.vps_load_1m >= VPS_LOAD_THRESHOLD {
            if action == PlanAction::Rollback {
                bypassed.push(format!(
                    "vps_load_bypassed_by_rollback:{:.2}",
                    state.vps_load_1m
                ));
            } else {
                blocking.push(ExplainedConstraint {
                    constraint: "C3".to_owned(),
                    blocking: BlockingConstraint {
                        kind: ConstraintKind::HostCapacity,
                        code: "vps_load_high".to_owned(),
                        detail: format!(
                            "VPS load_1m {:.2} >= threshold {VPS_LOAD_THRESHOLD:.2}",
                            state.vps_load_1m
                        ),
                        bypassable_by_rollback: true,
                    },
                    unblock_action: "Offload checks/builds to Local PC (apcheck@ap-checks) or wait for load to drop.".to_owned(),
                });
            }
        }

        // C4: Product Dependency & Quality-First.
        for dep in &cand.required_dependencies {
            if !cand.dependencies_installed.iter().any(|d| d == dep)
                && !state.installed_commits.contains_key(dep)
            {
                blocking.push(ExplainedConstraint {
                    constraint: "C4".to_owned(),
                    blocking: BlockingConstraint {
                        kind: ConstraintKind::ProductDependency,
                        code: "product_dependency_unmet".to_owned(),
                        detail: format!("dependency {dep} is not installed yet"),
                        bypassable_by_rollback: false,
                    },
                    unblock_action: format!(
                        "Wait until upstream dependency {dep} is merged and installed."
                    ),
                });
            }
        }

        // C5: Authorization & Owner-Word.
        if cand.requires_owner_word && !cand.owner_word_granted {
            blocking.push(ExplainedConstraint {
                constraint: "C5".to_owned(),
                blocking: BlockingConstraint {
                    kind: ConstraintKind::AuthorizationHold,
                    code: "owner_word_required".to_owned(),
                    detail: "wave requires a granted owner_word before execution".to_owned(),
                    bypassable_by_rollback: false,
                },
                unblock_action: "Grant owner_word via Forest Keeper before dispatching.".to_owned(),
            });
        }

        let (status, defer_reason) = if !blocking.is_empty() {
            (PlanStatus::Blocked, None)
        } else if cand.prefers_pc && !state.pc_reachable && state.pc_mode == SpokeMode::Intermittent
        {
            (
                PlanStatus::Deferred,
                Some("spoke_intermittent_offline".to_owned()),
            )
        } else {
            (PlanStatus::Planned, None)
        };

        WavePlan {
            wave: cand.wave.clone(),
            partition_key: pkey,
            requires_build_lock: req_lock,
            action,
            status,
            defer_reason,
            blocking_constraints: blocking,
            bypassed_constraints: bypassed,
        }
    }
}
