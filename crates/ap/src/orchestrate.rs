//! Durable event-driven orchestrator (`ap orchestrate`, `specs/ap/orchestrate.md`):
//! - Palantir Agent Stack sessions & durable state transitions (`SessionState`, `AgentSession`)
//! - DevCon 6 Durable Execution Ledger (`step_run` idempotent replay, `signal_wait`/`signal_recv`
//!   zero-compute suspend & rehydrate)
//! - L3 Session-Boundary Affinity (`(runtime, model, effort, account)` immutable after start)
//! - Palantir Automate declarative condition -> effect + fallback rules with cooldown
//! - Anthropic Always-On Event Inbox + zero-work idle `tick`
//!
//! Storage is a WAL-backed append-only `ledger.jsonl` paired with atomically-replaced `state.json`
//! under `--state-dir` (default `/var/lib/agent-platform/orchestrator`), using zero external
//! crates beyond the workspace's `serde`, `serde_json`, `sha2`, and `rustix`.

use crate::host::{Host, LIMIT, System, args};
use crate::run::stamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Effective deliver coalescing window in seconds (single source of truth for runtime & status).
pub fn effective_coalesce_seconds(state: &DurableState) -> u64 {
    state
        .deliver_coalesce_seconds
        .unwrap_or(crate::apollo_solver::DEFAULT_DELIVER_COALESCE_SECONDS)
}

/// Bounded maximum value accepted by `ap orchestrate set-coalesce`.
pub const MAX_DELIVER_COALESCE_SECONDS: u64 = 3600;
const SET_COALESCE_LOCK_WAIT: Duration = Duration::from_secs(5);
const SET_COALESCE_LOCK_POLL: Duration = Duration::from_millis(20);

/// Default persistent directory for orchestrator WAL and state snapshot.
pub const DEFAULT_STATE_DIR: &str = "/var/lib/agent-platform/orchestrator";

/// Default SQL Ontology store directory (`specs/ap/orchestrate.md` R12).
pub const DEFAULT_STORE_DIR: &str = "/var/lib/ontology-platform/ont/v2";

/// Closed list of effect actions accepted by `ap orchestrate rule` (`specs/ap/orchestrate.md` R6, R21).
pub const ALLOWED_EFFECTS: &[&str] = &["notify:local", UNIT_USED, DELIVER_RUN, LEAD_START];

/// Closed list of fallback actions accepted by `ap orchestrate rule` (`specs/ap/orchestrate.md` R6).
pub const ALLOWED_FALLBACKS: &[&str] = &["notify:local"];

/// The action effect that records the use of a merged or done unit (`specs/ap/orchestrate.md` R21).
pub const UNIT_USED: &str = "unit:used";

/// The event kinds a `unit:used` rule may watch (`specs/ap/orchestrate.md` R21).
pub const UNIT_USED_EVENT_KINDS: &[&str] = &["merge_installed", "run_closed_for_use"];

/// The action effect that asks the host's delivery service to install a merged tip
/// (`specs/ap/orchestrate.md` R22).
pub const DELIVER_RUN: &str = "deliver:run";

/// The event kinds a `deliver:run` rule may watch (`specs/ap/orchestrate.md` R22).
pub const DELIVER_RUN_EVENT_KINDS: &[&str] = &["unit_merged"];

/// The action effect that starts a Lead for a wave's exception (`specs/ap/orchestrate.md` R23): one
/// structured turn over a guarded head's approval packet, or a bounded exception Lead session.
pub const LEAD_START: &str = "lead:start";

/// The event kinds a `lead:start` rule may name (`specs/ap/orchestrate.md` R23): a label, since the
/// rule reads `sql_wave_exceptions` on each tick and consumes no inbox event.
pub const LEAD_START_EVENT_KINDS: &[&str] = &["wave_exception"];

/// Seconds a wave exception stays in the read before `lead:start` acts on it, and between two
/// starts for one subject (`specs/ap/orchestrate.md` R23, P13).
pub const LEAD_HOLDBACK_SECONDS: u64 = 600;

/// The most `lead:start` launches for one subject; the next is one question to `design_lead` and
/// `block_wave` (`specs/ap/orchestrate.md` R23).
pub const LEAD_STARTS_MAX: u8 = 2;

/// The bound of an exception Lead session in minutes (`specs/ap/orchestrate.md` R23).
pub const LEAD_EXCEPTION_MINUTES: u64 = 60;

/// The bound of the approve form's one structured turn in seconds (the `reviewer` default of
/// `specs/ap/run.md` R2).
pub const LEAD_TURN_SECONDS: u64 = 3_300;

/// The lease the approve form takes on its wave, in seconds: longer than its turn, ended at once
/// after the decision (`specs/ap/orchestrate.md` R23).
pub const LEAD_LEASE_SECONDS: u64 = 3_600;

/// The program the approve form's turn and the exception form run (`deploy/ap-orchestrate.service`).
pub const AP_PROGRAM: &str = "/usr/local/bin/ap";

/// The role a `lead:start` effect claims for its actions and reads (`take_wave`, `approve_unit`,
/// `record_decision`, `sql_wave_exceptions`): the role whose grant holds them.
pub const LEAD_START_ROLE: &str = "lead";

/// The event kind `deliver:run` emits on a terminal end of a delivery (`specs/ap/orchestrate.md` R22).
pub const DELIVER_TERMINAL: &str = "deliver_terminal";

/// Role for `rule`-scoped write effects (`unit:used`, `deliver:run` findings) for a given euid:
/// `"lead"` while `ap-orchestrate` still runs as root (`uid:0` does not hold `rule` in
/// `deploy/roles.json`), `"rule"` once running as non-root `ap-rule` (`uid:970`).
pub const fn rule_effect_role_for_euid(euid: u32) -> &'static str {
    if euid == 0 { "lead" } else { "rule" }
}

/// Effective role for `rule`-scoped write effects (`unit:used`, `deliver:run` findings).
pub fn rule_effect_role() -> &'static str {
    rule_effect_role_for_euid(rustix::process::geteuid().as_raw())
}

/// When running as root inside a directory owned by a non-root user (e.g. `ap-work.service`
/// emitting into `ap-rule`'s state directory), match the newly created file's owner/group to the
/// parent directory so the non-root owner never loses access (`EACCES`).
fn match_dir_owner(dir: &Path, file: &File) -> Result<(), OrchestrateError> {
    use std::os::unix::fs::MetadataExt;
    if rustix::process::geteuid().as_raw() != 0 {
        return Ok(());
    }
    let meta = fs::metadata(dir).map_err(|_| {
        OrchestrateError::new("io_error", "state_dir", "cannot stat state directory")
    })?;
    let (uid, gid) = (meta.uid(), meta.gid());
    if uid == 0 && gid == 0 {
        return Ok(());
    }
    std::os::unix::fs::fchown(file, Some(uid), Some(gid)).map_err(|_| {
        OrchestrateError::new(
            "io_error",
            "state",
            "cannot chown file to state directory owner",
        )
    })
}

/// The role a `deliver:run` effect claims for its finding (`open_finding`, `see_finding_again`,
/// `reopen_finding`): `rule` (`work@53`, `specs/ap/roles.md` R7) when running non-root.
pub const DELIVER_FINDING_ROLE: &str = "rule";

/// The detector of the findings of `deliver:run` (`specs/ap/orchestrate.md` R22).
pub const DELIVER_DETECTOR: &str = "ap-deliver-run";

/// Seconds after a request in which an ended service with an unchanged record is a start still
/// queued, not a delivery that wrote nothing (`specs/ap/orchestrate.md` R22).
pub const DELIVER_START_GRACE_SECONDS: u64 = 300;

/// The codes of a `refused` end of `ap deliver` that a later request may not meet: another
/// attempt or the build lock held (`specs/ap/orchestrate.md` R22, `specs/ap/deliver.md` R35).
pub const DELIVER_TRANSIENT_CODES: &[&str] = &["attempt_running", "busy", "build_busy"];

/// The codes that end `ap deliver` `failed` with nothing installed (`specs/ap/deliver.md` R36, R46,
/// R58): terminal whatever the end says.
pub const DELIVER_FAILED_CODES: &[&str] = &[
    "schema_install_failed",
    "migrate_failed",
    "roles_install_failed",
];

/// The most events one pending delivery names as coalesced.
const DELIVER_COALESCED_MAX: usize = 100;

/// The id prefix of a `deliver:run` case read from the store: a merge landed and not installed
/// (`specs/ap/orchestrate.md` R22). Never an inbox event.
const LEVEL_MERGE_PREFIX: &str = "level:merge:";

/// The id prefix of a `unit:used` case read from the store: an installed unit with a typed
/// `use_check` and no use (`specs/ap/orchestrate.md` R21). Never an inbox event.
const LEVEL_USE_PREFIX: &str = "level:use:";

/// The most level cases one tick decides; the rest wait for a later tick, losing nothing.
const LEVEL_DECISIONS_MAX: usize = 16;

/// The most objects one level read takes from a search (pages of 100).
const LEVEL_READ_MAX: usize = 1_000;

/// The bound of one `use_check` in seconds: `RuntimeMaxSec` of a `command` check's transient unit
/// (`specs/ap/orchestrate.md` R21).
pub const USE_CHECK_SECONDS: u64 = 300;

/// The role a `unit:used` effect claims for `record_use`: `rule` (`work@53`, `specs/ap/roles.md` R7).
pub const UNIT_USED_ROLE: &str = "rule";

/// The bound of `record_use`'s `evidence` in bytes (`ontology/work.schema.json`).
const USE_EVIDENCE_MAX_BYTES: usize = 1_000;

/// Maximum number of pending outbox entries staged in `DurableState.outbox_pending` at once.
const OUTBOX_PENDING_LIMIT: usize = 500;

/// Maximum number of `RuleExecution` records retained in `DurableState.rule_runs` (newest kept;
/// bounded retention per `/root/workspace/external/reference-docs/palantir/docs/foundry/automate/history.md:54-56`
/// and `/root/workspace/external/reference-docs/palantir/docs/foundry/automate/retries.md:79-80`).
const RULE_RUNS_LIMIT: usize = 500;

/// Minimum, maximum, and default retry counts after an initial primary effect failure
/// (`/root/workspace/external/reference-docs/palantir/docs/foundry/automate/retries.md:79-80`: 1 to 5).
pub const MIN_EFFECT_RETRIES: u8 = 1;
pub const MAX_EFFECT_RETRIES: u8 = 5;
pub const DEFAULT_EFFECT_RETRIES: u8 = 3;

/// Maximum bytes of `text` retained in `outbox_recent` (`specs/ap/orchestrate.md` R8).
const OUTBOX_RECENT_TEXT_MAX_BYTES: usize = 200;

/// Maximum entries returned in `outbox_recent` (`specs/ap/orchestrate.md` R8).
const OUTBOX_RECENT_LIMIT: usize = 3;

/// Maximum number of oldest open `act` finding keys included in a `weekly_digest` (`R11`).
const DIGEST_OLDEST_ACT_LIMIT: usize = 10;

/// Lifecycle states of a managed agent session (`specs/ap/orchestrate.md` R1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Queued,
    Running,
    WaitingSignal,
    Completed,
    Failed,
    Paused,
}

impl SessionState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }
}

/// Risk tier governing session policy and review posture (`specs/ap/orchestrate.md` R1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    #[default]
    Low,
    Medium,
    High,
}

/// Immutable L3 session-boundary affinity tuple pinned when a session starts (`specs/ap/orchestrate.md` R2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAffinity {
    pub runtime: String,
    pub model: String,
    pub effort: String,
    pub account: String,
}

/// Persistent session record (`specs/ap/orchestrate.md` R1, R2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSession {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    pub risk_tier: RiskTier,
    pub state: SessionState,
    pub runtime: String,
    pub model: String,
    pub effort: String,
    pub account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_kind: Option<String>,
    pub ledger_seq: u64,
    pub created_at: String,
    pub updated_at: String,
}

impl AgentSession {
    pub fn affinity(&self) -> SessionAffinity {
        SessionAffinity {
            runtime: self.runtime.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            account: self.account.clone(),
        }
    }
}

/// Event kinds recorded in the append-only durable execution ledger (`specs/ap/orchestrate.md` R3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    StepRun,
    SignalWait,
    SignalRecv,
    Checkpoint,
    Error,
}

/// Append-only durable ledger entry (`specs/ap/orchestrate.md` R3, R4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEvent {
    pub seq: u64,
    pub session: String,
    pub kind: EventKind,
    pub idempotency_key: String,
    pub step_name: String,
    pub outcome: String,
    pub payload_digest: String,
    #[serde(default)]
    pub payload: Value,
    pub at: String,
}

/// Declarative Automate condition evaluated against an inbox event (`specs/ap/orchestrate.md` R6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RuleCondition {
    /// When true, always matches events of the rule's `event_kind`.
    #[serde(default)]
    pub always: bool,
    /// Required equality matches on top-level `payload` fields.
    #[serde(default)]
    pub match_fields: BTreeMap<String, Value>,
    /// Optional substring that must appear in `payload[contains_field]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains_value: Option<String>,
}

impl RuleCondition {
    pub fn matches(&self, payload: &Value) -> bool {
        if self.always
            && self.match_fields.is_empty()
            && self.contains_field.is_none()
            && self.contains_value.is_none()
        {
            return true;
        }
        for (k, expected) in &self.match_fields {
            if payload.get(k) != Some(expected) {
                return false;
            }
        }
        if let (Some(field), Some(needle)) = (&self.contains_field, &self.contains_value) {
            let Some(haystack) = payload.get(field).and_then(Value::as_str) else {
                return false;
            };
            if !haystack.contains(needle.as_str()) {
                return false;
            }
        }
        true
    }
}

/// Declarative Palantir Automate rule (`specs/ap/orchestrate.md` R6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationRule {
    pub name: String,
    pub event_kind: String,
    #[serde(default)]
    pub condition: RuleCondition,
    pub effect_action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_action: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub cooldown_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fired_at: Option<u64>,
    /// Bounded retry count (1..=5, default 3) before `fallback_action` may run
    /// (`/root/workspace/external/reference-docs/palantir/docs/foundry/automate/retries.md:79-80`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u8>,
    /// The request a `lead:start` rule takes a wave by (`take_wave`'s `by`): the user's word that
    /// names this rule (`specs/ap/orchestrate.md` R23); required for that effect, refused on others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
}

impl AutomationRule {
    pub fn effective_max_retries(&self) -> u8 {
        self.max_retries
            .unwrap_or(DEFAULT_EFFECT_RETRIES)
            .clamp(MIN_EFFECT_RETRIES, MAX_EFFECT_RETRIES)
    }
}

/// Default Automate rule for `check_host_switch` events emitted by `ap check` when placing a
/// call on `hosts.cloud` (`specs/ap/check.md` R4). Register via `ap orchestrate rule`.
pub fn default_check_host_switch_rule() -> AutomationRule {
    AutomationRule {
        name: "check-host-switch-notify".to_owned(),
        event_kind: "check_host_switch".to_owned(),
        condition: RuleCondition {
            always: true,
            ..RuleCondition::default()
        },
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: None,
        request: None,
    }
}

/// Default Automate rule for `quota_weekly_low` events emitted by `ap watch --feed-quota` when an account's
/// weekly window reads under 20 percent (`specs/ap/watch.md` R40). Register via `ap orchestrate rule`.
pub fn default_quota_weekly_low_rule() -> AutomationRule {
    AutomationRule {
        name: "quota-weekly-low-notify".to_owned(),
        event_kind: "quota_weekly_low".to_owned(),
        condition: RuleCondition {
            always: true,
            ..RuleCondition::default()
        },
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: None,
        request: None,
    }
}

/// Default Automate rule for `unit_stalled` events emitted by `ap work` when a candidate remains
/// `not_restarted` or a cut run exhausts its single retry (`specs/ap/work.md`). Register via
/// `ap orchestrate rule`.
pub fn default_unit_stalled_rule() -> AutomationRule {
    AutomationRule {
        name: "unit-stalled-notify".to_owned(),
        event_kind: "unit_stalled".to_owned(),
        condition: RuleCondition {
            always: true,
            ..RuleCondition::default()
        },
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: None,
        request: None,
    }
}

fn default_true() -> bool {
    true
}

/// Event enqueued into the orchestrator's always-on inbox (`specs/ap/orchestrate.md` R7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxEvent {
    pub id: String,
    pub event_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_kind: Option<String>,
    #[serde(default)]
    pub payload: Value,
    pub emitted_at: String,
    pub emitted_epoch: u64,
    #[serde(default)]
    pub processed: bool,
}

/// Audit record of one Automate rule evaluation during `tick` (`specs/ap/orchestrate.md` R6, R7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleExecution {
    pub event_id: String,
    pub rule: String,
    pub status: String,
    pub action: String,
    pub at: String,
    /// Why an action effect ended as it did (`skipped`, `effect_failed`, or the store's outcome of
    /// a `fired` one), `specs/ap/orchestrate.md` R21.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One notification line staged in `outbox_pending` and appended to `<state-dir>/outbox.jsonl`
/// (`specs/ap/orchestrate.md` R6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxEntry {
    #[serde(default)]
    pub id: String,
    pub at: String,
    pub rule: String,
    pub event: String,
    pub text: String,
}

/// Per-rule firing summary exposed by `ap orchestrate status` (`specs/ap/orchestrate.md` R8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleRunSummary {
    pub fired: u64,
    pub last_fired_at: Option<String>,
}

/// Durable snapshot persisted atomically to `<state-dir>/state.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DurableState {
    pub version: u32,
    pub next_seq: u64,
    pub next_event_id: u64,
    pub sessions: BTreeMap<String, AgentSession>,
    pub rules: BTreeMap<String, AutomationRule>,
    pub inbox: Vec<InboxEvent>,
    pub rule_runs: Vec<RuleExecution>,
    /// Index mapping `"<session>\0<idempotency_key>"` -> ledger sequence number for O(1) dedup.
    pub idempotency_index: BTreeMap<String, u64>,
    /// Finding key -> rule name -> severity already notified (`specs/ap/orchestrate.md` R10).
    #[serde(default)]
    pub notified: BTreeMap<String, BTreeMap<String, String>>,
    /// Last ISO week-year (`%G-W%V`) for which a `weekly_digest` was emitted (`R11`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_digest_week: Option<String>,
    /// Monotonic counter used to assign unique `"n<seq>"` IDs to outbox entries (`R6`).
    #[serde(default)]
    pub outbox_seq: u64,
    /// Transactional outbox lines committed in `state.json`, awaiting delivery to `outbox.jsonl` (`R6`).
    #[serde(default)]
    pub outbox_pending: Vec<OutboxEntry>,
    /// Active failing condition reads (`event_kind -> set of rule names`) so `evaluation_failed`
    /// is recorded only on transition (`/root/workspace/external/reference-docs/palantir/docs/foundry/automate/history.md:48`,
    /// `/root/workspace/external/reference-docs/palantir/docs/foundry/automate/history.md:54-56`).
    #[serde(default)]
    pub failing_conditions: BTreeMap<String, BTreeSet<String>>,
    /// Whether outbox delivery is currently failing, so `effect_failed` is recorded on transition only.
    #[serde(default)]
    pub outbox_delivery_failed: bool,
    /// Per-event, per-rule retry counter for failed primary effects (`retries.md:79-80`).
    #[serde(default)]
    pub effect_retries: BTreeMap<String, BTreeMap<String, u8>>,
    /// Per-event set of rule names already resolved while sibling rules are still retrying.
    #[serde(default)]
    pub event_rule_done: BTreeMap<String, BTreeSet<String>>,
    /// Cumulative per-rule firing counters (`fired` count and ISO-8601 `last_fired_at`), kept
    /// independently of the capped `rule_runs` log (`specs/ap/orchestrate.md` R8).
    #[serde(default)]
    pub rule_stats: BTreeMap<String, RuleRunSummary>,
    /// `(event_id -> set of rule names)` for which `cooldown_skipped` has already been recorded
    /// in the rule's current cooldown window (`specs/ap/orchestrate.md` R6).
    #[serde(default)]
    pub cooldown_skipped_events: BTreeMap<String, BTreeSet<String>>,
    /// `(event_id -> set of rule names)` for which legacy `not_executed` has already been
    /// recorded (`specs/ap/orchestrate.md` R6).
    #[serde(default)]
    pub not_executed_events: BTreeMap<String, BTreeSet<String>>,
    /// `(event_id -> rule name -> attempts started)` of action effects, saved before an attempt runs
    /// so a tick cut during a `use_check` counts it (`specs/ap/orchestrate.md` R21).
    #[serde(default)]
    pub effect_attempts: BTreeMap<String, BTreeMap<String, u8>>,
    /// The one delivery `deliver:run` asked for and has not concluded (`specs/ap/orchestrate.md` R22).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_run: Option<DeliverPending>,
    /// Durable post-merge CI wait for `deliver:run` before calling `deliver_request` (`MF-04`, `MF-04a`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_ci_wait: Option<DeliverCiWait>,
    /// The wave exceptions `lead:start` has seen, by `<wave>|<kind>|<subject>`
    /// (`specs/ap/orchestrate.md` R23): when first seen, the starts and whether the question was asked.
    #[serde(default)]
    pub lead_cases: BTreeMap<String, LeadCase>,
    /// The approve form's turns in flight, by wave (`specs/ap/orchestrate.md` R23).
    #[serde(default)]
    pub lead_turns: BTreeMap<String, LeadTurn>,
    /// The waves an exception Lead session was started for, with the end of its bound (UTC seconds).
    #[serde(default)]
    pub lead_busy: BTreeMap<String, u64>,
    /// The `<question>|<due_at>` pairs a `question_due` line was staged for (R23): once each.
    #[serde(default)]
    pub question_notified: BTreeSet<String>,
    /// Automatic pausing circuit-breaker records (Phase 2c zero-DDL), keyed by rule name.
    #[serde(default)]
    pub paused_rules: BTreeMap<String, AutoPauseRecord>,
    /// Trailing rule outcomes (capped at 10 per rule) for auto-pause failure-rate evaluation.
    #[serde(default)]
    pub rule_recent_outcomes: BTreeMap<String, Vec<RuleOutcomeEntry>>,
    /// Wave-coalescing debounce window for `deliver-run-on-merge` (default 120s; P0/rollback bypass).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_coalesce_seconds: Option<u64>,
    /// Anchored timestamp (UTC seconds) of the first uninstalled merge in the current coalesce
    /// window (`SF-05`: never sliding!).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_uninstalled_merge_at: Option<u64>,
    /// Explicit Automate rule mode (`Active | Muted | Paused | Disabled`, `SF-02`).
    #[serde(default)]
    pub rule_modes: BTreeMap<String, RuleMode>,
    /// Last epoch (UTC seconds) when `local` `object_host` readings were refreshed (`MF-04`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_host_refresh_epoch: Option<u64>,
    /// Last epoch (UTC seconds) when `pc` `object_host` readings were attempted/refreshed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pc_host_refresh_epoch: Option<u64>,
    /// Deduplication digests (`wave -> digest`) for `<state-dir>/plans-shadow.jsonl` (`MF-01`/`MF-04`).
    #[serde(default)]
    pub last_shadow_digests: BTreeMap<String, String>,
}

/// Distinct Palantir Automate rule states (`SF-02`).
/// - `Active`: evaluates and runs normally.
/// - `Muted`: auto-muted due to high failure rate (`>=80%` over 30 events); still logs evaluations.
/// - `Paused`: paused manually or due to fast deterministic fault (`>=3` consecutive same signature); manual runs allowed.
/// - `Disabled`: explicitly disabled; refuses `--manual` runs as well.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RuleMode {
    #[default]
    Active,
    Muted,
    Paused,
    Disabled,
}

/// Conflict detected when resolving [`effective_rule_mode`] across `{enabled} x {rule_modes} x {paused_rules}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    EnabledFalseWithActiveMode,
    ZombieOrModeMismatch,
}

fn rule_mode_severity(mode: RuleMode) -> u8 {
    match mode {
        RuleMode::Active => 0,
        RuleMode::Muted => 1,
        RuleMode::Paused => 2,
        RuleMode::Disabled => 3,
    }
}

fn rule_mode_str(mode: RuleMode) -> &'static str {
    match mode {
        RuleMode::Active => "active",
        RuleMode::Muted => "muted",
        RuleMode::Paused => "paused",
        RuleMode::Disabled => "disabled",
    }
}

fn normalized_pause_mode(rec: &AutoPauseRecord) -> RuleMode {
    if rec.mode != RuleMode::Active {
        rec.mode
    } else if rec.manual {
        RuleMode::Paused
    } else if rec.reason.starts_with("fail_rate_") {
        RuleMode::Muted
    } else {
        RuleMode::Paused
    }
}

/// Canonical single-source effective rule mode with precedence `Disabled(3) > Paused(2) > Muted(1) > Active(0)`.
/// Covers all 10 partition rows of `{enabled} x {rule_modes} x {paused_rules}`:
/// - Row 1: `(None, None, true)` -> `(Active, None)`
/// - Row 2: `(None, None, false)` -> `(Disabled, None)`
/// - Row 3: `(Some(Active), None, true)` -> `(Active, None)`
/// - Row 4: `(Some(Active), None, false)` -> `(Disabled, Some(EnabledFalseWithActiveMode))`
/// - Rows 5-7: `(Some(Muted|Paused|Disabled), None, _)` -> `(m_map, None)`
/// - Row 8: `(None, Some(rec), _)` -> `(normalized_pause_mode(rec), None)`
/// - Row 9: `(Some(m), Some(rec), _)` with `m == normalized_pause_mode(rec) && m != Active` -> `(m, None)`
/// - Row 10: `(Some(m), Some(rec), _)` otherwise -> `(max_severity(m, normalized_pause_mode(rec)), Some(ZombieOrModeMismatch))`
pub(crate) fn effective_rule_mode(
    state: &DurableState,
    rule: &AutomationRule,
) -> (RuleMode, Option<ConflictKind>) {
    match (
        state.rule_modes.get(&rule.name).copied(),
        state.paused_rules.get(&rule.name),
    ) {
        (None, None) => {
            if rule.enabled {
                (RuleMode::Active, None)
            } else {
                (RuleMode::Disabled, None)
            }
        }
        (Some(RuleMode::Active), None) => {
            if rule.enabled {
                (RuleMode::Active, None)
            } else {
                (
                    RuleMode::Disabled,
                    Some(ConflictKind::EnabledFalseWithActiveMode),
                )
            }
        }
        (Some(m_map), None) => (m_map, None),
        (None, Some(rec)) => (normalized_pause_mode(rec), None),
        (Some(m_map), Some(rec)) => {
            let rec_mode = normalized_pause_mode(rec);
            if m_map == rec_mode && m_map != RuleMode::Active {
                (m_map, None)
            } else {
                let max_mode = if rule_mode_severity(m_map) >= rule_mode_severity(rec_mode) {
                    m_map
                } else {
                    rec_mode
                };
                (max_mode, Some(ConflictKind::ZombieOrModeMismatch))
            }
        }
    }
}

fn is_rule_active(state: &DurableState, rule: &AutomationRule) -> bool {
    effective_rule_mode(state, rule).0 == RuleMode::Active
}

/// Active and Muted rules evaluate conditions and record audit outcomes; only Paused/Disabled skip evaluation.
fn rule_evaluates(state: &DurableState, rule: &AutomationRule) -> bool {
    matches!(
        effective_rule_mode(state, rule).0,
        RuleMode::Active | RuleMode::Muted
    )
}

/// Default legacy manual owing-use cutoff timestamp (UTC ISO-8601).
pub const DEFAULT_LEGACY_MANUAL_CUTOFF: &str = "2026-12-21T00:00:00Z";

/// Static allowlist of detectors permitted in outbox entries; anything else becomes `unknown_detector`.
const KNOWN_DETECTORS: &[&str] = &[
    "watch:services",
    "watch:checks",
    "watch:delivery",
    "watch:storage",
    "watch:compliance",
    "watch:accounts",
    "watch:sessions",
    "watch:transcripts",
    "measure:catalog",
    "ap-routing",
    "forest-keeper",
    "orchestrate",
];

const REDACTED_LEGACY_ENTRY: &str = "[redacted_legacy_outbox_entry]";
const DEFAULT_INSTALLED_AP: &str = "/usr/local/bin/ap";

/// Consecutive identical terminal failures that trigger Automatic Pausing.
pub const AUTO_PAUSE_CONSECUTIVE_FAILURES: usize = 3;
/// Failure count over a 30-run trailing window that triggers Auto-Mute (80%, Palantir `muting-pausing-expiration.md:19`).
pub const AUTO_PAUSE_WINDOW_SIZE: usize = 30;
pub const AUTO_PAUSE_WINDOW_FAILURES: usize = 24;
/// Interval for refreshing `object_host` (`local` and `pc`) readings on tick (`MF-04`).
pub const HOST_REFRESH_INTERVAL_SECONDS: u64 = 300;
/// Bounded probe timeout (ms) for refreshing `object_host` (`pc`) readings on tick.
pub const PC_HOST_PROBE_TIMEOUT_MS: u64 = 5_000;
/// Minimal non-blocking probe script for `pc`: prints `<cpus> <load1> <MemAvailable_kB>`.
const PC_HOST_PROBE_SCRIPT: &str = r#"printf '%s %s %s\n' "$(nproc)" "$(cut -d ' ' -f 1 /proc/loadavg)" "$(sed -n 's/^MemAvailable: *\([0-9][0-9]*\) kB$/\1/p' /proc/meminfo 2>/dev/null)""#;
/// Stale heartbeat threshold (seconds) for yielding an interactive Lead's turn on async wait (`MF-05`).
pub const SESSION_STALE_YIELD_SECONDS: u64 = 300;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoPauseRecord {
    pub rule: String,
    pub reason: String,
    pub paused_at: String,
    pub failure_signature: String,
    pub consecutive_failures: usize,
    pub manual: bool,
    #[serde(default)]
    pub mode: RuleMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleOutcomeEntry {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_signature: Option<String>,
    pub at: String,
}

/// One wave exception `lead:start` has seen (`specs/ap/orchestrate.md` R23).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeadCase {
    pub first_seen: u64,
    #[serde(default)]
    pub starts: u8,
    #[serde(default)]
    pub last_start: u64,
    #[serde(default)]
    pub asked: bool,
}

/// One approve turn in flight (`specs/ap/orchestrate.md` R23): the wave it took, the unit, head and
/// packet it judges, the lease's session, the transient unit that runs `ap run`, and its files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeadTurn {
    pub rule: String,
    pub case: String,
    pub wave: String,
    pub intent: String,
    pub unit: String,
    pub head: String,
    pub digest: String,
    pub session: String,
    pub service: String,
    pub out: String,
    pub started: u64,
}

fn default_deliver_pass() -> u8 {
    1
}

fn is_default_deliver_pass(pass: &u8) -> bool {
    *pass == 1
}

fn is_zero_u8(n: &u8) -> bool {
    *n == 0
}

/// Durable post-merge CI wait for `deliver:run` (`MF-04`, `MF-04a`, `specs/ap/orchestrate.md` R22):
/// survives restarts, coalesces incoming merges, and promotes to `deliver_run` once `evaluate_ci_gate`
/// passes while the rule remains active. Optional budget fields preserve `poll_deliver_run`
/// `tip_rechecked` recheck bounds across parking/promotion and are omitted when at defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliverCiWait {
    pub rule: String,
    pub event: String,
    pub target_commit: String,
    pub started_at: u64,
    #[serde(default)]
    pub coalesced: Vec<String>,
    #[serde(default)]
    pub from_again: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tip_rechecked: bool,
    #[serde(
        default = "default_deliver_pass",
        skip_serializing_if = "is_default_deliver_pass"
    )]
    pub pass: u8,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub retries: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub again_merged_commit: Option<String>,
}

/// The delivery a `deliver:run` rule asked the delivery service for, kept until it concludes
/// (`specs/ap/orchestrate.md` R22): at most one at a time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliverPending {
    /// The rule that asked.
    pub rule: String,
    /// The event that started it.
    pub event: String,
    /// The events that arrived while it was pending and were folded into it.
    #[serde(default)]
    pub coalesced: Vec<String>,
    /// True when an event was folded in after the request: one more delivery follows a success.
    #[serde(default)]
    pub again: bool,
    /// 1, or 2 for the second pass after a first pass that installed the engine.
    pub pass: u8,
    /// False while a request is owed (a retry of a transient end, asked on the next tick).
    pub requested: bool,
    /// When the last request was made (UTC seconds).
    pub requested_epoch: u64,
    /// The SHA-256 of the record `last.json` when the request was made, None without one.
    #[serde(default)]
    pub before: Option<String>,
    /// Requests made again after a transient end.
    #[serde(default)]
    pub retries: u8,
    /// The terminal end classified, while its finding is owed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<DeliverTerminal>,
    /// Attempts at the finding of `terminal`.
    #[serde(default)]
    pub finding_tries: u8,
    /// True when this pending entry is a follow-up `again` request after a concluded delivery.
    #[serde(default)]
    pub from_again: bool,
    /// The InvocationID of `ap-deliver.service` when the last request was made, None when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_invocation_id: Option<String>,
    /// The full 40-hex merged commit targeted by this pending delivery, None when unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_commit: Option<String>,
    /// The full 40-hex merged commit of the newest event coalesced for the `p.again` follow-up (F1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub again_merged_commit: Option<String>,
    /// True once this pending entry spent its single bounded recheck (M3/N1/N2/S2).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tip_rechecked: bool,
}

impl DeliverPending {
    /// Refreshes the pending snapshot atomically from `deliver_request`'s pre-start read (`N6`).
    fn rearm(&mut self, b: DeliverBefore, epoch: u64) {
        self.requested = true;
        self.requested_epoch = epoch;
        self.before = b.record;
        self.before_invocation_id = b.invocation_id;
        self.again |= b.running;
    }
}

/// A terminal end of a delivery (`specs/ap/orchestrate.md` R22): the reason, the record's members
/// that name it, and the first 16 hex digits of the record's SHA-256.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliverTerminal {
    pub reason: String,
    pub end: Option<String>,
    pub code: Option<String>,
    pub install: Option<String>,
    pub tip: Option<String>,
    pub digest: String,
}

/// The class of one ended delivery (`specs/ap/orchestrate.md` R22).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliverClass {
    /// `current` or `installed` with every check of the record clean; `engine` when the call
    /// installed the engine alone (`target` `/usr/local/bin/ont`, `specs/ap/deliver.md` R67).
    Success { end: String, engine: bool },
    /// A `refused` end a later request may not meet, with its code.
    Transient(String),
    /// Any other end: the reason.
    Terminal(String),
}

impl Default for DurableState {
    fn default() -> Self {
        Self {
            version: 1,
            next_seq: 1,
            next_event_id: 1,
            sessions: BTreeMap::new(),
            rules: BTreeMap::new(),
            inbox: Vec::new(),
            rule_runs: Vec::new(),
            idempotency_index: BTreeMap::new(),
            notified: BTreeMap::new(),
            last_digest_week: None,
            outbox_seq: 0,
            outbox_pending: Vec::new(),
            failing_conditions: BTreeMap::new(),
            outbox_delivery_failed: false,
            effect_retries: BTreeMap::new(),
            event_rule_done: BTreeMap::new(),
            rule_stats: BTreeMap::new(),
            cooldown_skipped_events: BTreeMap::new(),
            not_executed_events: BTreeMap::new(),
            effect_attempts: BTreeMap::new(),
            deliver_run: None,
            deliver_ci_wait: None,
            lead_cases: BTreeMap::new(),
            lead_turns: BTreeMap::new(),
            lead_busy: BTreeMap::new(),
            question_notified: BTreeSet::new(),
            paused_rules: BTreeMap::new(),
            rule_recent_outcomes: BTreeMap::new(),
            deliver_coalesce_seconds: None,
            first_uninstalled_merge_at: None,
            rule_modes: BTreeMap::new(),
            last_host_refresh_epoch: None,
            last_pc_host_refresh_epoch: None,
            last_shadow_digests: BTreeMap::new(),
        }
    }
}

/// Structured error returned by orchestrator operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrateError {
    pub code: &'static str,
    pub field: String,
    pub detail: String,
}

impl OrchestrateError {
    pub fn new(code: &'static str, field: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            code,
            field: field.into(),
            detail: detail.into(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "error": {
                "code": self.code,
                "field": self.field,
                "detail": self.detail,
            }
        })
    }
}

/// Request to start a new durable session (`ap orchestrate start`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartRequest {
    pub id: String,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub intent: Option<String>,
    #[serde(default)]
    pub risk_tier: RiskTier,
    pub runtime: String,
    pub model: String,
    pub effort: String,
    pub account: String,
    #[serde(default)]
    pub start_running: bool,
}

/// Request to record an idempotent step or suspend for a signal (`ap orchestrate step`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepRequest {
    pub session: String,
    #[serde(default = "default_step_kind")]
    pub kind: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub step_name: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub signal_kind: Option<String>,
    #[serde(default)]
    pub payload: Value,
    /// Optional affinity probe fields: rejected if they differ from the session's pinned affinity.
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub account: Option<String>,
}

fn default_step_kind() -> String {
    "step_run".to_owned()
}

/// Request to deliver a signal and wake a suspended session (`ap orchestrate signal`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalRequest {
    pub session: String,
    pub signal_kind: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub payload: Value,
    #[serde(default)]
    pub resume_state: Option<SessionState>,
}

/// Request to enqueue an inbox event (`ap orchestrate emit`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmitRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub event_kind: String,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub signal_kind: Option<String>,
    #[serde(default)]
    pub payload: Value,
}

/// Outcome of an idempotent `step_run` call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepResult {
    pub status: String,
    pub replayed: bool,
    pub suspended: bool,
    pub zero_compute: bool,
    pub event: SessionEvent,
    pub session: AgentSession,
}

/// Outcome of a `signal_recv` wake call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalResult {
    pub status: String,
    pub woken: bool,
    pub replayed: bool,
    pub event: SessionEvent,
    pub session: AgentSession,
}

/// Summary returned by one `ap orchestrate tick` pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TickReport {
    pub status: String,
    pub idle: bool,
    pub events_processed: usize,
    pub rules_fired: usize,
    pub fallback_fired: usize,
    pub cooldown_skipped: usize,
    pub signals_delivered: usize,
    pub ready_sessions: Vec<String>,
    pub running_sessions: Vec<String>,
    pub waiting_sessions: Vec<String>,
    pub executions: Vec<RuleExecution>,
}

/// Read-only Automate rule health diagnostic (Wave 16 16.5; `specs/ap/orchestrate.md`).
/// Status is strictly `"ok"`, `"degraded"`, or `"unknown"` — NEVER `"idle"`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuleHealth {
    pub rule: String,
    pub status: String,
    pub last_evaluated_at: Option<String>,
    pub last_fired_at: Option<String>,
    pub recent_error_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_mode: Option<RuleMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_conflict: Option<ConflictKind>,
}

/// Read-only breakdown of currently owed-use units reusing `is_typed_use_check` (Wave 16 16.5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwingUseSummary {
    pub total: usize,
    pub typed_use_check_pending: usize,
    pub typed_use_check_units: Vec<String>,
    pub manual_use_text_owing: usize,
    pub manual_use_text_units: Vec<String>,
    #[serde(default)]
    pub manual_legacy_grandfathered: usize,
    #[serde(default)]
    pub manual_legacy_grandfathered_units: Vec<String>,
    #[serde(default)]
    pub manual_post_cutoff_owing: usize,
    #[serde(default)]
    pub manual_post_cutoff_units: Vec<String>,
    #[serde(default)]
    pub actionable_owing_use: usize,
    #[serde(default)]
    pub legacy_manual_cutoff: String,
    #[serde(default)]
    pub truncated: bool,
}

/// Read-only status snapshot returned by `ap orchestrate status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusReport {
    pub status: String,
    pub state_dir: String,
    pub sessions_count: usize,
    pub by_state: BTreeMap<String, usize>,
    pub ledger_count: usize,
    pub waiting_signals: Vec<Value>,
    pub rules_count: usize,
    pub inbox_depth: usize,
    pub sessions: Vec<AgentSession>,
    pub rules: Vec<AutomationRule>,
    pub rule_runs: BTreeMap<String, RuleRunSummary>,
    pub outbox_recent: Vec<OutboxEntry>,
    /// The delivery `deliver:run` asked for and has not concluded (`specs/ap/orchestrate.md` R22).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_run: Option<DeliverPending>,
    /// Durable post-merge CI wait for `deliver:run` (`MF-04`, `MF-04a`, `specs/ap/orchestrate.md` R22).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_ci_wait: Option<DeliverCiWait>,
    /// Per-rule health diagnostics (`"ok" | "degraded" | "unknown"`, never `"idle"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_health: Option<Vec<RuleHealth>>,
    /// Owed-use breakdown computed from live store read when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owing_use: Option<OwingUseSummary>,
    /// Error code when live `owing_use` read failed (distinguishes unreachable store from 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owing_use_error: Option<String>,
    /// Canonical effective rule mode per rule from [`effective_rule_mode`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub effective_modes: BTreeMap<String, RuleMode>,
    /// Mode conflicts reported by [`effective_rule_mode`], keyed by rule name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mode_conflicts: BTreeMap<String, ConflictKind>,
    /// Explicit persisted rule mode map (`Active | Muted | Paused | Disabled`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rule_modes: BTreeMap<String, RuleMode>,
    /// Auto and manual pause/disable records, keyed by rule name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub paused_rules: BTreeMap<String, AutoPauseRecord>,
}

/// Canonical JSON serialization with recursively sorted object keys for stable digests.
fn canonical_value(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut sorted: Vec<(&String, &Value)> = map.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(b.0));
            let mut out = Map::new();
            for (k, val) in sorted {
                out.insert(k.clone(), canonical_value(val));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_value).collect()),
        other => other.clone(),
    }
}

/// Lowercase SHA-256 hex digest of canonical JSON for `payload`.
pub fn payload_digest(payload: &Value) -> String {
    let canonical = canonical_value(payload);
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn idempotency_slot(session: &str, key: &str) -> String {
    format!("{session}\0{key}")
}

fn now_epoch(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn valid_identifier(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/' | b'#')
        })
}

/// Durable orchestrator handle rooted at `state_dir` and reading `store_dir`.
pub struct Orchestrator {
    state_dir: PathBuf,
    store_dir: PathBuf,
}

impl Orchestrator {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self::with_store(state_dir, DEFAULT_STORE_DIR)
    }

    pub fn with_store(state_dir: impl Into<PathBuf>, store_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            store_dir: store_dir.into(),
        }
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn store_dir(&self) -> &Path {
        &self.store_dir
    }

    fn state_path(&self) -> PathBuf {
        self.state_dir.join("state.json")
    }

    fn ledger_path(&self) -> PathBuf {
        self.state_dir.join("ledger.jsonl")
    }

    fn outbox_path(&self) -> PathBuf {
        self.state_dir.join("outbox.jsonl")
    }

    fn lock_path(&self) -> PathBuf {
        self.state_dir.join("orchestrate.lock")
    }

    fn ensure_dir(&self) -> Result<(), OrchestrateError> {
        use std::os::unix::fs::PermissionsExt;
        let existed = self.state_dir.exists();
        fs::create_dir_all(&self.state_dir).map_err(|_| {
            OrchestrateError::new("io_error", "state_dir", "cannot create state directory")
        })?;
        if !existed {
            fs::set_permissions(&self.state_dir, fs::Permissions::from_mode(0o700)).map_err(
                |_| {
                    OrchestrateError::new(
                        "io_error",
                        "state_dir",
                        "cannot set state directory permissions",
                    )
                },
            )?;
        }
        Ok(())
    }

    fn sync_state_dir(&self) -> Result<(), OrchestrateError> {
        let dir = File::open(&self.state_dir).map_err(|_| {
            OrchestrateError::new(
                "io_error",
                "state_dir",
                "cannot open state directory to sync",
            )
        })?;
        dir.sync_all().map_err(|_| {
            OrchestrateError::new("io_error", "state_dir", "cannot sync state directory")
        })?;
        Ok(())
    }

    fn acquire_lock(&self) -> Result<File, OrchestrateError> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        self.ensure_dir()?;
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(self.lock_path())
            .map_err(|_| OrchestrateError::new("io_error", "lock", "cannot open lock file"))?;
        f.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| OrchestrateError::new("io_error", "lock", "cannot chmod lock file"))?;
        match_dir_owner(&self.state_dir, &f)?;
        rustix::fs::flock(&f, rustix::fs::FlockOperation::LockExclusive)
            .map_err(|_| OrchestrateError::new("busy", "lock", "cannot lock state directory"))?;
        Ok(f)
    }

    fn acquire_lock_bounded(&self, timeout: Duration) -> Result<File, OrchestrateError> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        self.ensure_dir()?;
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(self.lock_path())
            .map_err(|_| OrchestrateError::new("io_error", "lock", "cannot open lock file"))?;
        f.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| OrchestrateError::new("io_error", "lock", "cannot chmod lock file"))?;
        match_dir_owner(&self.state_dir, &f)?;
        let start = std::time::Instant::now();
        loop {
            match rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Ok(f),
                Err(rustix::io::Errno::INTR) => {
                    if start.elapsed() >= timeout {
                        return Err(OrchestrateError::new(
                            "busy",
                            "lock",
                            "timed out waiting for orchestrator state lock (EINTR)",
                        ));
                    }
                }
                Err(rustix::io::Errno::WOULDBLOCK) => {
                    if start.elapsed() >= timeout {
                        return Err(OrchestrateError::new(
                            "busy",
                            "lock",
                            "orchestrator state lock is busy (try again after current tick finishes)",
                        ));
                    }
                    std::thread::sleep(SET_COALESCE_LOCK_POLL);
                }
                Err(_) => {
                    return Err(OrchestrateError::new(
                        "busy",
                        "lock",
                        "cannot lock state directory",
                    ));
                }
            }
        }
    }

    /// Flock-protected runtime setter for `deliver_coalesce_seconds` (`R2-MF-5`, `NTH-6`).
    /// Acquires the exact `state_dir/orchestrate.lock` exclusive flock with bounded wait,
    /// reloads `DurableState` inside the lock, updates `deliver_coalesce_seconds`, and writes
    /// atomically via `save_state_atomic`.
    pub fn set_deliver_coalesce(&self, seconds: Option<u64>) -> Result<Value, OrchestrateError> {
        if let Some(s) = seconds
            && s > MAX_DELIVER_COALESCE_SECONDS
        {
            return Err(OrchestrateError::new(
                "usage",
                "seconds",
                format!("coalesce seconds must be 0..={MAX_DELIVER_COALESCE_SECONDS} or default"),
            ));
        }
        let _lock = self.acquire_lock_bounded(SET_COALESCE_LOCK_WAIT)?;
        let mut state = self.load_state()?;
        state.deliver_coalesce_seconds = seconds;
        self.save_state_atomic(&state)?;
        Ok(json!({
            "status": "ok",
            "deliver_coalesce_seconds": effective_coalesce_seconds(&state),
            "override": state.deliver_coalesce_seconds,
            "default": crate::apollo_solver::DEFAULT_DELIVER_COALESCE_SECONDS,
        }))
    }

    pub fn load_state(&self) -> Result<DurableState, OrchestrateError> {
        let path = self.state_path();
        if !path.exists() {
            return Ok(DurableState::default());
        }
        let bytes = fs::read(&path)
            .map_err(|_| OrchestrateError::new("io_error", "state", "cannot read state.json"))?;
        serde_json::from_slice(&bytes)
            .map_err(|_| OrchestrateError::new("state_corrupt", "state", "state.json is malformed"))
    }

    fn load_ledger(&self) -> Result<Vec<SessionEvent>, OrchestrateError> {
        let path = self.ledger_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let text = fs::read_to_string(&path)
            .map_err(|_| OrchestrateError::new("io_error", "ledger", "cannot read ledger.jsonl"))?;
        let mut events = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let ev: SessionEvent = serde_json::from_str(trimmed).map_err(|_| {
                OrchestrateError::new("ledger_corrupt", "ledger", "ledger line is malformed")
            })?;
            events.push(ev);
        }
        Ok(events)
    }

    fn append_ledger(&self, event: &SessionEvent) -> Result<(), OrchestrateError> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        self.ensure_dir()?;
        let mut line = serde_json::to_vec(event).map_err(|_| {
            OrchestrateError::new("io_error", "ledger", "cannot serialize ledger event")
        })?;
        line.push(b'\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.ledger_path())
            .map_err(|_| OrchestrateError::new("io_error", "ledger", "cannot open ledger.jsonl"))?;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| {
                OrchestrateError::new("io_error", "ledger", "cannot chmod ledger.jsonl")
            })?;
        match_dir_owner(&self.state_dir, &file)?;
        file.write_all(&line).map_err(|_| {
            OrchestrateError::new("io_error", "ledger", "cannot append to ledger.jsonl")
        })?;
        file.sync_all()
            .map_err(|_| OrchestrateError::new("io_error", "ledger", "cannot sync ledger.jsonl"))?;
        Ok(())
    }

    fn save_state_atomic(&self, state: &DurableState) -> Result<(), OrchestrateError> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        self.ensure_dir()?;
        let bytes = serde_json::to_vec_pretty(state).map_err(|_| {
            OrchestrateError::new("io_error", "state", "cannot serialize state.json")
        })?;
        let tmp = self
            .state_dir
            .join(format!(".state.json.tmp.{}", std::process::id()));
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|_| {
                    OrchestrateError::new("io_error", "state", "cannot create temporary state file")
                })?;
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|_| {
                    OrchestrateError::new("io_error", "state", "cannot chmod temporary state file")
                })?;
            match_dir_owner(&self.state_dir, &file)?;
            file.write_all(&bytes).map_err(|_| {
                OrchestrateError::new("io_error", "state", "cannot write temporary state file")
            })?;
            file.sync_all().map_err(|_| {
                OrchestrateError::new("io_error", "state", "cannot sync temporary state file")
            })?;
        }
        fs::rename(&tmp, self.state_path()).map_err(|_| {
            let _ = fs::remove_file(&tmp);
            OrchestrateError::new("io_error", "state", "cannot atomically replace state.json")
        })?;
        // Fsync parent directory after rename so a state.json commit cannot roll back after
        // subsequent outbox.jsonl appends hit disk.
        self.sync_state_dir()?;
        Ok(())
    }

    /// Start a new durable session, pinning its L3 `(runtime, model, effort, account)` affinity
    /// (`specs/ap/orchestrate.md` R1, R2).
    pub fn start_session(
        &self,
        req: &StartRequest,
        now: SystemTime,
    ) -> Result<(AgentSession, bool), OrchestrateError> {
        if !valid_identifier(&req.id, 128) {
            return Err(OrchestrateError::new(
                "invalid_input",
                "id",
                "id must be 1..=128 safe identifier characters",
            ));
        }
        for (field, val) in [
            ("runtime", req.runtime.as_str()),
            ("model", req.model.as_str()),
            ("effort", req.effort.as_str()),
            ("account", req.account.as_str()),
        ] {
            if val.trim().is_empty() || val.len() > 200 {
                return Err(OrchestrateError::new(
                    "invalid_input",
                    field,
                    "affinity field must be non-empty and <= 200 bytes",
                ));
            }
        }
        let _lock = self.acquire_lock()?;
        let mut state = self.load_state()?;
        if let Some(existing) = state.sessions.get(&req.id) {
            if existing.runtime == req.runtime
                && existing.model == req.model
                && existing.effort == req.effort
                && existing.account == req.account
            {
                return Ok((existing.clone(), true));
            }
            return Err(OrchestrateError::new(
                "affinity_immutable",
                "affinity",
                "session affinity (runtime, model, effort, account) cannot change after start",
            ));
        }
        let ts = stamp(now);
        let seq = state.next_seq;
        state.next_seq += 1;
        let initial_state = if req.start_running {
            SessionState::Running
        } else {
            SessionState::Queued
        };
        let session = AgentSession {
            id: req.id.clone(),
            unit: req.unit.clone(),
            intent: req.intent.clone(),
            risk_tier: req.risk_tier,
            state: initial_state,
            runtime: req.runtime.clone(),
            model: req.model.clone(),
            effort: req.effort.clone(),
            account: req.account.clone(),
            signal_kind: None,
            ledger_seq: seq,
            created_at: ts.clone(),
            updated_at: ts.clone(),
        };
        let start_payload = json!({
            "runtime": req.runtime,
            "model": req.model,
            "effort": req.effort,
            "account": req.account,
            "risk_tier": req.risk_tier,
        });
        let ev = SessionEvent {
            seq,
            session: req.id.clone(),
            kind: EventKind::Checkpoint,
            idempotency_key: format!("session_start:{}", req.id),
            step_name: "session_start".to_owned(),
            outcome: "started".to_owned(),
            payload_digest: payload_digest(&start_payload),
            payload: start_payload,
            at: ts,
        };
        state
            .idempotency_index
            .insert(idempotency_slot(&req.id, &ev.idempotency_key), seq);
        state.sessions.insert(req.id.clone(), session.clone());
        self.append_ledger(&ev)?;
        self.save_state_atomic(&state)?;
        Ok((session, false))
    }

    /// Execute an idempotent durable step (`specs/ap/orchestrate.md` R3, R4):
    /// if `(session, idempotency_key)` was already recorded, short-circuits and returns the cached
    /// ledger entry without appending a duplicate or mutating session state.
    pub fn step_run(
        &self,
        session_id: &str,
        idempotency_key: &str,
        step_name: &str,
        outcome: &str,
        payload: Value,
        now: SystemTime,
    ) -> Result<StepResult, OrchestrateError> {
        if !valid_identifier(session_id, 128) {
            return Err(OrchestrateError::new(
                "invalid_input",
                "session",
                "invalid session id",
            ));
        }
        if idempotency_key.trim().is_empty() || idempotency_key.len() > 200 {
            return Err(OrchestrateError::new(
                "invalid_input",
                "idempotency_key",
                "idempotency_key must be 1..=200 bytes",
            ));
        }
        if step_name.trim().is_empty() || step_name.len() > 128 {
            return Err(OrchestrateError::new(
                "invalid_input",
                "step_name",
                "step_name must be 1..=128 bytes",
            ));
        }
        let _lock = self.acquire_lock()?;
        let mut state = self.load_state()?;
        let Some(existing_session) = state.sessions.get(session_id).cloned() else {
            return Err(OrchestrateError::new(
                "session_not_found",
                "session",
                "unknown session",
            ));
        };
        let slot = idempotency_slot(session_id, idempotency_key);
        if let Some(&cached_seq) = state.idempotency_index.get(&slot) {
            let ledger = self.load_ledger()?;
            if let Some(cached) = ledger.into_iter().find(|e| e.seq == cached_seq) {
                return Ok(StepResult {
                    status: "ok".to_owned(),
                    replayed: true,
                    suspended: existing_session.state == SessionState::WaitingSignal,
                    zero_compute: existing_session.state == SessionState::WaitingSignal,
                    event: cached,
                    session: existing_session,
                });
            }
            return Err(OrchestrateError::new(
                "ledger_corrupt",
                "ledger",
                "indexed idempotency sequence missing from ledger",
            ));
        }
        if existing_session.state.is_terminal() {
            return Err(OrchestrateError::new(
                "session_terminal",
                "session",
                "cannot run step on completed or failed session",
            ));
        }
        if existing_session.state == SessionState::WaitingSignal {
            return Err(OrchestrateError::new(
                "session_waiting_signal",
                "session",
                "session is suspended waiting for signal; deliver signal first",
            ));
        }
        let ts = stamp(now);
        let seq = state.next_seq;
        state.next_seq += 1;
        let ev = SessionEvent {
            seq,
            session: session_id.to_owned(),
            kind: EventKind::StepRun,
            idempotency_key: idempotency_key.to_owned(),
            step_name: step_name.to_owned(),
            outcome: outcome.to_owned(),
            payload_digest: payload_digest(&payload),
            payload,
            at: ts.clone(),
        };
        let Some(sess) = state.sessions.get_mut(session_id) else {
            return Err(OrchestrateError::new(
                "session_not_found",
                "session",
                "unknown session",
            ));
        };
        sess.state = SessionState::Running;
        sess.ledger_seq = seq;
        sess.updated_at = ts;
        let updated = sess.clone();
        state.idempotency_index.insert(slot, seq);
        self.append_ledger(&ev)?;
        self.save_state_atomic(&state)?;
        Ok(StepResult {
            status: "ok".to_owned(),
            replayed: false,
            suspended: false,
            zero_compute: false,
            event: ev,
            session: updated,
        })
    }

    /// Suspend a session at zero compute until `signal_kind` arrives (`specs/ap/orchestrate.md` R5).
    pub fn signal_wait(
        &self,
        session_id: &str,
        signal_kind: &str,
        idempotency_key: Option<&str>,
        step_name: Option<&str>,
        now: SystemTime,
    ) -> Result<StepResult, OrchestrateError> {
        if !valid_identifier(session_id, 128) {
            return Err(OrchestrateError::new(
                "invalid_input",
                "session",
                "invalid session id",
            ));
        }
        if !valid_identifier(signal_kind, 128) {
            return Err(OrchestrateError::new(
                "invalid_input",
                "signal_kind",
                "signal_kind must be 1..=128 safe identifier characters",
            ));
        }
        let _lock = self.acquire_lock()?;
        let mut state = self.load_state()?;
        let Some(existing) = state.sessions.get(session_id).cloned() else {
            return Err(OrchestrateError::new(
                "session_not_found",
                "session",
                "unknown session",
            ));
        };
        let key = idempotency_key.map_or_else(
            || format!("signal_wait:{signal_kind}:{}", state.next_seq),
            str::to_owned,
        );
        let slot = idempotency_slot(session_id, &key);
        if let Some(&cached_seq) = state.idempotency_index.get(&slot) {
            let ledger = self.load_ledger()?;
            if let Some(cached) = ledger.into_iter().find(|e| e.seq == cached_seq) {
                return Ok(StepResult {
                    status: "ok".to_owned(),
                    replayed: true,
                    suspended: existing.state == SessionState::WaitingSignal,
                    zero_compute: existing.state == SessionState::WaitingSignal,
                    event: cached,
                    session: existing,
                });
            }
        }
        if existing.state.is_terminal() {
            return Err(OrchestrateError::new(
                "session_terminal",
                "session",
                "cannot suspend a terminal session",
            ));
        }
        let ts = stamp(now);
        let seq = state.next_seq;
        state.next_seq += 1;
        let payload = json!({"signal_kind": signal_kind});
        let ev = SessionEvent {
            seq,
            session: session_id.to_owned(),
            kind: EventKind::SignalWait,
            idempotency_key: key,
            step_name: step_name.unwrap_or("signal_wait").to_owned(),
            outcome: "waiting_signal".to_owned(),
            payload_digest: payload_digest(&payload),
            payload,
            at: ts.clone(),
        };
        let Some(sess) = state.sessions.get_mut(session_id) else {
            return Err(OrchestrateError::new(
                "session_not_found",
                "session",
                "unknown session",
            ));
        };
        sess.state = SessionState::WaitingSignal;
        sess.signal_kind = Some(signal_kind.to_owned());
        sess.ledger_seq = seq;
        sess.updated_at = ts;
        let updated = sess.clone();
        state.idempotency_index.insert(slot, seq);
        self.append_ledger(&ev)?;
        self.save_state_atomic(&state)?;
        Ok(StepResult {
            status: "ok".to_owned(),
            replayed: false,
            suspended: true,
            zero_compute: true,
            event: ev,
            session: updated,
        })
    }

    /// Deliver a signal to wake a session suspended in `WaitingSignal` (`specs/ap/orchestrate.md` R5).
    pub fn signal_recv(
        &self,
        session_id: &str,
        signal_kind: &str,
        payload: Value,
        idempotency_key: Option<&str>,
        resume_state: Option<SessionState>,
        now: SystemTime,
    ) -> Result<SignalResult, OrchestrateError> {
        let target_state = resume_state.unwrap_or(SessionState::Queued);
        if !matches!(target_state, SessionState::Queued | SessionState::Running) {
            return Err(OrchestrateError::new(
                "invalid_input",
                "resume_state",
                "resume_state must be queued or running",
            ));
        }
        let _lock = self.acquire_lock()?;
        let mut state = self.load_state()?;
        let Some(existing) = state.sessions.get(session_id).cloned() else {
            return Err(OrchestrateError::new(
                "session_not_found",
                "session",
                "unknown session",
            ));
        };
        let key = idempotency_key.map_or_else(
            || format!("signal_recv:{signal_kind}:{}", state.next_seq),
            str::to_owned,
        );
        let slot = idempotency_slot(session_id, &key);
        if let Some(&cached_seq) = state.idempotency_index.get(&slot) {
            let ledger = self.load_ledger()?;
            if let Some(cached) = ledger.into_iter().find(|e| e.seq == cached_seq) {
                return Ok(SignalResult {
                    status: "ok".to_owned(),
                    woken: false,
                    replayed: true,
                    event: cached,
                    session: existing,
                });
            }
        }
        if existing.state != SessionState::WaitingSignal {
            return Err(OrchestrateError::new(
                "session_not_waiting",
                "session",
                "session is not in waiting_signal state",
            ));
        }
        if existing.signal_kind.as_deref() != Some(signal_kind) {
            return Err(OrchestrateError::new(
                "signal_mismatch",
                "signal_kind",
                "signal_kind does not match what the session is waiting on",
            ));
        }
        let ts = stamp(now);
        let seq = state.next_seq;
        state.next_seq += 1;
        let ev = SessionEvent {
            seq,
            session: session_id.to_owned(),
            kind: EventKind::SignalRecv,
            idempotency_key: key,
            step_name: format!("signal:{signal_kind}"),
            outcome: "woken".to_owned(),
            payload_digest: payload_digest(&payload),
            payload,
            at: ts.clone(),
        };
        let Some(sess) = state.sessions.get_mut(session_id) else {
            return Err(OrchestrateError::new(
                "session_not_found",
                "session",
                "unknown session",
            ));
        };
        sess.state = target_state;
        sess.signal_kind = None;
        sess.ledger_seq = seq;
        sess.updated_at = ts;
        let updated = sess.clone();
        state.idempotency_index.insert(slot, seq);
        self.append_ledger(&ev)?;
        self.save_state_atomic(&state)?;
        Ok(SignalResult {
            status: "ok".to_owned(),
            woken: true,
            replayed: false,
            event: ev,
            session: updated,
        })
    }

    /// Execute a `StepRequest`, enforcing L3 session-boundary affinity immutability before dispatch.
    pub fn execute_step(
        &self,
        req: &StepRequest,
        now: SystemTime,
    ) -> Result<StepResult, OrchestrateError> {
        // Guard L3 session-boundary affinity: if caller specifies any affinity field, it MUST match
        // the session's pinned affinity!
        {
            let _lock = self.acquire_lock()?;
            let state = self.load_state()?;
            if let Some(sess) = state.sessions.get(&req.session) {
                let mismatches = [
                    req.runtime.as_deref().is_some_and(|v| v != sess.runtime),
                    req.model.as_deref().is_some_and(|v| v != sess.model),
                    req.effort.as_deref().is_some_and(|v| v != sess.effort),
                    req.account.as_deref().is_some_and(|v| v != sess.account),
                ];
                if mismatches.into_iter().any(|m| m) {
                    return Err(OrchestrateError::new(
                        "affinity_immutable",
                        "affinity",
                        "L3 session-boundary affinity cannot be mutated mid-session",
                    ));
                }
            }
        }
        match req.kind.as_str() {
            "step_run" => {
                let key = req.idempotency_key.as_deref().ok_or_else(|| {
                    OrchestrateError::new(
                        "invalid_input",
                        "idempotency_key",
                        "step_run requires idempotency_key",
                    )
                })?;
                let name = req.step_name.as_deref().ok_or_else(|| {
                    OrchestrateError::new(
                        "invalid_input",
                        "step_name",
                        "step_run requires step_name",
                    )
                })?;
                let outcome = req.outcome.as_deref().unwrap_or("ok");
                self.step_run(&req.session, key, name, outcome, req.payload.clone(), now)
            }
            "signal_wait" => {
                let sig = req.signal_kind.as_deref().ok_or_else(|| {
                    OrchestrateError::new(
                        "invalid_input",
                        "signal_kind",
                        "signal_wait requires signal_kind",
                    )
                })?;
                self.signal_wait(
                    &req.session,
                    sig,
                    req.idempotency_key.as_deref(),
                    req.step_name.as_deref(),
                    now,
                )
            }
            "checkpoint" | "complete" | "fail" | "pause" => self.transition_step(req, now),
            _ => Err(OrchestrateError::new(
                "invalid_input",
                "kind",
                "unsupported step kind",
            )),
        }
    }

    fn transition_step(
        &self,
        req: &StepRequest,
        now: SystemTime,
    ) -> Result<StepResult, OrchestrateError> {
        let _lock = self.acquire_lock()?;
        let mut state = self.load_state()?;
        let Some(existing) = state.sessions.get(&req.session).cloned() else {
            return Err(OrchestrateError::new(
                "session_not_found",
                "session",
                "unknown session",
            ));
        };
        let key = req
            .idempotency_key
            .clone()
            .unwrap_or_else(|| format!("{}:{}:{}", req.kind, req.session, state.next_seq));
        let slot = idempotency_slot(&req.session, &key);
        if let Some(&cached_seq) = state.idempotency_index.get(&slot) {
            let ledger = self.load_ledger()?;
            if let Some(cached) = ledger.into_iter().find(|e| e.seq == cached_seq) {
                return Ok(StepResult {
                    status: "ok".to_owned(),
                    replayed: true,
                    suspended: existing.state == SessionState::WaitingSignal,
                    zero_compute: existing.state == SessionState::WaitingSignal,
                    event: cached,
                    session: existing,
                });
            }
        }
        let (ev_kind, new_state, default_outcome) = match req.kind.as_str() {
            "complete" => (EventKind::Checkpoint, SessionState::Completed, "completed"),
            "fail" => (EventKind::Error, SessionState::Failed, "failed"),
            "pause" => (EventKind::Checkpoint, SessionState::Paused, "paused"),
            _ => (EventKind::Checkpoint, existing.state, "checkpoint"),
        };
        let ts = stamp(now);
        let seq = state.next_seq;
        state.next_seq += 1;
        let ev = SessionEvent {
            seq,
            session: req.session.clone(),
            kind: ev_kind,
            idempotency_key: key,
            step_name: req.step_name.clone().unwrap_or_else(|| req.kind.clone()),
            outcome: req
                .outcome
                .clone()
                .unwrap_or_else(|| default_outcome.to_owned()),
            payload_digest: payload_digest(&req.payload),
            payload: req.payload.clone(),
            at: ts.clone(),
        };
        let Some(sess) = state.sessions.get_mut(&req.session) else {
            return Err(OrchestrateError::new(
                "session_not_found",
                "session",
                "unknown session",
            ));
        };
        sess.state = new_state;
        if new_state != SessionState::WaitingSignal {
            sess.signal_kind = None;
        }
        sess.ledger_seq = seq;
        sess.updated_at = ts;
        let updated = sess.clone();
        state.idempotency_index.insert(slot, seq);
        self.append_ledger(&ev)?;
        self.save_state_atomic(&state)?;
        Ok(StepResult {
            status: "ok".to_owned(),
            replayed: false,
            suspended: false,
            zero_compute: false,
            event: ev,
            session: updated,
        })
    }

    fn read_outbox_entries(&self) -> Result<Vec<OutboxEntry>, OrchestrateError> {
        let path = self.outbox_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let bytes = fs::read(&path)
            .map_err(|_| OrchestrateError::new("io_error", "outbox", "cannot read outbox.jsonl"))?;
        parse_outbox_bytes(&bytes)
    }

    fn max_outbox_seq_in_file(&self) -> u64 {
        let path = self.outbox_path();
        let Ok(bytes) = fs::read(&path) else {
            return 0;
        };
        bytes
            .split(|&b| b == b'\n')
            .filter_map(|line| {
                let trimmed = line.trim_ascii();
                if trimmed.is_empty() {
                    return None;
                }
                let entry = serde_json::from_slice::<OutboxEntry>(trimmed).ok()?;
                parse_outbox_seq_id(&entry.id)
            })
            .max()
            .unwrap_or(0)
    }

    fn append_outbox(&self, entry: &OutboxEntry) -> Result<(), OrchestrateError> {
        use std::io::{Seek, SeekFrom};
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        self.ensure_dir()?;
        let sanitized = sanitize_outbox_entry(entry);
        let mut line = serde_json::to_vec(&sanitized).map_err(|_| {
            OrchestrateError::new("io_error", "outbox", "cannot serialize outbox entry")
        })?;
        line.push(b'\n');
        let path = self.outbox_path();
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(|_| OrchestrateError::new("io_error", "outbox", "cannot open outbox.jsonl"))?;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| {
                OrchestrateError::new("io_error", "outbox", "cannot chmod outbox.jsonl")
            })?;
        match_dir_owner(&self.state_dir, &file)?;
        let len = file
            .metadata()
            .map_err(|_| OrchestrateError::new("io_error", "outbox", "cannot stat outbox.jsonl"))?
            .len();
        if len > 0 {
            file.seek(SeekFrom::End(-1)).map_err(|_| {
                OrchestrateError::new("io_error", "outbox", "cannot seek outbox.jsonl")
            })?;
            let mut last = [0u8; 1];
            file.read_exact(&mut last).map_err(|_| {
                OrchestrateError::new("io_error", "outbox", "cannot read outbox.jsonl")
            })?;
            if last[0] != b'\n' {
                line.insert(0, b'\n');
            }
        }
        file.seek(SeekFrom::End(0))
            .map_err(|_| OrchestrateError::new("io_error", "outbox", "cannot seek outbox.jsonl"))?;
        file.write_all(&line).map_err(|_| {
            OrchestrateError::new("io_error", "outbox", "cannot append to outbox.jsonl")
        })?;
        file.sync_all()
            .map_err(|_| OrchestrateError::new("io_error", "outbox", "cannot sync outbox.jsonl"))?;
        Ok(())
    }

    fn deliver_pending_outbox(&self, pending: &[OutboxEntry]) -> Result<(), OrchestrateError> {
        if pending.is_empty() {
            return Ok(());
        }
        let existing: Vec<OutboxEntry> = self
            .read_outbox_entries()?
            .iter()
            .map(sanitize_outbox_entry)
            .collect();
        let tail_start = existing.len().saturating_sub(pending.len());
        // Deduplicate on sanitized `(id, rule, event)` so a restored `state.json` reusing an id
        // cannot suppress a different `(rule, event)` notification.
        let tail_ids: BTreeSet<(&str, &str, &str)> = existing[tail_start..]
            .iter()
            .filter(|e| !e.id.is_empty())
            .map(|e| (e.id.as_str(), e.rule.as_str(), e.event.as_str()))
            .collect();
        for entry in pending {
            let sanitized = sanitize_outbox_entry(entry);
            if !tail_ids.contains(&(
                sanitized.id.as_str(),
                sanitized.rule.as_str(),
                sanitized.event.as_str(),
            )) {
                self.append_outbox(&sanitized)?;
            }
        }
        Ok(())
    }

    /// Register or replace a Palantir Automate rule (`specs/ap/orchestrate.md` R6).
    pub fn upsert_rule(&self, rule: AutomationRule) -> Result<AutomationRule, OrchestrateError> {
        if !valid_identifier(&rule.name, 128) {
            return Err(OrchestrateError::new(
                "invalid_input",
                "name",
                "rule name must be 1..=128 safe identifier characters",
            ));
        }
        if !valid_identifier(&rule.event_kind, 128) {
            return Err(OrchestrateError::new(
                "invalid_input",
                "event_kind",
                "event_kind must be 1..=128 safe identifier characters",
            ));
        }
        if !ALLOWED_EFFECTS.contains(&rule.effect_action.as_str()) {
            return Err(OrchestrateError::new(
                "invalid_effect",
                "effect_action",
                "effect_action must be one of: notify:local, unit:used, deliver:run, lead:start",
            ));
        }
        if rule.effect_action == LEAD_START {
            if !LEAD_START_EVENT_KINDS.contains(&rule.event_kind.as_str()) {
                return Err(OrchestrateError::new(
                    "invalid_input",
                    "event_kind",
                    "a lead:start rule names wave_exception",
                ));
            }
            if !rule.request.as_deref().is_some_and(valid_request_key) {
                return Err(OrchestrateError::new(
                    "invalid_input",
                    "request",
                    "a lead:start rule names the request it takes a wave by",
                ));
            }
        } else if rule.request.is_some() {
            return Err(OrchestrateError::new(
                "invalid_input",
                "request",
                "only a lead:start rule names a request",
            ));
        }
        if rule.effect_action == DELIVER_RUN
            && !DELIVER_RUN_EVENT_KINDS.contains(&rule.event_kind.as_str())
        {
            return Err(OrchestrateError::new(
                "invalid_input",
                "event_kind",
                "a deliver:run rule watches unit_merged",
            ));
        }
        if rule.effect_action == UNIT_USED
            && !UNIT_USED_EVENT_KINDS.contains(&rule.event_kind.as_str())
        {
            return Err(OrchestrateError::new(
                "invalid_input",
                "event_kind",
                "a unit:used rule watches merge_installed or run_closed_for_use",
            ));
        }
        if let Some(fb) = &rule.fallback_action
            && !ALLOWED_FALLBACKS.contains(&fb.as_str())
        {
            return Err(OrchestrateError::new(
                "invalid_effect",
                "fallback_action",
                "fallback_action must be one of: notify:local",
            ));
        }
        if let Some(retries) = rule.max_retries
            && !(MIN_EFFECT_RETRIES..=MAX_EFFECT_RETRIES).contains(&retries)
        {
            return Err(OrchestrateError::new(
                "invalid_input",
                "max_retries",
                "max_retries must be between 1 and 5",
            ));
        }
        let _lock = self.acquire_lock()?;
        let mut state = self.load_state()?;
        // Never clear or overwrite non-Active entries in `rule_modes` or `paused_rules`.
        let has_non_active_mode = state
            .rule_modes
            .get(&rule.name)
            .is_some_and(|m| *m != RuleMode::Active);
        let has_pause_record = state.paused_rules.contains_key(&rule.name);
        let mut saved = rule;
        if has_non_active_mode || has_pause_record {
            saved.enabled = false;
        }
        state.rules.insert(saved.name.clone(), saved.clone());
        prune_notified_rules(&mut state);
        self.save_state_atomic(&state)?;
        Ok(saved)
    }

    /// Enqueue an event into the durable always-on inbox (`specs/ap/orchestrate.md` R7).
    pub fn emit_event(
        &self,
        req: &EmitRequest,
        now: SystemTime,
    ) -> Result<InboxEvent, OrchestrateError> {
        if !valid_identifier(&req.event_kind, 128) {
            return Err(OrchestrateError::new(
                "invalid_input",
                "event_kind",
                "event_kind must be 1..=128 safe identifier characters",
            ));
        }
        let _lock = self.acquire_lock()?;
        let mut state = self.load_state()?;
        let id = match &req.id {
            Some(explicit) => {
                if !valid_identifier(explicit, 128) {
                    return Err(OrchestrateError::new(
                        "invalid_input",
                        "id",
                        "event id must be 1..=128 safe identifier characters",
                    ));
                }
                if let Some(existing) = state.inbox.iter().find(|e| e.id == *explicit) {
                    return Ok(existing.clone());
                }
                explicit.clone()
            }
            None => {
                let seq = state.next_event_id;
                state.next_event_id += 1;
                format!("evt-{seq}")
            }
        };
        let event = InboxEvent {
            id,
            event_kind: req.event_kind.clone(),
            session: req.session.clone(),
            signal_kind: req.signal_kind.clone(),
            payload: req.payload.clone(),
            emitted_at: stamp(now),
            emitted_epoch: now_epoch(now),
            processed: false,
        };
        state.inbox.push(event.clone());
        self.save_state_atomic(&state)?;
        Ok(event)
    }

    /// Drain inbox events, poll enabled store-backed synthetic events (`finding_urgent`,
    /// `weekly_digest`), deliver matching signals, evaluate Palantir Automate rules with
    /// cooldown & fallback, and preserve L3 session affinity (`specs/ap/orchestrate.md` R2, R6, R7, R8, R10–R12).
    ///
    /// When the inbox has no unprocessed events and no enabled store rule has work, performs zero
    /// store calls, zero mutations, and zero disk writes!
    pub fn tick(&self, now: SystemTime) -> Result<TickReport, OrchestrateError> {
        self.tick_with(&mut Host, now)
    }

    /// Like `tick`, executing `ont` subprocess calls through `sys` so tests can supply a fake `System`.
    pub fn tick_with(
        &self,
        sys: &mut impl System,
        now: SystemTime,
    ) -> Result<TickReport, OrchestrateError> {
        // Fast zero-work idle path if state directory doesn't exist yet.
        if !self.state_path().exists() {
            return Ok(TickReport {
                status: "ok".to_owned(),
                idle: true,
                events_processed: 0,
                rules_fired: 0,
                fallback_fired: 0,
                cooldown_skipped: 0,
                signals_delivered: 0,
                ready_sessions: Vec::new(),
                running_sessions: Vec::new(),
                waiting_sessions: Vec::new(),
                executions: Vec::new(),
            });
        }
        let _lock = self.acquire_lock()?;
        let mut state = self.load_state()?;
        let notified_pruned = prune_notified_rules(&mut state);
        let has_unprocessed = state.inbox.iter().any(|e| !e.processed);
        let has_finding_urgent_rule = state
            .rules
            .values()
            .any(|r| rule_evaluates(&state, r) && r.event_kind == "finding_urgent");
        let has_weekly_digest_rule = state
            .rules
            .values()
            .any(|r| rule_evaluates(&state, r) && r.event_kind == "weekly_digest");
        let current_week = iso_week_year(now);
        let needs_weekly_digest = has_weekly_digest_rule
            && state.last_digest_week.as_deref() != Some(current_week.as_str());
        // The level rules (R21, R22, R23) read the store on each tick they are enabled; an approve
        // turn under way is followed even with its rule disabled.
        let has_level_work = state
            .rules
            .values()
            .any(|r| rule_evaluates(&state, r) && is_level_effect(&r.effect_action))
            || !state.lead_turns.is_empty();

        if state.outbox_pending.is_empty()
            && !has_unprocessed
            && !has_finding_urgent_rule
            && !needs_weekly_digest
            && state.deliver_run.is_none()
            && state.deliver_ci_wait.is_none()
            && !has_level_work
        {
            if notified_pruned {
                self.save_state_atomic(&state)?;
            }
            let (ready, running, waiting) = classify_sessions(&state.sessions);
            return Ok(TickReport {
                status: "ok".to_owned(),
                idle: true,
                events_processed: 0,
                rules_fired: 0,
                fallback_fired: 0,
                cooldown_skipped: 0,
                signals_delivered: 0,
                ready_sessions: ready,
                running_sessions: running,
                waiting_sessions: waiting,
                executions: Vec::new(),
            });
        }

        let ts = stamp(now);
        let epoch = now_epoch(now);
        let mut counters = TickCounters::default();
        let mut state_dirty = notified_pruned;
        let mut synthetic_events: Vec<(InboxEvent, SyntheticKind)> = Vec::new();

        // 1. Poll open urgent findings if any enabled rule watches `finding_urgent`.
        if has_finding_urgent_rule {
            match fetch_open_urgent_findings(sys, &self.store_dir) {
                Ok(findings) => {
                    if state.failing_conditions.remove("finding_urgent").is_some() {
                        state_dirty = true;
                    }
                    let open_urgent_keys: BTreeSet<String> =
                        findings.iter().map(|f| f.key.clone()).collect();
                    let before_len = state.notified.len();
                    state.notified.retain(|k, _| open_urgent_keys.contains(k));
                    if state.notified.len() != before_len {
                        state_dirty = true;
                    }
                    if retain_open_urgent_event_markers(
                        &mut state.cooldown_skipped_events,
                        &open_urgent_keys,
                    ) {
                        state_dirty = true;
                    }
                    if retain_open_urgent_event_markers(
                        &mut state.not_executed_events,
                        &open_urgent_keys,
                    ) {
                        state_dirty = true;
                    }
                    for f in findings {
                        let ev = InboxEvent {
                            id: format!("finding-urgent:{}", f.key),
                            event_kind: "finding_urgent".to_owned(),
                            session: None,
                            signal_kind: None,
                            payload: json!({
                                "finding": f.key,
                                "severity": f.severity,
                                "kind": f.kind,
                                "detector": f.detector,
                                "summary": f.summary,
                            }),
                            emitted_at: ts.clone(),
                            emitted_epoch: epoch,
                            processed: false,
                        };
                        synthetic_events.push((ev, SyntheticKind::FindingUrgent(f.key)));
                    }
                }
                Err(_) => {
                    if record_condition_failure(
                        &mut state,
                        "finding_urgent",
                        "store-refused:finding_urgent",
                        &ts,
                        &mut counters,
                    ) {
                        state_dirty = true;
                    }
                }
            }
        }

        // 2. Poll weekly digest counts & oldest open act keys once per ISO week.
        if needs_weekly_digest {
            if retain_current_digest_markers(&mut state.cooldown_skipped_events, &current_week) {
                state_dirty = true;
            }
            if retain_current_digest_markers(&mut state.not_executed_events, &current_week) {
                state_dirty = true;
            }
            match fetch_weekly_digest(sys, &self.store_dir) {
                Ok((counts, oldest_act)) => {
                    if state.failing_conditions.remove("weekly_digest").is_some() {
                        state_dirty = true;
                    }
                    let ev = InboxEvent {
                        id: format!("digest:{current_week}"),
                        event_kind: "weekly_digest".to_owned(),
                        session: None,
                        signal_kind: None,
                        payload: json!({
                            "week": current_week,
                            "counts": counts,
                            "oldest_act": oldest_act,
                        }),
                        emitted_at: ts.clone(),
                        emitted_epoch: epoch,
                        processed: false,
                    };
                    synthetic_events.push((ev, SyntheticKind::WeeklyDigest(current_week.clone())));
                }
                Err(_) => {
                    let err_id = format!("store-refused:weekly_digest:{current_week}");
                    if record_condition_failure(
                        &mut state,
                        "weekly_digest",
                        &err_id,
                        &ts,
                        &mut counters,
                    ) {
                        state_dirty = true;
                    }
                }
            }
        }

        // 2b. Follow the one delivery `deliver:run` asked for (`R22`): conclude it when the service
        // has ended, ask again when owed. Its outbox line and its `deliver_terminal` event are
        // staged in memory with everything else.
        let deliver_file_max = if state.deliver_run.is_some() {
            self.max_outbox_seq_in_file()
        } else {
            0
        };
        if poll_deliver_run(
            sys,
            &self.store_dir,
            &mut state,
            &ts,
            epoch,
            deliver_file_max,
            &mut counters,
        ) {
            state_dirty = true;
        }

        let pending_indices: Vec<usize> = state
            .inbox
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.processed)
            .map(|(i, _)| i)
            .collect();

        if state.outbox_pending.is_empty()
            && pending_indices.is_empty()
            && synthetic_events.is_empty()
            && !state_dirty
            && !has_level_work
            && state.deliver_ci_wait.is_none()
        {
            let (ready, running, waiting) = classify_sessions(&state.sessions);
            return Ok(TickReport {
                status: "ok".to_owned(),
                idle: true,
                events_processed: 0,
                rules_fired: 0,
                fallback_fired: 0,
                cooldown_skipped: 0,
                signals_delivered: 0,
                ready_sessions: ready,
                running_sessions: running,
                waiting_sessions: waiting,
                executions: Vec::new(),
            });
        }

        // Read highest existing `n<seq>` in outbox.jsonl before staging so a rolled-back
        // `state.json` never reuses an existing id.
        let file_max_outbox_seq = if pending_indices.is_empty()
            && synthetic_events.is_empty()
            && !has_level_work
            && state.deliver_ci_wait.is_none()
        {
            0
        } else {
            self.max_outbox_seq_in_file()
        };

        // 3. Decide in memory: drain persistent inbox events.
        for idx in pending_indices {
            let event = state.inbox[idx].clone();
            let needed = pending_notify_slots_needed(&state, &event, epoch, None);
            if needed > 0
                && state.outbox_pending.len().saturating_add(needed) > OUTBOX_PENDING_LIMIT
            {
                continue;
            }
            counters.events_processed += 1;

            // Direct signal delivery from inbox event if matching a WaitingSignal session.
            if let (Some(sess_id), Some(sig_kind)) = (&event.session, &event.signal_kind)
                && let Some(sess) = state.sessions.get_mut(sess_id)
                && sess.state == SessionState::WaitingSignal
                && sess.signal_kind.as_deref() == Some(sig_kind.as_str())
            {
                let seq = state.next_seq;
                state.next_seq += 1;
                let idem_key = format!("inbox_signal:{}:{}", event.id, sig_kind);
                let ev = SessionEvent {
                    seq,
                    session: sess_id.clone(),
                    kind: EventKind::SignalRecv,
                    idempotency_key: idem_key.clone(),
                    step_name: format!("signal:{sig_kind}"),
                    outcome: "woken_by_inbox".to_owned(),
                    payload_digest: payload_digest(&event.payload),
                    payload: event.payload.clone(),
                    at: ts.clone(),
                };
                // L3 invariant: runtime, model, effort, account are NEVER touched here.
                sess.state = SessionState::Queued;
                sess.signal_kind = None;
                sess.ledger_seq = seq;
                sess.updated_at = ts.clone();
                state
                    .idempotency_index
                    .insert(idempotency_slot(sess_id, &idem_key), seq);
                counters.new_ledger_events.push(ev);
                counters.signals_delivered += 1;
            }

            let outcome = evaluate_rules_for_event(
                &mut state,
                &event,
                None,
                &ts,
                epoch,
                file_max_outbox_seq,
                &mut counters,
            );
            if outcome.all_resolved {
                state.inbox[idx].processed = true;
                state.effect_retries.remove(&event.id);
                state.effect_attempts.remove(&event.id);
                state.event_rule_done.remove(&event.id);
                state.cooldown_skipped_events.remove(&event.id);
                state.not_executed_events.remove(&event.id);
            }
            state_dirty = true;
        }

        // 4. Decide in memory: evaluate synthetic events (never persisted in `state.inbox`).
        for (event, syn_kind) in synthetic_events {
            let needed = pending_notify_slots_needed(&state, &event, epoch, Some(&syn_kind));
            if needed > 0
                && state.outbox_pending.len().saturating_add(needed) > OUTBOX_PENDING_LIMIT
            {
                continue;
            }
            let outcome = evaluate_rules_for_event(
                &mut state,
                &event,
                Some(&syn_kind),
                &ts,
                epoch,
                file_max_outbox_seq,
                &mut counters,
            );
            if outcome.any_recorded || outcome.state_mutated {
                counters.events_processed += 1;
                state_dirty = true;
            }
        }
        // 4b. The level rules (R21, R22, R23): read the store, decide what the read owes, consume
        // no inbox event.
        let mut skip_ci_wait_poll = false;
        if has_level_work {
            let store_dir = self.store_dir.clone();
            let (cases, dirty) = read_level_cases(sys, &store_dir, &mut state, &ts, &mut counters);
            state_dirty |= dirty;
            let mut due: Vec<(InboxEvent, String)> = cases
                .into_iter()
                .filter(|(event, rule_name)| level_case_due(&state, event, rule_name, epoch))
                .collect();
            let overflow = if due.len() > LEVEL_DECISIONS_MAX {
                due.split_off(LEVEL_DECISIONS_MAX)
            } else {
                Vec::new()
            };
            let (muted_started, started): (Vec<_>, Vec<_>) =
                due.into_iter().partition(|(_, rule_name)| {
                    state
                        .rules
                        .get(rule_name)
                        .is_some_and(|r| effective_rule_mode(&state, r).0 == RuleMode::Muted)
                });
            for (event, rule_name) in &muted_started {
                let Some(rule) = state.rules.get(rule_name).cloned() else {
                    continue;
                };
                let already_recorded = state
                    .cooldown_skipped_events
                    .get(&event.id)
                    .is_some_and(|rules| rules.contains(&rule.name));
                if !already_recorded {
                    state
                        .cooldown_skipped_events
                        .entry(event.id.clone())
                        .or_default()
                        .insert(rule.name.clone());
                    let exec = RuleExecution {
                        event_id: event.id.clone(),
                        rule: rule.name.clone(),
                        status: "muted".to_owned(),
                        action: rule.effect_action.clone(),
                        at: ts.to_owned(),
                        reason: Some("rule_muted".to_owned()),
                    };
                    push_rule_run(&mut state, exec.clone());
                    counters.executions.push(exec);
                    counters.events_processed += 1;
                    state_dirty = true;
                }
            }
            // Count each attempt before it runs and save it, so a tick cut during an effect still
            // spends one attempt of the rule's budget (`R21`).
            if !started.is_empty() {
                let pairs: Vec<(String, String)> = started
                    .iter()
                    .map(|(e, r)| (e.id.clone(), r.clone()))
                    .collect();
                start_action_attempts(&mut state, &pairs);
                self.save_state_atomic(&state)?;
                state_dirty = true;
            }
            for (event, rule_name) in &started {
                let Some(rule) = state.rules.get(rule_name).cloned() else {
                    continue;
                };
                let mut act = |state: &mut DurableState,
                               rule: &AutomationRule,
                               event: &InboxEvent,
                               request_id: &str| {
                    if rule.effect_action == DELIVER_RUN {
                        deliver_run_effect(sys, state, rule, event, epoch)
                    } else {
                        unit_used_effect(sys, &store_dir, rule, event, request_id)
                    }
                };
                let before_first_merge = state.first_uninstalled_merge_at;
                let before_ci_wait = state.deliver_ci_wait.clone();
                if decide_action_effect(
                    &mut state,
                    event,
                    &rule,
                    &ts,
                    epoch,
                    file_max_outbox_seq,
                    &mut counters,
                    &mut act,
                ) {
                    counters.events_processed += 1;
                    state_dirty = true;
                } else if state.first_uninstalled_merge_at != before_first_merge
                    || state.deliver_ci_wait != before_ci_wait
                {
                    // Persist newly anchored coalesce timestamp or `deliver_ci_wait` even when
                    // `EffectOutcome::Pending` (`SF-05`, `MF-04`).
                    state_dirty = true;
                }
                if state.deliver_ci_wait != before_ci_wait {
                    // Freshly created in `deliver_run_effect` after evaluating CI: skip a redundant
                    // `poll_deliver_ci_wait` in Step 4c unless a later merge coalesces into it.
                    skip_ci_wait_poll = before_ci_wait.is_none() && state.deliver_ci_wait.is_some();
                }
            }
            // If `deliver_ci_wait` is active and more due active `deliver:run` merges arrived on
            // this tick beyond `LEVEL_DECISIONS_MAX`, coalesce them in memory before Step 4c
            // (`poll_deliver_ci_wait`) evaluates CI so a merge burst never promotes a stale commit
            // while a newer merge's CI is still pending (`MF-04`, R22).
            if state.deliver_ci_wait.is_some() {
                for (event, rule_name) in &overflow {
                    let Some(rule) = state.rules.get(rule_name) else {
                        continue;
                    };
                    if rule.effect_action != DELIVER_RUN
                        || !is_rule_active(&state, rule)
                        || !level_case_due(&state, event, rule_name, epoch)
                    {
                        continue;
                    }
                    if let Some(w) = state.deliver_ci_wait.as_mut()
                        && w.rule == rule.name
                        && coalesce_into_deliver_ci_wait(w, event, epoch)
                    {
                        state_dirty = true;
                        skip_ci_wait_poll = false;
                    }
                }
            }
            // An attempt counted above that did not run to an end this tick (a full outbox, a
            // command check still under way) gives its count back.
            for (event, rule_name) in &started {
                if !counters
                    .effects_ran
                    .contains(&(event.id.clone(), rule_name.clone()))
                {
                    return_action_attempt(&mut state, &event.id, rule_name);
                }
            }
            if lead_step(
                sys,
                &store_dir,
                &self.state_dir,
                &mut state,
                now,
                &ts,
                epoch,
                file_max_outbox_seq,
                &mut counters,
            ) {
                state_dirty = true;
            }
        }

        // 4c. Independent `poll_deliver_ci_wait` on EVERY tick when `deliver_run.is_none()` and
        // `deliver_ci_wait.is_some()` (`MF-04`, `MF-04a`), running AFTER Step 4b so any newly
        // merged commits coalesce into `deliver_ci_wait` before promotion evaluates CI.
        if !skip_ci_wait_poll
            && state.deliver_run.is_none()
            && state.deliver_ci_wait.is_some()
            && poll_deliver_ci_wait(
                sys,
                &self.store_dir,
                &mut state,
                &ts,
                epoch,
                file_max_outbox_seq,
                &mut counters,
            )
        {
            state_dirty = true;
        }

        // 5. Commit once: append ledger events and atomically save state.json with `outbox_pending`.
        for ev in counters.new_ledger_events.drain(..) {
            self.append_ledger(&ev)?;
        }
        if state_dirty {
            self.save_state_atomic(&state)?;
        }

        // 6. Deliver committed `outbox_pending` lines to `outbox.jsonl`, then clear `outbox_pending`.
        let mut delivered_or_attempted = false;
        if !state.outbox_pending.is_empty() {
            delivered_or_attempted = true;
            match self.deliver_pending_outbox(&state.outbox_pending) {
                Ok(()) => {
                    state.outbox_pending.clear();
                    state.outbox_delivery_failed = false;
                    self.save_state_atomic(&state)?;
                }
                Err(_) => {
                    // Record outbox delivery failure on transition only so persistent corruption
                    // does not grow `rule_runs` or rewrite `state.json` every tick
                    // (`/root/workspace/external/reference-docs/palantir/docs/foundry/automate/history.md:54-56`).
                    if !state.outbox_delivery_failed {
                        state.outbox_delivery_failed = true;
                        let first = &state.outbox_pending[0];
                        let exec = RuleExecution {
                            event_id: first.event.clone(),
                            rule: first.rule.clone(),
                            status: "effect_failed".to_owned(),
                            action: "notify:local".to_owned(),
                            at: ts.clone(),
                            reason: None,
                        };
                        push_rule_run(&mut state, exec.clone());
                        counters.executions.push(exec);
                        self.save_state_atomic(&state)?;
                    }
                }
            }
        }

        let idle = counters.events_processed == 0
            && counters.executions.is_empty()
            && !delivered_or_attempted;
        let (ready, running, waiting) = classify_sessions(&state.sessions);
        Ok(TickReport {
            status: "ok".to_owned(),
            idle,
            events_processed: counters.events_processed,
            rules_fired: counters.rules_fired,
            fallback_fired: counters.fallback_fired,
            cooldown_skipped: counters.cooldown_skipped,
            signals_delivered: counters.signals_delivered,
            ready_sessions: ready,
            running_sessions: running,
            waiting_sessions: waiting,
            executions: counters.executions,
        })
    }

    /// Read-only status summary (`specs/ap/orchestrate.md` R8).
    pub fn status(&self) -> Result<StatusReport, OrchestrateError> {
        self.status_at(SystemTime::now())
    }

    /// Read-only status summary evaluated at `now` (used by tests for deterministic 24 h outbox window).
    pub fn status_at(&self, now: SystemTime) -> Result<StatusReport, OrchestrateError> {
        let state = self.load_state()?;
        let ledger = self.load_ledger()?;
        let outbox = self.read_outbox_entries()?;
        let mut by_state: BTreeMap<String, usize> = BTreeMap::new();
        let mut waiting_signals = Vec::new();
        for s in state.sessions.values() {
            let key = serde_json::to_value(s.state)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "unknown".to_owned());
            *by_state.entry(key).or_insert(0) += 1;
            if s.state == SessionState::WaitingSignal {
                waiting_signals.push(json!({
                    "session": s.id,
                    "signal_kind": s.signal_kind,
                    "updated_at": s.updated_at,
                }));
            }
        }
        let inbox_depth = state.inbox.iter().filter(|e| !e.processed).count();

        let mut rule_runs: BTreeMap<String, RuleRunSummary> = state
            .rules
            .iter()
            .map(|(name, rule)| {
                let stats = state.rule_stats.get(name);
                let fired = stats.map_or(0, |s| s.fired);
                let last_fired_at = stats.and_then(|s| s.last_fired_at.clone()).or_else(|| {
                    rule.last_fired_at
                        .map(|ep| stamp(UNIX_EPOCH + Duration::from_secs(ep)))
                });
                (
                    name.clone(),
                    RuleRunSummary {
                        fired,
                        last_fired_at,
                    },
                )
            })
            .collect();
        for (name, stats) in &state.rule_stats {
            rule_runs
                .entry(name.clone())
                .or_insert_with(|| stats.clone());
        }

        let cutoff = now_epoch(now).saturating_sub(86_400);
        let outbox_recent: Vec<OutboxEntry> = outbox
            .into_iter()
            .rev()
            .filter(|e| parse_utc_stamp(&e.at).is_some_and(|ep| ep >= cutoff))
            .take(OUTBOX_RECENT_LIMIT)
            .map(|e| {
                let mut sanitized = sanitize_outbox_entry(&e);
                sanitized.text = truncate_utf8(&sanitized.text, OUTBOX_RECENT_TEXT_MAX_BYTES);
                sanitized
            })
            .collect();

        let rule_health = compute_rule_health(&state, &rule_runs);
        let mut effective_modes = BTreeMap::new();
        let mut mode_conflicts = BTreeMap::new();
        for rule in state.rules.values() {
            let (eff, conflict) = effective_rule_mode(&state, rule);
            effective_modes.insert(rule.name.clone(), eff);
            if let Some(c) = conflict {
                mode_conflicts.insert(rule.name.clone(), c);
            }
        }

        Ok(StatusReport {
            status: "ok".to_owned(),
            state_dir: self.state_dir.display().to_string(),
            sessions_count: state.sessions.len(),
            by_state,
            ledger_count: ledger.len(),
            waiting_signals,
            rules_count: state.rules.len(),
            inbox_depth,
            sessions: state.sessions.values().cloned().collect(),
            rules: state.rules.values().cloned().collect(),
            rule_runs,
            outbox_recent,
            deliver_run: state.deliver_run.clone(),
            deliver_ci_wait: state.deliver_ci_wait.clone(),
            rule_health: Some(rule_health),
            owing_use: None,
            owing_use_error: None,
            effective_modes,
            mode_conflicts,
            rule_modes: state.rule_modes.clone(),
            paused_rules: state.paused_rules.clone(),
        })
    }

    /// Read-only status enriched with live `owing_use` breakdown from the Ontology store.
    pub fn status_with_store(
        &self,
        sys: &mut impl System,
    ) -> Result<StatusReport, OrchestrateError> {
        let mut report = self.status()?;
        match read_owing_use_summary(sys, &self.store_dir) {
            Ok(summary) => report.owing_use = Some(summary),
            Err(err) => report.owing_use_error = Some(err),
        }
        Ok(report)
    }

    /// Return all ledger events currently persisted in `ledger.jsonl`.
    pub fn ledger(&self) -> Result<Vec<SessionEvent>, OrchestrateError> {
        self.load_ledger()
    }

    /// Best-effort, idempotent projection of live Automate rules (`object_automation_rule`) and
    /// active/tracked sessions (`object_agent_session`) into the Ontology store.
    /// Never fails `tick` when the store is read-only, unavailable, or lacks grants.
    pub fn sync_to_store(&self, sys: &mut impl System) -> StoreSyncReport {
        self.sync_to_store_for_euid(sys, rustix::process::geteuid().as_raw())
    }

    /// Like [`Self::sync_to_store`], evaluated for the caller `euid` (`uid:0` claims least-privilege
    /// `dispatch`; non-root `ap-rule` currently lacks the 3 grants on `work@54` and skips cleanly).
    pub fn sync_to_store_for_euid(&self, sys: &mut impl System, euid: u32) -> StoreSyncReport {
        let mut report = StoreSyncReport::default();
        if euid != 0 {
            report.skipped = Some("role_lacks_grants".to_owned());
            return report;
        }
        let Ok(state) = self.load_state() else {
            report.skipped = Some("state_unreadable".to_owned());
            return report;
        };
        if !self.store_dir.exists() {
            report.skipped = Some("store_unavailable".to_owned());
            return report;
        }
        let actor = crate::store::Actor {
            agent: "ap-orchestrate",
            session: "sync-store",
            role: "dispatch",
        };
        fn norm_opt(v: Option<&str>) -> Option<&str> {
            v.filter(|s| !s.is_empty())
        }
        for rule in state.rules.values() {
            let cond = serde_json::to_string(&rule.condition)
                .unwrap_or_else(|_| "{\"always\":true}".to_owned());
            let cond = truncate_utf8(&cond, 1000);
            let last_fired_at = rule.last_fired_at.map(crate::watch::utc);
            let cooldown = i64::try_from(rule.cooldown_seconds).unwrap_or(i64::MAX);
            let (existing_head, existing) = match store_get_head_and_fields(
                sys,
                &self.store_dir,
                "automation_rule",
                &rule.name,
            ) {
                Ok(Some((h, f))) => (Some(h), Some(f)),
                Ok(None) => (None, None),
                Err(EffectOutcome::Failed(code, _)) | Err(EffectOutcome::Skipped(code)) => {
                    report.rules_failed += 1;
                    report.last_error = Some(code);
                    continue;
                }
                Err(EffectOutcome::Applied(_)) | Err(EffectOutcome::Pending) => {
                    report.rules_failed += 1;
                    report.last_error = Some("unexpected_outcome".to_owned());
                    continue;
                }
            };
            let (eff_mode, _conflict) = effective_rule_mode(&state, rule);
            let eff_mode_str = rule_mode_str(eff_mode);
            let eff_enabled = eff_mode == RuleMode::Active;
            let matches = existing.as_ref().is_some_and(|f| {
                f["event_kind"].as_str() == Some(rule.event_kind.as_str())
                    && f["condition"].as_str() == Some(cond.as_str())
                    && f["effect_action"].as_str() == Some(rule.effect_action.as_str())
                    && norm_opt(f["fallback_action"].as_str())
                        == norm_opt(rule.fallback_action.as_deref())
                    && f["enabled"].as_bool() == Some(eff_enabled)
                    && f["mode"].as_str() == Some(eff_mode_str)
                    && f["cooldown_seconds"].as_i64() == Some(cooldown)
                    && f["last_fired_at"].as_str() == last_fired_at.as_deref()
            });
            if matches {
                report.rules_unchanged += 1;
                continue;
            }
            let mut params = json!({
                "automation_rule": crate::host::id("automation_rule", &rule.name),
                "event_kind": rule.event_kind,
                "condition": cond,
                "effect_action": rule.effect_action,
                "enabled": eff_enabled,
                "mode": eff_mode_str,
                "cooldown_seconds": cooldown,
            });
            if let Some(fb) = norm_opt(rule.fallback_action.as_deref()) {
                params["fallback_action"] = json!(fb);
            } else if existing
                .as_ref()
                .and_then(|f| norm_opt(f["fallback_action"].as_str()))
                .is_some()
            {
                params["fallback_action"] = json!("");
            }
            if let Some(lf) = &last_fired_at {
                params["last_fired_at"] = json!(lf);
            }
            let head_key = existing_head.as_deref().unwrap_or("initial");
            let digest_in = format!("{}:{head_key}:{params}", rule.name);
            let rid = format!("orch-rule-{}", &sha256_hex(digest_in.as_bytes())[..32]);
            let body = crate::store::body(&actor, "upsert_automation_rule", rid, params);
            match store_effect_call(
                sys,
                &self.store_dir,
                &["action", "apply", "--client", "ap"],
                &body,
            ) {
                Ok(v) => {
                    if v["result"]["outcome"] == "applied" {
                        report.rules_synced += 1;
                    } else {
                        report.rules_unchanged += 1;
                    }
                }
                Err(EffectOutcome::Failed(code, _)) | Err(EffectOutcome::Skipped(code)) => {
                    report.rules_failed += 1;
                    report.last_error = Some(code);
                }
                Err(EffectOutcome::Applied(_)) | Err(EffectOutcome::Pending) => {
                    report.rules_failed += 1
                }
            }
        }
        for sess in state.sessions.values() {
            let state_str = session_state_word(sess.state);
            let risk_str = match sess.risk_tier {
                RiskTier::Low => "low",
                RiskTier::Medium => "medium",
                RiskTier::High => "high",
            };
            let ledger_seq = i64::try_from(sess.ledger_seq).unwrap_or(i64::MAX);
            let (mut existing_head, existing) =
                match store_get_head_and_fields(sys, &self.store_dir, "agent_session", &sess.id) {
                    Ok(Some((h, f))) => (Some(h), Some(f)),
                    Ok(None) => (None, None),
                    Err(EffectOutcome::Failed(code, _)) | Err(EffectOutcome::Skipped(code)) => {
                        report.sessions_failed += 1;
                        report.last_error = Some(code);
                        continue;
                    }
                    Err(EffectOutcome::Applied(_)) | Err(EffectOutcome::Pending) => {
                        report.sessions_failed += 1;
                        report.last_error = Some("unexpected_outcome".to_owned());
                        continue;
                    }
                };
            let mut need_transition = false;
            if let Some(f) = &existing {
                if f["state"].as_str() == Some(state_str)
                    && f["ledger_seq"].as_i64() == Some(ledger_seq)
                    && norm_opt(f["signal_kind"].as_str()) == norm_opt(sess.signal_kind.as_deref())
                {
                    report.sessions_unchanged += 1;
                    continue;
                }
                need_transition = true;
            } else {
                let mut params = json!({
                    "agent_session": crate::host::id("agent_session", &sess.id),
                    "risk_tier": risk_str,
                    "runtime": truncate_utf8(&sess.runtime, 40),
                    "model": truncate_utf8(&sess.model, 80),
                    "effort": truncate_utf8(&sess.effort, 20),
                    "account": truncate_utf8(&sess.account, 200),
                });
                if let Some(u) = &sess.unit {
                    params["unit"] = crate::host::id("unit", u);
                }
                if let Some(i) = &sess.intent {
                    params["intent"] = crate::host::id("intent", i);
                }
                let rid = format!("orch-sess-start-{}", &sha256_hex(sess.id.as_bytes())[..32]);
                let body = crate::store::body(&actor, "start_agent_session", rid, params);
                match store_effect_call(
                    sys,
                    &self.store_dir,
                    &["action", "apply", "--client", "ap"],
                    &body,
                ) {
                    Ok(v) => {
                        if v["result"]["outcome"] == "applied" {
                            report.sessions_synced += 1;
                        } else {
                            report.sessions_unchanged += 1;
                        }
                        if let Some(rev) = v["result"]["edits"]
                            .as_array()
                            .and_then(|a| a.first())
                            .and_then(|e| e["revision"].as_str())
                        {
                            existing_head = Some(rev.to_owned());
                        }
                        if sess.state != SessionState::Queued
                            || ledger_seq != 1
                            || sess.signal_kind.is_some()
                        {
                            need_transition = true;
                        }
                    }
                    Err(EffectOutcome::Failed(code, _)) | Err(EffectOutcome::Skipped(code)) => {
                        report.sessions_failed += 1;
                        report.last_error = Some(code);
                        continue;
                    }
                    Err(EffectOutcome::Applied(_)) | Err(EffectOutcome::Pending) => {
                        report.sessions_failed += 1;
                        continue;
                    }
                }
            }
            if need_transition {
                let mut params = json!({
                    "agent_session": crate::host::id("agent_session", &sess.id),
                    "state": state_str,
                    "ledger_seq": ledger_seq,
                });
                if let Some(sk) = norm_opt(sess.signal_kind.as_deref()) {
                    params["signal_kind"] = json!(truncate_utf8(sk, 128));
                } else if existing
                    .as_ref()
                    .and_then(|f| norm_opt(f["signal_kind"].as_str()))
                    .is_some()
                {
                    params["signal_kind"] = json!("");
                }
                let sig = norm_opt(sess.signal_kind.as_deref()).unwrap_or("");
                let head_key = existing_head.as_deref().unwrap_or("initial");
                let rid = format!(
                    "orch-sess-tx-{}",
                    &sha256_hex(
                        format!("{}:{head_key}:{state_str}:{ledger_seq}:{sig}", sess.id).as_bytes()
                    )[..32]
                );
                let body = crate::store::body(&actor, "transition_agent_session", rid, params);
                match store_effect_call(
                    sys,
                    &self.store_dir,
                    &["action", "apply", "--client", "ap"],
                    &body,
                ) {
                    Ok(v) if existing.is_some() => {
                        if v["result"]["outcome"] == "applied" {
                            report.sessions_synced += 1;
                        } else {
                            report.sessions_unchanged += 1;
                        }
                    }
                    Ok(_) => {}
                    Err(EffectOutcome::Failed(code, _)) | Err(EffectOutcome::Skipped(code)) => {
                        report.sessions_failed += 1;
                        report.last_error = Some(code);
                    }
                    Err(EffectOutcome::Applied(_)) | Err(EffectOutcome::Pending) => {
                        report.sessions_failed += 1
                    }
                }
            }
        }
        report
    }
}

/// Summary returned by [`Orchestrator::sync_to_store`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreSyncReport {
    pub rules_synced: usize,
    pub rules_unchanged: usize,
    pub rules_failed: usize,
    pub sessions_synced: usize,
    pub sessions_unchanged: usize,
    pub sessions_failed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

fn session_state_word(state: SessionState) -> &'static str {
    match state {
        SessionState::Queued => "queued",
        SessionState::Running => "running",
        SessionState::WaitingSignal => "waiting_signal",
        SessionState::Completed => "completed",
        SessionState::Failed => "failed",
        SessionState::Paused => "paused",
    }
}

#[derive(Default)]
struct TickCounters {
    events_processed: usize,
    rules_fired: usize,
    fallback_fired: usize,
    cooldown_skipped: usize,
    signals_delivered: usize,
    executions: Vec<RuleExecution>,
    new_ledger_events: Vec<SessionEvent>,
    /// `(event_id, rule)` pairs whose action effect was decided this tick (`R21`).
    effects_ran: BTreeSet<(String, String)>,
}

/// What one attempt of an action effect gave (`specs/ap/orchestrate.md` R21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectOutcome {
    /// The store applied the action: its outcome, `applied` or `already_applied`.
    Applied(String),
    /// Nothing was applied, for this reason; the rule is done with the event.
    Skipped(String),
    /// The effect failed for this reason; `true` when a later tick may try it again.
    Failed(String, bool),
    /// The effect is under way (a `command` use check started on an earlier tick still runs): the
    /// attempt is given back and a later tick reads its end.
    Pending,
}

/// The action effect of one rule on one event, given the rule, the event and the request id
/// `<rule>-<event_id>` (`specs/ap/orchestrate.md` R21).
type ActionEffect<'a> =
    dyn FnMut(&mut DurableState, &AutomationRule, &InboxEvent, &str) -> EffectOutcome + 'a;

/// Whether `action` is a level effect (R21, R22, R23): read from the store on each tick, never
/// run on an inbox event, so an inbox event never waits on it and holding one back loses nothing.
fn is_level_effect(action: &str) -> bool {
    action == UNIT_USED || action == DELIVER_RUN || action == LEAD_START
}

/// Whether `key` can name a request (`take_wave`'s `by`): 1 to 128 ASCII letters, digits, `-`, `_`
/// and `.`.
fn valid_request_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn parse_outbox_seq_id(id: &str) -> Option<u64> {
    id.strip_prefix('n')?.parse::<u64>().ok()
}

fn push_rule_run(state: &mut DurableState, exec: RuleExecution) {
    state.rule_runs.push(exec);
    if state.rule_runs.len() > RULE_RUNS_LIMIT {
        let excess = state.rule_runs.len() - RULE_RUNS_LIMIT;
        state.rule_runs.drain(..excess);
    }
}

pub(crate) fn finding_sha12(key: &str) -> String {
    let hex = sha256_hex(key.as_bytes());
    format!("finding_sha12:{}", &hex[..12])
}

fn is_hex12(s: &str) -> bool {
    s.len() == 12
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_finding_sha12(s: &str) -> bool {
    s.strip_prefix("finding_sha12:").is_some_and(is_hex12)
}

fn ensure_finding_sha12(raw: &str) -> String {
    if is_finding_sha12(raw) {
        raw.to_owned()
    } else {
        finding_sha12(raw)
    }
}

fn sanitize_finding_severity(raw: &str) -> &'static str {
    match raw {
        "urgent" => "urgent",
        "act" => "act",
        "info" => "info",
        _ => "invalid",
    }
}

fn sanitize_finding_kind(raw: &str) -> &'static str {
    match raw {
        "incident" => "incident",
        "security" => "security",
        "drift" => "drift",
        "bottleneck" => "bottleneck",
        "lesson" => "lesson",
        "note" => "note",
        _ => "invalid",
    }
}

fn sanitize_detector(raw: &str) -> &'static str {
    KNOWN_DETECTORS
        .iter()
        .copied()
        .find(|d| *d == raw)
        .unwrap_or("unknown_detector")
}

fn is_safe_ident(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn is_safe_reason_code(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.' | b':')
        })
}

fn is_safe_token(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'#' | b'/')
        })
}

fn is_iso_week(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 8
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5] == b'W'
        && b[6..8].iter().all(u8::is_ascii_digit)
        && s[6..8].parse::<u32>().is_ok_and(|w| (1..=53).contains(&w))
}

fn is_u64_digits(s: &str) -> bool {
    !s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_valid_finding_urgent_text(text: &str) -> bool {
    let body = text.strip_prefix("[fallback] ").unwrap_or(text);
    let Some(rest) = body.strip_prefix('[') else {
        return false;
    };
    let Some((sev, rest)) = rest.split_once("] ") else {
        return false;
    };
    if !matches!(sev, "urgent" | "act" | "info" | "invalid") {
        return false;
    }
    let Some((key, rest)) = rest.split_once(" (") else {
        return false;
    };
    if !is_finding_sha12(key) {
        return false;
    }
    let Some(inner) = rest.strip_suffix(')') else {
        return false;
    };
    let Some((kind, detector)) = inner.split_once('/') else {
        return false;
    };
    matches!(
        kind,
        "incident" | "security" | "drift" | "bottleneck" | "lesson" | "note" | "invalid"
    ) && (detector == "unknown_detector" || KNOWN_DETECTORS.contains(&detector))
}

fn is_valid_weekly_digest_text(text: &str) -> bool {
    let body = text.strip_prefix("[fallback] ").unwrap_or(text);
    let Some(rest) = body.strip_prefix("weekly digest ") else {
        return false;
    };
    let Some((week, rest)) = rest.split_once(": urgent=") else {
        return false;
    };
    if !is_iso_week(week) {
        return false;
    }
    let Some((urgent, rest)) = rest.split_once(" act=") else {
        return false;
    };
    let Some((act, rest)) = rest.split_once(" info=") else {
        return false;
    };
    let Some((info, rest)) = rest.split_once("; oldest_act=[") else {
        return false;
    };
    let Some(items_raw) = rest.strip_suffix(']') else {
        return false;
    };
    if !is_u64_digits(urgent) || !is_u64_digits(act) || !is_u64_digits(info) {
        return false;
    }
    if items_raw.is_empty() {
        return true;
    }
    let items: Vec<&str> = items_raw.split(", ").collect();
    items.len() <= 10 && items.iter().all(|it| is_finding_sha12(it))
}

const ALLOWED_QUOTA_ACCOUNT_LABELS: &[&str] = &["a", "b", "default", "agy", "codex", "claude"];

fn acct_sha12(raw: &str) -> String {
    let hex = sha256_hex(raw.as_bytes());
    format!("acct_sha12:{}", &hex[..12])
}

fn is_acct_sha12(s: &str) -> bool {
    s.strip_prefix("acct_sha12:").is_some_and(is_hex12)
}

fn normalize_quota_account_ingress(raw: &str) -> String {
    if ALLOWED_QUOTA_ACCOUNT_LABELS.contains(&raw) {
        raw.to_owned()
    } else {
        acct_sha12(raw)
    }
}

fn is_safe_pool_account(s: &str) -> bool {
    ALLOWED_QUOTA_ACCOUNT_LABELS.contains(&s) || is_acct_sha12(s)
}

const KNOWN_CHECK_HOST_SWITCH_REASONS: &[&str] = &[
    "pc_unreachable",
    "pc_held",
    "pc_busy",
    "pc_memory_low",
    "pc_engine_differs",
    "pc_cmd_timeout",
    "cloud_unreachable",
    "cloud_budget",
    "cloud_start_failed",
    "cloud_engine_differs",
    "cloud_busy",
    "cloud_memory_low",
    "unknown",
];

fn is_valid_check_host_switch_text(text: &str) -> bool {
    let body = text.strip_prefix("[fallback] ").unwrap_or(text);
    let Some(rest) = body.strip_prefix("check_host_switch: host=") else {
        return false;
    };
    let Some((host, reason)) = rest.split_once(" reason=") else {
        return false;
    };
    matches!(host, "pc" | "cloud" | "local") && KNOWN_CHECK_HOST_SWITCH_REASONS.contains(&reason)
}

fn is_valid_quota_weekly_low_text(text: &str) -> bool {
    let body = text.strip_prefix("[fallback] ").unwrap_or(text);
    let Some(rest) = body.strip_prefix("quota_weekly_low: ") else {
        return false;
    };
    let Some((runtime, rest)) = rest.split_once(' ') else {
        return false;
    };
    let Some((account, rest)) = rest.split_once(' ') else {
        return false;
    };
    let Some((pct, resets_at)) = rest.split_once("% left, resets ") else {
        return false;
    };
    let pct_ok = pct == "unknown" || pct.parse::<i64>().is_ok_and(|p| (0..=100).contains(&p));
    let reset_ok = resets_at == "at an unknown time" || parse_utc_stamp(resets_at).is_some();
    matches!(runtime, "agy" | "codex" | "claude")
        && is_safe_pool_account(account)
        && pct_ok
        && reset_ok
}

fn is_valid_action_fallback_text(text: &str) -> bool {
    let rest = text
        .strip_prefix("[fallback] deliver:run ")
        .or_else(|| text.strip_prefix("[fallback] unit:used "));
    let Some(rest) = rest else {
        return false;
    };
    let Some((subject, reason)) = rest.split_once(": ") else {
        return false;
    };
    is_safe_ident(subject, 128) && is_safe_reason_code(reason, 128)
}

fn is_valid_unit_stalled_text(text: &str) -> bool {
    let body = text.strip_prefix("[fallback] ").unwrap_or(text);
    let Some(rest) = body.strip_prefix("unit_stalled: ") else {
        return false;
    };
    let Some((unit, rest)) = rest.split_once(" state=") else {
        return false;
    };
    let Some((state, rest)) = rest.split_once(" revision=") else {
        return false;
    };
    let Some((revision, cause)) = rest.split_once(" cause=") else {
        return false;
    };
    is_safe_ident(unit, 128)
        && is_safe_ident(state, 64)
        && is_safe_token(revision, 64)
        && is_safe_reason_code(cause, 128)
}

fn is_valid_question_due_text(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("question_due: ") else {
        return false;
    };
    let Some((subject, rest)) = rest.split_once(" wave=") else {
        return false;
    };
    let Some((wave, due_at)) = rest.split_once(" due_at=") else {
        return false;
    };
    is_safe_ident(subject, 128) && is_safe_ident(wave, 128) && parse_utc_stamp(due_at).is_some()
}

fn is_valid_auto_paused_text(text: &str) -> bool {
    let rest = text
        .strip_prefix("[auto-paused] ")
        .or_else(|| text.strip_prefix("[auto-muted] "));
    let Some(rest) = rest else {
        return false;
    };
    let Some((rule, reason)) = rest.split_once(": ") else {
        return false;
    };
    is_safe_ident(rule, 128) && is_safe_reason_code(reason, 128)
}

fn parse_quota_weekly_low_event(event: &str) -> Option<(&str, &str, &str)> {
    let rest = event.strip_prefix("quota-weekly-low-")?;
    let (runtime, after_rt) = if let Some(r) = rest.strip_prefix("agy-") {
        ("agy", r)
    } else if let Some(r) = rest.strip_prefix("codex-") {
        ("codex", r)
    } else {
        ("claude", rest.strip_prefix("claude-")?)
    };
    // Suffix is either `-YYYY-Www` (9 bytes) or `-YYYY-MM-DDTHH:MM:SSZ` (21 bytes).
    if after_rt.len() > 21
        && after_rt.as_bytes()[after_rt.len() - 21] == b'-'
        && parse_utc_stamp(&after_rt[after_rt.len() - 20..]).is_some()
    {
        let account = &after_rt[..after_rt.len() - 21];
        let suffix = &after_rt[after_rt.len() - 20..];
        Some((runtime, account, suffix))
    } else if after_rt.len() > 9
        && after_rt.as_bytes()[after_rt.len() - 9] == b'-'
        && is_iso_week(&after_rt[after_rt.len() - 8..])
    {
        let account = &after_rt[..after_rt.len() - 9];
        let suffix = &after_rt[after_rt.len() - 8..];
        Some((runtime, account, suffix))
    } else {
        None
    }
}

fn is_valid_quota_weekly_low_event(event: &str) -> bool {
    parse_quota_weekly_low_event(event).is_some_and(|(_, account, _)| is_safe_pool_account(account))
}

/// Ingress-time event sanitization: unconditionally SHA-256 hashes raw `finding_key`
/// even when the caller passes a string shaped like `finding_sha12:<hex>`, and normalizes
/// non-allowlisted `quota-weekly-low` account labels to `acct_sha12:<first12_sha256>`.
fn sanitize_outbox_event_ingress(event: &str) -> String {
    if let Some(raw_key) = event
        .strip_prefix("finding-urgent:")
        .or_else(|| event.strip_prefix("finding_urgent:"))
    {
        return format!("finding-urgent:{}", finding_sha12(raw_key));
    }
    if let Some((runtime, account, suffix)) = parse_quota_weekly_low_event(event) {
        let norm_acct = normalize_quota_account_ingress(account);
        return format!("quota-weekly-low-{runtime}-{norm_acct}-{suffix}");
    }
    sanitize_outbox_event(event)
}

/// Serializer/read boundary event sanitization: preserves already-formatted `finding_sha12:<12hex>`
/// and strictly rejects unknown event names or invalid variable slots.
fn sanitize_outbox_event(event: &str) -> String {
    if let Some(raw_key) = event
        .strip_prefix("finding-urgent:")
        .or_else(|| event.strip_prefix("finding_urgent:"))
    {
        return format!("finding-urgent:{}", ensure_finding_sha12(raw_key));
    }
    if let Some(week) = event.strip_prefix("digest:") {
        return if is_iso_week(week) {
            event.to_owned()
        } else {
            REDACTED_LEGACY_ENTRY.to_owned()
        };
    }
    if let Some(rule) = event.strip_prefix("auto_paused:") {
        return if is_safe_ident(rule, 128) {
            event.to_owned()
        } else {
            REDACTED_LEGACY_ENTRY.to_owned()
        };
    }
    if let Some(subj) = event.strip_prefix("question-due:") {
        return if is_safe_ident(subj, 128) {
            event.to_owned()
        } else {
            REDACTED_LEGACY_ENTRY.to_owned()
        };
    }
    if let Some(rest) = event.strip_prefix("unit_stalled:") {
        let valid = rest.len() <= 160
            && rest.split_once(':').is_some_and(|(unit, rev)| {
                is_safe_ident(unit, 128)
                    && (rev.strip_prefix("r#").is_some_and(is_u64_digits)
                        || (!rev.is_empty()
                            && rev.len() <= 64
                            && rev.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')
                            })))
            });
        return if valid {
            event.to_owned()
        } else {
            REDACTED_LEGACY_ENTRY.to_owned()
        };
    }
    if event.starts_with("quota-weekly-low-") {
        return if is_valid_quota_weekly_low_event(event) {
            event.to_owned()
        } else {
            REDACTED_LEGACY_ENTRY.to_owned()
        };
    }
    if event == "quota_weekly_low" || event == "check_host_switch" {
        return event.to_owned();
    }
    if let Some(seq) = event.strip_prefix("evt-") {
        return if is_u64_digits(seq) {
            event.to_owned()
        } else {
            REDACTED_LEGACY_ENTRY.to_owned()
        };
    }
    if let Some(rest) = event
        .strip_prefix("level:merge:")
        .or_else(|| event.strip_prefix("level:use:"))
        .or_else(|| event.strip_prefix("deliver-terminal:"))
    {
        return if is_safe_ident(rest, 128) {
            event.to_owned()
        } else {
            REDACTED_LEGACY_ENTRY.to_owned()
        };
    }
    REDACTED_LEGACY_ENTRY.to_owned()
}

fn sanitize_outbox_text(text: &str) -> String {
    if text == REDACTED_LEGACY_ENTRY
        || is_valid_finding_urgent_text(text)
        || is_valid_weekly_digest_text(text)
        || is_valid_check_host_switch_text(text)
        || is_valid_quota_weekly_low_text(text)
        || is_valid_action_fallback_text(text)
        || is_valid_unit_stalled_text(text)
        || is_valid_question_due_text(text)
        || is_valid_auto_paused_text(text)
    {
        text.to_owned()
    } else {
        REDACTED_LEGACY_ENTRY.to_owned()
    }
}

fn sanitize_outbox_entry(entry: &OutboxEntry) -> OutboxEntry {
    OutboxEntry {
        id: entry.id.clone(),
        at: entry.at.clone(),
        rule: entry.rule.clone(),
        event: sanitize_outbox_event(&entry.event),
        text: sanitize_outbox_text(&entry.text),
    }
}

fn stage_outbox_entry(
    state: &mut DurableState,
    file_max_outbox_seq: u64,
    ts: &str,
    rule_name: &str,
    event_id: &str,
    text: String,
) {
    let pending_max = state
        .outbox_pending
        .iter()
        .filter_map(|e| parse_outbox_seq_id(&e.id))
        .max()
        .unwrap_or(0);
    state.outbox_seq = state.outbox_seq.max(file_max_outbox_seq).max(pending_max) + 1;
    let entry = OutboxEntry {
        id: format!("n{}", state.outbox_seq),
        at: ts.to_owned(),
        rule: rule_name.to_owned(),
        event: sanitize_outbox_event_ingress(event_id),
        text: sanitize_outbox_text(&text),
    };
    state.outbox_pending.push(entry);
}

fn rule_will_stage_outbox_line(
    state: &DurableState,
    rule: &AutomationRule,
    event: &InboxEvent,
    syn_kind: Option<&SyntheticKind>,
    epoch: u64,
) -> bool {
    if !is_rule_active(state, rule)
        || rule.event_kind != event.event_kind
        || is_level_effect(&rule.effect_action)
    {
        return false;
    }
    if let Some(SyntheticKind::FindingUrgent(key)) = syn_kind
        && state
            .notified
            .get(key)
            .and_then(|m| m.get(&rule.name))
            .map(String::as_str)
            == Some("urgent")
    {
        return false;
    }
    if syn_kind.is_none()
        && state
            .event_rule_done
            .get(&event.id)
            .is_some_and(|done| done.contains(&rule.name))
    {
        return false;
    }
    if !rule.condition.matches(&event.payload) {
        return false;
    }
    if let Some(last) = rule.last_fired_at
        && rule.cooldown_seconds > 0
        && epoch < last.saturating_add(rule.cooldown_seconds)
    {
        return false;
    }
    if rule.effect_action != "notify:local" {
        return false;
    }
    let simulated_failure = event
        .payload
        .get("simulate_effect_failure")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if simulated_failure {
        let non_retryable = event
            .payload
            .get("non_retryable")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let retries_done = state
            .effect_retries
            .get(&event.id)
            .and_then(|m| m.get(&rule.name))
            .copied()
            .unwrap_or(0);
        return (non_retryable || retries_done >= rule.effective_max_retries())
            && rule.fallback_action.as_deref() == Some("notify:local");
    }
    true
}

fn pending_notify_slots_needed(
    state: &DurableState,
    event: &InboxEvent,
    epoch: u64,
    syn_kind: Option<&SyntheticKind>,
) -> usize {
    state
        .rules
        .values()
        .filter(|rule| rule_will_stage_outbox_line(state, rule, event, syn_kind, epoch))
        .count()
}

struct EvalOutcome {
    any_recorded: bool,
    all_resolved: bool,
    state_mutated: bool,
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal decide step of one event: the state, the event, the clock, the outbox floor and the counters"
)]
fn evaluate_rules_for_event(
    state: &mut DurableState,
    event: &InboxEvent,
    syn_kind: Option<&SyntheticKind>,
    ts: &str,
    epoch: u64,
    file_max_outbox_seq: u64,
    counters: &mut TickCounters,
) -> EvalOutcome {
    let mut any_recorded = false;
    let mut all_resolved = true;
    let mut state_mutated = false;
    let rule_names: Vec<String> = state.rules.keys().cloned().collect();
    for rule_name in rule_names {
        let Some(rule) = state.rules.get(&rule_name).cloned() else {
            continue;
        };
        // A level effect reads the store on each tick and never runs on an inbox event.
        // Only Paused and Disabled skip evaluation; Muted evaluates conditions and records a muted outcome.
        if rule.event_kind != event.event_kind
            || !rule_evaluates(state, &rule)
            || is_level_effect(&rule.effect_action)
        {
            continue;
        }
        let is_muted = effective_rule_mode(state, &rule).0 == RuleMode::Muted;
        if !is_muted
            && let Some(SyntheticKind::FindingUrgent(key)) = syn_kind
            && state
                .notified
                .get(key)
                .and_then(|m| m.get(&rule.name))
                .map(String::as_str)
                == Some("urgent")
        {
            continue;
        }
        if syn_kind.is_none()
            && state
                .event_rule_done
                .get(&event.id)
                .is_some_and(|done| done.contains(&rule.name))
        {
            continue;
        }
        if !rule.condition.matches(&event.payload) {
            continue;
        }
        if is_muted {
            let already_recorded = syn_kind.is_some()
                && state
                    .cooldown_skipped_events
                    .get(&event.id)
                    .is_some_and(|rules| rules.contains(&rule.name));
            if !already_recorded {
                if syn_kind.is_some() {
                    state
                        .cooldown_skipped_events
                        .entry(event.id.clone())
                        .or_default()
                        .insert(rule.name.clone());
                } else {
                    state
                        .event_rule_done
                        .entry(event.id.clone())
                        .or_default()
                        .insert(rule.name.clone());
                }
                let exec = RuleExecution {
                    event_id: event.id.clone(),
                    rule: rule.name.clone(),
                    status: "muted".to_owned(),
                    action: rule.effect_action.clone(),
                    at: ts.to_owned(),
                    reason: Some("rule_muted".to_owned()),
                };
                push_rule_run(state, exec.clone());
                counters.executions.push(exec);
                any_recorded = true;
                state_mutated = true;
            }
            continue;
        }
        if let Some(last) = rule.last_fired_at
            && rule.cooldown_seconds > 0
            && epoch < last.saturating_add(rule.cooldown_seconds)
        {
            let already_recorded = state
                .cooldown_skipped_events
                .get(&event.id)
                .is_some_and(|rules| rules.contains(&rule.name));
            if !already_recorded {
                state
                    .cooldown_skipped_events
                    .entry(event.id.clone())
                    .or_default()
                    .insert(rule.name.clone());
                let exec = RuleExecution {
                    event_id: event.id.clone(),
                    rule: rule.name.clone(),
                    status: "cooldown_skipped".to_owned(),
                    action: rule.effect_action.clone(),
                    at: ts.to_owned(),
                    reason: None,
                };
                counters.cooldown_skipped += 1;
                push_rule_run(state, exec.clone());
                counters.executions.push(exec);
                any_recorded = true;
                state_mutated = true;
                if syn_kind.is_none() {
                    state
                        .event_rule_done
                        .entry(event.id.clone())
                        .or_default()
                        .insert(rule.name.clone());
                }
            }
            continue;
        }

        // Legacy free-string effects stay readable in `state.json` but never execute;
        // record once per `(rule, event)` independently of the capped `rule_runs` log.
        if rule.effect_action != "notify:local" {
            let already_recorded = state
                .not_executed_events
                .get(&event.id)
                .is_some_and(|rules| rules.contains(&rule.name));
            if !already_recorded {
                state
                    .not_executed_events
                    .entry(event.id.clone())
                    .or_default()
                    .insert(rule.name.clone());
                let exec = RuleExecution {
                    event_id: event.id.clone(),
                    rule: rule.name.clone(),
                    status: "not_executed".to_owned(),
                    action: rule.effect_action.clone(),
                    at: ts.to_owned(),
                    reason: None,
                };
                push_rule_run(state, exec.clone());
                counters.executions.push(exec);
                any_recorded = true;
                state_mutated = true;
                if syn_kind.is_none() {
                    state
                        .event_rule_done
                        .entry(event.id.clone())
                        .or_default()
                        .insert(rule.name.clone());
                }
            }
            continue;
        }

        let simulated_failure = event
            .payload
            .get("simulate_effect_failure")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        if simulated_failure {
            let non_retryable = event
                .payload
                .get("non_retryable")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let retries_done = state
                .effect_retries
                .get(&event.id)
                .and_then(|m| m.get(&rule.name))
                .copied()
                .unwrap_or(0);
            let max_retries = rule.effective_max_retries();

            // Retry primary effect up to `max_retries` (1..=5, `retries.md:79-80`) before
            // invoking `fallback_action` (`effect-fallback.md:13`: only after non-retryable
            // error or max retries, and never retried itself).
            if !non_retryable && retries_done < max_retries {
                if retries_done == 0 {
                    let exec = RuleExecution {
                        event_id: event.id.clone(),
                        rule: rule.name.clone(),
                        status: "effect_failed".to_owned(),
                        action: rule.effect_action.clone(),
                        at: ts.to_owned(),
                        reason: None,
                    };
                    push_rule_run(state, exec.clone());
                    counters.executions.push(exec);
                    any_recorded = true;
                }
                state
                    .effect_retries
                    .entry(event.id.clone())
                    .or_default()
                    .insert(rule.name.clone(), retries_done + 1);
                all_resolved = false;
                state_mutated = true;
                continue;
            }

            // Fallback runs once and stages its outbox line once
            // (`/root/workspace/external/reference-docs/palantir/docs/foundry/automate/effect-fallback.md:13`,
            // `/root/workspace/external/reference-docs/palantir/docs/foundry/automate/effects.md:30`).
            if let Some(fallback) = &rule.fallback_action {
                if fallback == "notify:local" {
                    if state.outbox_pending.len() >= OUTBOX_PENDING_LIMIT {
                        all_resolved = false;
                        continue;
                    }
                    stage_outbox_entry(
                        state,
                        file_max_outbox_seq,
                        ts,
                        &rule.name,
                        &event.id,
                        format!("[fallback] {}", format_outbox_text(event)),
                    );
                }
                let exec = RuleExecution {
                    event_id: event.id.clone(),
                    rule: rule.name.clone(),
                    status: "fallback_fired".to_owned(),
                    action: fallback.clone(),
                    at: ts.to_owned(),
                    reason: None,
                };
                counters.fallback_fired += 1;
                any_recorded = true;
                state_mutated = true;
                record_session_rule_ledger(
                    state,
                    event,
                    &rule,
                    EventKind::Error,
                    "rule_fallback",
                    fallback,
                    "fallback_fired",
                    ts,
                    &mut counters.new_ledger_events,
                );
                push_rule_run(state, exec.clone());
                counters.executions.push(exec);
            } else if retries_done == 0 {
                let exec = RuleExecution {
                    event_id: event.id.clone(),
                    rule: rule.name.clone(),
                    status: "effect_failed".to_owned(),
                    action: rule.effect_action.clone(),
                    at: ts.to_owned(),
                    reason: None,
                };
                push_rule_run(state, exec.clone());
                counters.executions.push(exec);
                any_recorded = true;
                state_mutated = true;
            }
            if syn_kind.is_none() {
                state
                    .event_rule_done
                    .entry(event.id.clone())
                    .or_default()
                    .insert(rule.name.clone());
                state_mutated = true;
            }
            continue;
        }

        if state.outbox_pending.len() >= OUTBOX_PENDING_LIMIT {
            all_resolved = false;
            continue;
        }

        stage_outbox_entry(
            state,
            file_max_outbox_seq,
            ts,
            &rule.name,
            &event.id,
            format_outbox_text(event),
        );

        let exec = RuleExecution {
            event_id: event.id.clone(),
            rule: rule.name.clone(),
            status: "fired".to_owned(),
            action: rule.effect_action.clone(),
            at: ts.to_owned(),
            reason: None,
        };
        counters.rules_fired += 1;
        any_recorded = true;
        state_mutated = true;
        if let Some(r_mut) = state.rules.get_mut(&rule_name) {
            r_mut.last_fired_at = Some(epoch);
        }
        let stats = state
            .rule_stats
            .entry(rule.name.clone())
            .or_insert(RuleRunSummary {
                fired: 0,
                last_fired_at: None,
            });
        stats.fired += 1;
        stats.last_fired_at = Some(ts.to_owned());
        prune_rule_from_event_map(&mut state.cooldown_skipped_events, &rule.name);
        match syn_kind {
            Some(SyntheticKind::FindingUrgent(key)) => {
                state
                    .notified
                    .entry(key.clone())
                    .or_default()
                    .insert(rule.name.clone(), "urgent".to_owned());
            }
            Some(SyntheticKind::WeeklyDigest(week)) => {
                state.last_digest_week = Some(week.clone());
            }
            None => {
                state
                    .event_rule_done
                    .entry(event.id.clone())
                    .or_default()
                    .insert(rule.name.clone());
            }
        }
        record_session_rule_ledger(
            state,
            event,
            &rule,
            EventKind::Checkpoint,
            "rule_effect",
            &rule.effect_action,
            "rule_fired",
            ts,
            &mut counters.new_ledger_events,
        );
        push_rule_run(state, exec.clone());
        counters.executions.push(exec);
    }
    EvalOutcome {
        any_recorded,
        all_resolved,
        state_mutated,
    }
}

/// Decides one level rule (`unit:used`, `deliver:run`) on one case its read gave
/// (`specs/ap/orchestrate.md` R21, R22): runs the effect at most once a tick within
/// `1 + max_retries` attempts, records `fired`, `skipped` or `effect_failed` with its reason, and on
/// a final failure stages the `notify:local` fallback once. True when it recorded something.
#[allow(
    clippy::too_many_arguments,
    reason = "internal decide step of one rule on one event, as evaluate_rules_for_event"
)]
fn decide_action_effect(
    state: &mut DurableState,
    event: &InboxEvent,
    rule: &AutomationRule,
    ts: &str,
    epoch: u64,
    file_max_outbox_seq: u64,
    counters: &mut TickCounters,
    act: &mut ActionEffect<'_>,
) -> bool {
    let wants_fallback = rule.fallback_action.as_deref() == Some("notify:local");
    if wants_fallback && state.outbox_pending.len() >= OUTBOX_PENDING_LIMIT {
        return false;
    }
    counters
        .effects_ran
        .insert((event.id.clone(), rule.name.clone()));
    let budget = rule.effective_max_retries().saturating_add(1);
    let attempt = state
        .effect_attempts
        .get(&event.id)
        .and_then(|m| m.get(&rule.name))
        .copied()
        .unwrap_or(1);
    let outcome = if attempt > budget {
        EffectOutcome::Failed("attempts_exhausted".to_owned(), false)
    } else {
        act(
            state,
            rule,
            event,
            &effect_request_id(&rule.name, &event.id),
        )
    };
    let record =
        |state: &mut DurableState, counters: &mut TickCounters, status: &str, reason: &str| {
            let exec = RuleExecution {
                event_id: event.id.clone(),
                rule: rule.name.clone(),
                status: status.to_owned(),
                // The fallback runs its own action (`notify:local`), not the failed effect.
                action: if status == "fallback_fired" {
                    "notify:local".to_owned()
                } else {
                    rule.effect_action.clone()
                },
                at: ts.to_owned(),
                reason: Some(reason.to_owned()),
            };
            push_rule_run(state, exec.clone());
            counters.executions.push(exec);
        };
    let done = |state: &mut DurableState| {
        state
            .event_rule_done
            .entry(event.id.clone())
            .or_default()
            .insert(rule.name.clone());
    };
    match outcome {
        EffectOutcome::Pending => {
            counters
                .effects_ran
                .remove(&(event.id.clone(), rule.name.clone()));
            return false;
        }
        EffectOutcome::Applied(applied) => {
            record(state, counters, "fired", &applied);
            counters.rules_fired += 1;
            if let Some(r_mut) = state.rules.get_mut(&rule.name) {
                r_mut.last_fired_at = Some(epoch);
            }
            let stats = state
                .rule_stats
                .entry(rule.name.clone())
                .or_insert(RuleRunSummary {
                    fired: 0,
                    last_fired_at: None,
                });
            stats.fired += 1;
            stats.last_fired_at = Some(ts.to_owned());
            prune_rule_from_event_map(&mut state.cooldown_skipped_events, &rule.name);
            done(state);
            record_session_rule_ledger(
                state,
                event,
                rule,
                EventKind::Checkpoint,
                "rule_effect",
                &rule.effect_action,
                "rule_fired",
                ts,
                &mut counters.new_ledger_events,
            );
        }
        EffectOutcome::Skipped(reason) => {
            record(state, counters, "skipped", &reason);
            done(state);
        }
        EffectOutcome::Failed(reason, retryable) => {
            let failures = state
                .effect_retries
                .entry(event.id.clone())
                .or_default()
                .entry(rule.name.clone())
                .or_insert(0);
            let first = *failures == 0;
            *failures = failures.saturating_add(1);
            if first {
                record(state, counters, "effect_failed", &reason);
            }
            if retryable && attempt < budget {
                return true;
            }
            if wants_fallback {
                let unit = event
                    .payload
                    .get("unit")
                    .and_then(Value::as_str)
                    .unwrap_or(&event.id);
                stage_outbox_entry(
                    state,
                    file_max_outbox_seq,
                    ts,
                    &rule.name,
                    &event.id,
                    format!("[fallback] {} {unit}: {reason}", rule.effect_action),
                );
                record(state, counters, "fallback_fired", &reason);
                counters.fallback_fired += 1;
                record_session_rule_ledger(
                    state,
                    event,
                    rule,
                    EventKind::Error,
                    "rule_fallback",
                    "notify:local",
                    "fallback_fired",
                    ts,
                    &mut counters.new_ledger_events,
                );
            }
            done(state);
        }
    }
    true
}

/// Counts one started attempt for each `(event_id, rule)` pair of a level read the rule is not done
/// with (`specs/ap/orchestrate.md` R21).
fn start_action_attempts(state: &mut DurableState, started: &[(String, String)]) {
    for (event_id, rule_name) in started {
        let n = state
            .effect_attempts
            .entry(event_id.clone())
            .or_default()
            .entry(rule_name.clone())
            .or_insert(0);
        *n = n.saturating_add(1);
    }
}

/// Gives back one attempt counted by `start_action_attempts` that did not run.
fn return_action_attempt(state: &mut DurableState, event_id: &str, rule_name: &str) {
    let Some(rules) = state.effect_attempts.get_mut(event_id) else {
        return;
    };
    if let Some(n) = rules.get_mut(rule_name) {
        *n = n.saturating_sub(1);
        if *n == 0 {
            rules.remove(rule_name);
        }
    }
    if rules.is_empty() {
        state.effect_attempts.remove(event_id);
    }
}

/// The request id of an action effect for `(rule, event_id)` (`specs/ap/orchestrate.md` R21):
/// `<rule>-<event_id>` when that is a request id `ont action apply` admits (1 to 64 ASCII bytes of
/// letters, digits, `.`, `_`, `-`); otherwise its first 47 bytes with every other byte made `_`,
/// then `-` and the first 16 hex digits of the SHA-256 of `<len>:<rule><len>:<event_id>`. The
/// same `(rule, event_id)` always gives the same id, so a replay is `already_applied`.
pub fn effect_request_id(rule: &str, event_id: &str) -> String {
    let plain = format!("{rule}-{event_id}");
    let admitted = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    if plain.len() <= 64 && plain.bytes().all(admitted) {
        return plain;
    }
    let prefix: String = plain
        .bytes()
        .take(47)
        .map(|b| if admitted(b) { char::from(b) } else { '_' })
        .collect();
    let mut h = Sha256::new();
    for field in [rule, event_id] {
        h.update(format!("{}:", field.len()).as_bytes());
        h.update(field.as_bytes());
    }
    let hex = format!("{:x}", h.finalize());
    format!("{prefix}-{}", &hex[..16])
}

/// The text of the first line of `text` of the form `use_check: <check>` (a leading `- ` or `* `
/// allowed), trimmed and not empty (`specs/ap/orchestrate.md` R21); `parse_use_check` reads it.
pub fn use_check_command(text: &str) -> Option<&str> {
    text.lines().find_map(|line| {
        let l = line.trim_start();
        let l = l
            .strip_prefix("- ")
            .or_else(|| l.strip_prefix("* "))
            .unwrap_or(l);
        l.strip_prefix("use_check:")
            .map(str::trim)
            .filter(|c| !c.is_empty())
    })
}

/// The evidence of a passed `command` use check: the check and its exit, at most 1,000 bytes
/// (`record_use`'s bound). The check ran detached, so its output is in the journal, not here.
fn use_check_evidence(command: &str) -> String {
    truncate_utf8(
        &format!("use_check: {command}; exit 0"),
        USE_EVIDENCE_MAX_BYTES,
    )
}

/// Where a `store` use check reads its value: an `ont fn` function or an `ont render` view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UseCheckSource {
    Function(String),
    View(String),
}

/// A typed `use_check` of a unit's page (`specs/ap/orchestrate.md` R21, Design 11.7 K6).
#[derive(Debug, Clone, PartialEq)]
pub enum UseCheck {
    /// `{"kind":"store","fn"|"view":<name>,"args":{..},"pointer":"/..","equals":<json>}`: passes
    /// iff the value at the RFC 6901 `pointer` of the answer equals `equals`.
    Store {
        source: UseCheckSource,
        args: Value,
        pointer: String,
        equals: Value,
    },
    /// `{"kind":"command","argv":["/abs/bin", ..]}`: run without a shell in a transient systemd
    /// unit with a read-only file system; passes iff it exits 0.
    Command { argv: Vec<String> },
    /// `{"kind":"owed","event":<text>}`: the use is owed to an event no check can read yet; the
    /// rule applies nothing and records `skipped` with reason `use_owed`.
    Owed { event: String },
}

/// The programs a `command` use check may not name as a word that starts it or that is followed
/// by a `-c` flag: a shell, or a wrapper that hands its words to one.
const USE_CHECK_SHELLS: &[&str] = &[
    "sh", "bash", "dash", "zsh", "ksh", "mksh", "ash", "fish", "csh", "tcsh", "busybox", "env",
];

/// The most words of a `command` use check's `argv`.
const USE_CHECK_ARGV_MAX: usize = 64;

/// Whether `name` can name a function or a view to `ont`: 1 to 128 ASCII letters, digits, `_`,
/// `-`, `.` and `:`, not starting with `-` (never read as a flag).
fn use_check_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

/// Parses the text of a `use_check:` line (`specs/ap/orchestrate.md` R21, Design 11.7 K6): a JSON
/// object of exactly one of the kinds `store`, `command` and `owed`, with no other member. An
/// `owed` check names its `event`, a string not empty after trimming. A `store`
/// check names exactly one of `fn` and `view`, an optional object `args`, a `pointer` that is
/// empty or starts with `/`, and `equals` (any JSON value, null included). A `command` check's
/// `argv` is 1 to 64 strings without a NUL byte whose first is an absolute path, and no word of
/// it is a shell (`sh`, `bash`, ..., `env`, `busybox`) that starts it or is followed by a flag
/// holding `c` (`-c`, `-lc`). Any other text is refused with the reason.
pub fn parse_use_check(text: &str) -> Result<UseCheck, String> {
    let v: Value = serde_json::from_str(text).map_err(|_| "not_json".to_owned())?;
    let o = v.as_object().ok_or_else(|| "not_object".to_owned())?;
    let allowed: &[&str] = match o.get("kind").and_then(Value::as_str) {
        Some("store") => &["kind", "fn", "view", "args", "pointer", "equals"],
        Some("command") => &["kind", "argv"],
        Some("owed") => &["kind", "event"],
        _ => return Err("kind".to_owned()),
    };
    if let Some(k) = o.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(format!("unknown_member_{k}"));
    }
    if o["kind"] == "owed" {
        return match o.get("event").and_then(Value::as_str).map(str::trim) {
            Some(e) if !e.is_empty() => Ok(UseCheck::Owed {
                event: e.to_owned(),
            }),
            _ => Err("event".to_owned()),
        };
    }
    if o["kind"] == "command" {
        let words = o
            .get("argv")
            .and_then(Value::as_array)
            .ok_or_else(|| "argv".to_owned())?;
        if words.is_empty() || words.len() > USE_CHECK_ARGV_MAX {
            return Err("argv".to_owned());
        }
        let argv = words
            .iter()
            .map(|w| {
                w.as_str()
                    .filter(|w| !w.contains('\0'))
                    .map(str::to_owned)
                    .ok_or_else(|| "argv".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        if !argv[0].starts_with('/') || argv[0].ends_with('/') {
            return Err("argv_not_absolute".to_owned());
        }
        let base = |w: &str| w.rsplit('/').next().unwrap_or(w).to_owned();
        for (i, w) in argv.iter().enumerate() {
            if !USE_CHECK_SHELLS.contains(&base(w).as_str()) {
                continue;
            }
            let shell_flag = argv
                .get(i + 1)
                .is_some_and(|n| n.starts_with('-') && !n.starts_with("--") && n.contains('c'));
            if i == 0 || shell_flag {
                return Err("argv_shell".to_owned());
            }
        }
        return Ok(UseCheck::Command { argv });
    }
    let name = |key: &str| -> Result<Option<String>, String> {
        match o.get(key) {
            None => Ok(None),
            Some(Value::String(n)) if use_check_name_ok(n) => Ok(Some(n.clone())),
            Some(_) => Err(key.to_owned()),
        }
    };
    let source = match (name("fn")?, name("view")?) {
        (Some(f), None) => UseCheckSource::Function(f),
        (None, Some(v)) => UseCheckSource::View(v),
        _ => return Err("fn_or_view".to_owned()),
    };
    let args = match o.get("args") {
        None => json!({}),
        Some(a @ Value::Object(_)) => a.clone(),
        Some(_) => return Err("args".to_owned()),
    };
    let pointer = match o.get("pointer").and_then(Value::as_str) {
        Some(p) if p.is_empty() || p.starts_with('/') => p.to_owned(),
        _ => return Err("pointer".to_owned()),
    };
    let equals = o
        .get("equals")
        .cloned()
        .ok_or_else(|| "equals".to_owned())?;
    Ok(UseCheck::Store {
        source,
        args,
        pointer,
        equals,
    })
}

/// The words `systemd-run` is called with to start the `command` use check `argv` as the transient
/// unit `service` (`use_check_service`) outside the stage sandbox (`specs/ap/orchestrate.md` R21):
/// it returns at once (`--no-block`), runs once and stays loaded with its result
/// (`Type=oneshot`, `RemainAfterExit=yes`) until a later tick reads it, is bound to
/// `USE_CHECK_SECONDS` of its own, and keeps the file system read-only (`ProtectSystem=strict`,
/// `ReadOnlyPaths=/`, a private `/tmp`, no new privileges). No shell reads `argv`.
pub fn use_check_unit_args(service: &str, argv: &[String]) -> Vec<String> {
    let timeout = format!("TimeoutStartSec={USE_CHECK_SECONDS}");
    let mut words = args(&[
        "--unit",
        service,
        "--no-block",
        "--quiet",
        "-p",
        "Type=oneshot",
        "-p",
        "RemainAfterExit=yes",
        "-p",
        &timeout,
        "-p",
        "ProtectSystem=strict",
        "-p",
        "ReadOnlyPaths=/",
        "-p",
        "PrivateTmp=yes",
        "-p",
        "NoNewPrivileges=yes",
        "--",
    ]);
    words.extend(argv.iter().cloned());
    words
}

/// The `unit:used` effect of `rule` on `event` (`specs/ap/orchestrate.md` R21): reads the unit of
/// the event's `unit`, skips a unit already used, not merged or done, or whose use names nothing,
/// runs its typed `use_check` (a store read matched at a JSON pointer, or a command in a transient
/// read-only systemd unit started on one tick and read on a later one, `Pending` meanwhile),
/// skips an owed use (`use_owed`) and a free-text use, refuses a malformed `use_check`
/// (`invalid_use_check`) without running it, and applies `record_use` with request id
/// `request_id` as role `lead`.
fn unit_used_effect(
    sys: &mut impl System,
    store_dir: &Path,
    rule: &AutomationRule,
    event: &InboxEvent,
    request_id: &str,
) -> EffectOutcome {
    let skipped = |reason: &str| EffectOutcome::Skipped(reason.to_owned());
    let nonempty = |key: &str| {
        event
            .payload
            .get(key)
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
            .map(str::to_owned)
    };
    let Some(unit) = nonempty("unit") else {
        return skipped("no_unit");
    };
    let fields = match store_get_fields(sys, store_dir, "unit", &unit) {
        Ok(Some(fields)) => fields,
        Ok(None) => return skipped("unknown_unit"),
        Err(failed) => return failed,
    };
    if !fields["used_at"].is_null() {
        return skipped("already_used");
    }
    if !matches!(fields["state"].as_str(), Some("merged" | "done")) {
        return skipped("unit_not_merged");
    }
    let use_text = fields["use"].as_str().unwrap_or_default();
    if use_text.trim().is_empty() || use_text.starts_with("none:") {
        return skipped("use_not_named");
    }
    let notes = fields["notes"].as_str().unwrap_or_default();
    let mut service = None;
    let evidence =
        if let Some(text) = use_check_command(use_text).or_else(|| use_check_command(notes)) {
            let Ok(check) = parse_use_check(text) else {
                return EffectOutcome::Failed("invalid_use_check".to_owned(), false);
            };
            match check {
                UseCheck::Owed { .. } => return skipped("use_owed"),
                UseCheck::Command { argv } => {
                    let name = use_check_service(&unit, text);
                    match command_check_step(sys, &name, &argv) {
                        CommandCheck::Running => return EffectOutcome::Pending,
                        CommandCheck::Failed(reason, again) => {
                            return EffectOutcome::Failed(reason, again);
                        }
                        CommandCheck::Passed => {
                            service = Some(name);
                            use_check_evidence(text)
                        }
                    }
                }
                UseCheck::Store {
                    source,
                    args,
                    pointer,
                    equals,
                } => match run_use_check_store(sys, store_dir, &source, &args, &pointer, &equals) {
                    Ok(()) => truncate_utf8(
                        &format!("use_check: {text}; matched"),
                        USE_EVIDENCE_MAX_BYTES,
                    ),
                    Err(failed) => return failed,
                },
            }
        } else {
            return skipped("free_text_use");
        };
    let actor = crate::store::Actor {
        agent: "ap-orchestrate",
        session: &rule.name,
        role: rule_effect_role(),
    };
    let body = crate::store::body(
        &actor,
        "record_use",
        request_id.to_owned(),
        json!({"unit": crate::host::id("unit", &unit), "evidence": evidence}),
    );
    let outcome = match store_effect_call(
        sys,
        store_dir,
        &["action", "apply", "--client", "ap"],
        &body,
    ) {
        Ok(v) => match v["result"]["outcome"].as_str() {
            Some(o @ ("applied" | "already_applied")) => EffectOutcome::Applied(o.to_owned()),
            _ => EffectOutcome::Failed("store_answer_unreadable".to_owned(), true),
        },
        Err(failed) => failed,
    };
    // A passed check's unit stays loaded until its use is recorded, so a retry reads it again.
    if let Some(name) = service
        && !matches!(outcome, EffectOutcome::Failed(_, true))
    {
        end_check_service(sys, &name);
    }
    outcome
}

/// The class of one ended delivery by the record `ap deliver` printed and kept
/// (`specs/ap/orchestrate.md` R22, `specs/ap/deliver.md` R35, R36, R51, R57, R58, R76) and the
/// service's exit status, when known. Success is `current` or `installed` alone, and only when the
/// unit files have no row `failed` and the code is not `units_failed`, `etc` is null or `same` or
/// `installed`, `merges` is null or has `failed` 0, and the exit, when known, is 0. A `refused` end
/// with the code `attempt_running`, `busy` or `build_busy` is transient. Everything else is
/// terminal: `failed`, `failed_restored`, `not_started`, `unrecorded`, every other refusal, the
/// codes `schema_install_failed`, `migrate_failed` and `roles_install_failed`, and a record that
/// is not JSON or names no known end. A terminal reason is `<end>` or `<end>:<code>`, for a
/// failed check of a success `<end>:units_failed`, `<end>:etc_<result>`, `<end>:merges_failed`
/// or `<end>:exit_<n>`, and `record_unreadable` or `exit_<n>` for a record that cannot be read.
pub fn classify_deliver(exit: Option<i32>, record: &[u8]) -> DeliverClass {
    let unreadable = || {
        DeliverClass::Terminal(match exit {
            Some(n) if n != 0 => format!("exit_{n}"),
            _ => "record_unreadable".to_owned(),
        })
    };
    let Ok(v) = serde_json::from_slice::<Value>(record) else {
        return unreadable();
    };
    let Some(end) = v["end"].as_str() else {
        return unreadable();
    };
    let code = v["code"].as_str();
    let with_code = |e: &str| match code {
        Some(c) => format!("{e}:{c}"),
        None => e.to_owned(),
    };
    if code.is_some_and(|c| DELIVER_FAILED_CODES.contains(&c)) {
        return DeliverClass::Terminal(with_code(end));
    }
    match end {
        "current" | "installed" | "ddl_activated" => {
            let failed_row = v["units"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r["result"] == "failed"));
            if failed_row || code == Some("units_failed") {
                return DeliverClass::Terminal(format!("{end}:units_failed"));
            }
            if !v["etc"].is_null() {
                let result = v["etc"]["result"].as_str();
                if !matches!(result, Some("same" | "installed")) {
                    let result = result.unwrap_or("unreadable");
                    return DeliverClass::Terminal(format!("{end}:etc_{result}"));
                }
            }
            if !v["merges"].is_null() && v["merges"]["failed"].as_u64() != Some(0) {
                return DeliverClass::Terminal(format!("{end}:merges_failed"));
            }
            if let Some(n) = exit
                && n != 0
            {
                return DeliverClass::Terminal(format!("{end}:exit_{n}"));
            }
            DeliverClass::Success {
                end: end.to_owned(),
                engine: end == "installed" && v["target"] == "/usr/local/bin/ont",
            }
        }
        "refused" => match code {
            Some(c) if DELIVER_TRANSIENT_CODES.contains(&c) => {
                DeliverClass::Transient(c.to_owned())
            }
            _ => DeliverClass::Terminal(with_code(end)),
        },
        "failed" | "failed_restored" | "not_started" | "unrecorded" => {
            DeliverClass::Terminal(with_code(end))
        }
        _ => unreadable(),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Pre-start snapshot returned by `deliver_request` (`specs/ap/orchestrate.md` R22).
struct DeliverBefore {
    record: Option<String>,
    invocation_id: Option<String>,
    running: bool,
}

fn service_advanced(st: &crate::door::DeliverState, before_invocation_id: Option<&str>) -> bool {
    match (st.invocation_id.as_deref(), before_invocation_id) {
        (Some(cur), Some(prev)) => cur != prev,
        (Some(_), None) => true,
        (None, None) => true,
        (None, Some(_)) => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordOwner {
    Own,
    Malformed,
    Foreign,
}

fn classify_record_owner(
    st: &crate::door::DeliverState,
    before_invocation_id: Option<&str>,
    record: Option<&[u8]>,
) -> (RecordOwner, Option<String>) {
    let Some(bytes) = record else {
        return (RecordOwner::Malformed, None);
    };
    let Ok(v) = serde_json::from_slice::<Value>(bytes) else {
        return (RecordOwner::Malformed, None);
    };
    let tip = v.get("tip").and_then(Value::as_str).map(str::to_owned);
    let Some(by) = v.get("by").and_then(Value::as_str) else {
        return (RecordOwner::Malformed, tip);
    };
    if by.is_empty() {
        return (RecordOwner::Malformed, tip);
    }
    if let Some(rec_id) = by.strip_prefix("timer:") {
        if rec_id.is_empty() {
            return (RecordOwner::Malformed, tip);
        }
        let owner = match st.invocation_id.as_deref() {
            Some(svc_id) if svc_id == rec_id => RecordOwner::Own,
            Some(_) => RecordOwner::Foreign,
            None => RecordOwner::Malformed,
        };
        return (owner, tip);
    }
    if by == "timer" {
        let owner = match (st.invocation_id.as_deref(), before_invocation_id) {
            (Some(cur), Some(prev)) if cur == prev => RecordOwner::Foreign,
            _ => RecordOwner::Own,
        };
        return (owner, tip);
    }
    (RecordOwner::Foreign, tip)
}

fn is_full_sha40(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn tip_matches(merged_commit: &str, rec_tip: Option<&str>) -> bool {
    is_full_sha40(merged_commit) && rec_tip.is_some_and(|t| is_full_sha40(t) && t == merged_commit)
}

/// Asks the door for `deliver_run` as the rule engine (`specs/ap/door.md` R11, R14) after reading
/// the record and service state strictly before `systemctl start`.
fn deliver_request(
    sys: &mut impl System,
    rule_name: &str,
) -> Result<DeliverBefore, crate::door::DeliverError> {
    let st = crate::door::deliver_state(sys).map_err(crate::door::DeliverError::Failed)?;
    if let Some(sock) = crate::store::service_socket(sys) {
        let req = json!({
            "door": 1,
            "verb": "deliver_run",
            "role": "rule",
            "rule": rule_name,
        });
        match crate::door::call_service(Path::new(&sock), &req, 30_000) {
            Ok(r) if r.success && r.exit == Some(0) => {}
            Ok(r) => {
                return Err(crate::door::DeliverError::Failed(match r.exit {
                    Some(n) => format!("systemctl_exit_{n}"),
                    None => "systemctl_killed".to_owned(),
                }));
            }
            Err(f) if f.code == "not_admitted" => {
                let field: &'static str = match f.field.as_str() {
                    "rule_scope" => "rule_scope",
                    "role" => "role",
                    "uid" => "uid",
                    "principal" => "principal",
                    "store" => "store",
                    "capability" => "capability",
                    "run" => "run",
                    "verb" => "verb",
                    _ => "unknown",
                };
                return Err(crate::door::DeliverError::Refused("not_admitted", field));
            }
            Err(f) => return Err(crate::door::DeliverError::Failed(f.code.to_owned())),
        }
    } else {
        crate::door::deliver_run(sys, &crate::door::Caller::RULE_ENGINE)?;
    }
    Ok(DeliverBefore {
        record: st.record.as_deref().map(sha256_hex),
        invocation_id: st.invocation_id,
        running: st.running,
    })
}

fn read_deliver_request(sys: &impl System) -> Option<Value> {
    let bytes = sys.read(crate::door::DELIVER_REQUEST).ok()?;
    serde_json::from_slice::<Value>(&bytes).ok()
}

/// Evaluates the shared fail-closed post-merge CI truth gate (`deliver::evaluate_ci_gate`) for
/// `target_commit` against `/etc/agent-platform/deliver.json`. Returns `CiGateVerdict::Unconfigured`
/// when `DELIVER_REQUEST` is absent/unconfigured or `target_commit` is absent/non-40-hex (leaving
/// `ap deliver` itself to check the fetched tip).
fn check_deliver_ci_gate(
    sys: &mut impl System,
    target_commit: Option<&str>,
) -> crate::deliver::CiGateVerdict {
    let Some(commit) = target_commit.filter(|s| is_full_sha40(s)) else {
        return crate::deliver::CiGateVerdict::Unconfigured;
    };
    let Some(req) = read_deliver_request(sys) else {
        return crate::deliver::CiGateVerdict::Unconfigured;
    };
    crate::deliver::evaluate_ci_gate(sys, &req, commit)
}

fn ci_gate_ready(verdict: &crate::deliver::CiGateVerdict) -> bool {
    matches!(
        verdict,
        crate::deliver::CiGateVerdict::Unconfigured | crate::deliver::CiGateVerdict::Passed { .. }
    )
}

fn event_is_p0_or_rollback(event: &InboxEvent) -> bool {
    let priority = event
        .payload
        .get("priority")
        .and_then(Value::as_str)
        .unwrap_or("");
    priority.eq_ignore_ascii_case("p0")
        || event
            .payload
            .get("rollback")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

/// Folds a newly arrived merge event into an existing `DeliverCiWait`, returning `true` when
/// `w` was updated (`MF-04`, R22).
fn coalesce_into_deliver_ci_wait(w: &mut DeliverCiWait, event: &InboxEvent, epoch: u64) -> bool {
    if w.event == event.id || w.coalesced.contains(&event.id) {
        return false;
    }
    if w.coalesced.len() < DELIVER_COALESCED_MAX {
        w.coalesced.push(event.id.clone());
    }
    let merged_commit = event
        .payload
        .get("merged_commit")
        .and_then(Value::as_str)
        .filter(|s| is_full_sha40(s))
        .map(str::to_owned)
        .unwrap_or_default();
    w.target_commit = merged_commit;
    if w.again {
        w.again_merged_commit = (!w.target_commit.is_empty()).then(|| w.target_commit.clone());
    }
    w.started_at = epoch;
    true
}

/// The `deliver:run` effect of `rule` on a `unit_merged` event (`specs/ap/orchestrate.md` R22):
/// with a delivery pending, the event is folded into it (`coalesced`); with a CI wait pending,
/// new merges coalesce into `deliver_ci_wait` (updating `target_commit`, appending to `coalesced`,
/// resetting `started_at`, re-evaluating `evaluate_ci_gate`); otherwise checks the coalesce window
/// and `evaluate_ci_gate` (`wave_closed` bypasses coalesce only; `p0`/`rollback` bypasses both)
/// before asking the door to start `ap-deliver.service`.
fn deliver_run_effect(
    sys: &mut impl System,
    state: &mut DurableState,
    rule: &AutomationRule,
    event: &InboxEvent,
    epoch: u64,
) -> EffectOutcome {
    if let Some(p) = state.deliver_run.as_mut() {
        if p.event != event.id
            && !p.coalesced.contains(&event.id)
            && p.coalesced.len() < DELIVER_COALESCED_MAX
        {
            p.coalesced.push(event.id.clone());
        }
        // A delivery already asked for may have fetched its tip before this merge.
        p.again |= p.requested || p.terminal.is_some();
        // Wave 13 N-1: unconditionally overwrite so a newer event without a 40-hex SHA clears stale commit.
        p.again_merged_commit = event
            .payload
            .get("merged_commit")
            .and_then(Value::as_str)
            .filter(|s| is_full_sha40(s))
            .map(str::to_owned);
        return EffectOutcome::Applied("coalesced".to_owned());
    }
    // Bounded non-sliding coalescing (`SF-05`): anchor the deadline to
    // first_uninstalled_merge_at + effective_coalesce_seconds (never sliding).
    // `wave_closed` bypasses coalesce only while still respecting `evaluate_ci_gate`;
    // `p0` / `rollback` bypasses BOTH coalesce and `evaluate_ci_gate` (`MF-04`).
    let is_p0_or_rollback = event_is_p0_or_rollback(event);
    let is_coalesce_bypass = is_p0_or_rollback
        || event.event_kind == "wave_closed"
        || event
            .payload
            .get("wave_closed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let merged_commit = event
        .payload
        .get("merged_commit")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if let Some(mut w) = state.deliver_ci_wait.clone() {
        if is_p0_or_rollback {
            if !is_rule_active(state, rule) {
                state.deliver_ci_wait = None;
                return EffectOutcome::Skipped("rule_disabled".to_owned());
            }
            if w.event != event.id
                && !w.coalesced.contains(&event.id)
                && w.coalesced.len() < DELIVER_COALESCED_MAX
            {
                w.coalesced.push(event.id.clone());
            }
            match deliver_request(sys, &rule.name) {
                Ok(before) => {
                    state.deliver_ci_wait = None;
                    state.first_uninstalled_merge_at = None;
                    state
                        .event_rule_done
                        .entry(w.event.clone())
                        .or_default()
                        .insert(rule.name.clone());
                    for cid in &w.coalesced {
                        state
                            .event_rule_done
                            .entry(cid.clone())
                            .or_default()
                            .insert(rule.name.clone());
                    }
                    state.deliver_run = Some(DeliverPending {
                        rule: rule.name.clone(),
                        event: w.event,
                        coalesced: w.coalesced,
                        again: w.again || before.running,
                        pass: if w.tip_rechecked { w.pass.max(1) } else { 1 },
                        requested: true,
                        requested_epoch: epoch,
                        before: before.record,
                        retries: if w.tip_rechecked { w.retries } else { 0 },
                        terminal: None,
                        finding_tries: 0,
                        from_again: w.from_again,
                        before_invocation_id: before.invocation_id,
                        merged_commit: merged_commit
                            .or_else(|| (!w.target_commit.is_empty()).then_some(w.target_commit)),
                        again_merged_commit: if w.tip_rechecked {
                            w.again_merged_commit
                        } else {
                            None
                        },
                        tip_rechecked: w.tip_rechecked,
                    });
                    return EffectOutcome::Applied("requested".to_owned());
                }
                Err(crate::door::DeliverError::Refused(code, field)) => {
                    state.deliver_ci_wait = None;
                    state
                        .event_rule_done
                        .entry(w.event.clone())
                        .or_default()
                        .insert(rule.name.clone());
                    for cid in &w.coalesced {
                        state
                            .event_rule_done
                            .entry(cid.clone())
                            .or_default()
                            .insert(rule.name.clone());
                    }
                    return EffectOutcome::Failed(format!("door_{code}_{field}"), false);
                }
                Err(crate::door::DeliverError::Failed(reason)) => {
                    return EffectOutcome::Failed(reason, true);
                }
            }
        }
        // Mid-wait merge coalescing (`MF-04`): if not already tracked, update `target_commit`,
        // append to `coalesced`, reset `started_at = epoch`, and defer `evaluate_ci_gate` +
        // promotion to Step 4c (`poll_deliver_ci_wait`) once all newly arrived merges in this tick
        // are coalesced.
        if coalesce_into_deliver_ci_wait(&mut w, event, epoch) {
            state.deliver_ci_wait = Some(w);
        }
        return EffectOutcome::Pending;
    }

    let coalesce_s = effective_coalesce_seconds(state);
    if !is_coalesce_bypass && coalesce_s > 0 {
        let first = *state.first_uninstalled_merge_at.get_or_insert(epoch);
        if epoch < first.saturating_add(coalesce_s) {
            return EffectOutcome::Pending;
        }
    }
    if !is_p0_or_rollback {
        let verdict = check_deliver_ci_gate(sys, merged_commit.as_deref());
        if !ci_gate_ready(&verdict) {
            state.first_uninstalled_merge_at = None;
            state.deliver_ci_wait = Some(DeliverCiWait {
                rule: rule.name.clone(),
                event: event.id.clone(),
                target_commit: merged_commit.unwrap_or_default(),
                started_at: epoch,
                coalesced: Vec::new(),
                from_again: false,
                tip_rechecked: false,
                pass: 1,
                retries: 0,
                again: false,
                again_merged_commit: None,
            });
            return EffectOutcome::Pending;
        }
    }
    if !is_rule_active(state, rule) {
        return EffectOutcome::Skipped("rule_disabled".to_owned());
    }
    match deliver_request(sys, &rule.name) {
        Ok(before) => {
            state.first_uninstalled_merge_at = None;
            state.deliver_run = Some(DeliverPending {
                rule: rule.name.clone(),
                event: event.id.clone(),
                coalesced: Vec::new(),
                again: before.running,
                pass: 1,
                requested: true,
                requested_epoch: epoch,
                before: before.record,
                retries: 0,
                terminal: None,
                finding_tries: 0,
                from_again: false,
                before_invocation_id: before.invocation_id,
                merged_commit,
                again_merged_commit: None,
                tip_rechecked: false,
            });
            EffectOutcome::Applied("requested".to_owned())
        }
        Err(crate::door::DeliverError::Refused(code, field)) => {
            EffectOutcome::Failed(format!("door_{code}_{field}"), false)
        }
        Err(crate::door::DeliverError::Failed(reason)) => EffectOutcome::Failed(reason, true),
    }
}

/// One line of `rule_runs` and of the tick's executions for the pending delivery.
fn deliver_record(
    state: &mut DurableState,
    counters: &mut TickCounters,
    event: &str,
    rule: &str,
    status: &str,
    reason: &str,
    ts: &str,
) {
    let exec = RuleExecution {
        event_id: event.to_owned(),
        rule: rule.to_owned(),
        status: status.to_owned(),
        action: if status == "fallback_fired" {
            "notify:local".to_owned()
        } else {
            DELIVER_RUN.to_owned()
        },
        at: ts.to_owned(),
        reason: Some(reason.to_owned()),
    };
    push_rule_run(state, exec.clone());
    counters.executions.push(exec);
}

/// The longest a delivery may stay pending while the service's state cannot be read.
const DELIVER_WAIT_MAX_SECONDS: u64 = 7_200;

/// Follows the one pending delivery of `deliver:run` (`specs/ap/orchestrate.md` R22); returns
/// whether the state changed.
fn poll_deliver_run(
    sys: &mut impl System,
    store_dir: &Path,
    state: &mut DurableState,
    ts: &str,
    epoch: u64,
    file_max_outbox_seq: u64,
    counters: &mut TickCounters,
) -> bool {
    let Some(mut p) = state.deliver_run.clone() else {
        return false;
    };
    let Some(rule) = state
        .rules
        .get(&p.rule)
        .filter(|r| r.effect_action == DELIVER_RUN)
        .cloned()
    else {
        state.deliver_run = None;
        return true;
    };
    let mut request_now = false;
    let mut recheck_request = false;
    if p.terminal.is_none() {
        if !p.requested {
            request_now = true;
        } else {
            let read = match crate::door::deliver_state(sys) {
                Ok(st) => Some(st),
                Err(reason) => {
                    if epoch < p.requested_epoch.saturating_add(DELIVER_WAIT_MAX_SECONDS) {
                        return false;
                    }
                    p.terminal = Some(deliver_terminal_of(
                        &p,
                        format!("state_unreadable:{reason}"),
                        None,
                    ));
                    None
                }
            };
            if let Some(st) = read {
                if st.running {
                    return false;
                }
                let cur_digest = st.record.as_deref().map(sha256_hex);
                let fresh = cur_digest != p.before;
                let advanced = service_advanced(&st, p.before_invocation_id.as_deref());
                let mut decided: Option<(DeliverClass, bool)> = None;
                if !fresh {
                    if p.again && !p.tip_rechecked {
                        // N2: request merged into an already-running service that stopped without
                        // changing last.json; rearm once against the now-idle unit.
                        p.tip_rechecked = true;
                        // Wave 13 N-2: clear redundant `again` on rearm unless a newer merge coalesced.
                        if p.again_merged_commit.is_none() {
                            p.again = false;
                        }
                        request_now = true;
                        recheck_request = true;
                    } else if epoch
                        < p.requested_epoch
                            .saturating_add(DELIVER_START_GRACE_SECONDS)
                    {
                        return false;
                    } else {
                        let attributed_exit = if advanced { st.exit } else { None };
                        decided = Some((
                            DeliverClass::Terminal(match attributed_exit {
                                Some(n) if n != 0 => format!("no_record:exit_{n}"),
                                _ => "no_record".to_owned(),
                            }),
                            false,
                        ));
                    }
                } else {
                    let (owner, rec_tip) = classify_record_owner(
                        &st,
                        p.before_invocation_id.as_deref(),
                        st.record.as_deref(),
                    );
                    let raw_bytes = st.record.as_deref().unwrap_or_default();
                    match owner {
                        RecordOwner::Own | RecordOwner::Malformed => {
                            let class = classify_deliver(st.exit, raw_bytes);
                            if matches!(class, DeliverClass::Success { .. })
                                && let Some(mc) =
                                    p.merged_commit.as_deref().filter(|s| is_full_sha40(s))
                                && !tip_matches(mc, rec_tip.as_deref())
                                && !p.tip_rechecked
                            {
                                // N2: tip check on every Success close (Own as well as Foreign).
                                p.tip_rechecked = true;
                                // Wave 13 N-2: clear redundant `again` on rearm unless a newer merge coalesced.
                                if p.again_merged_commit.is_none() {
                                    p.again = false;
                                }
                                request_now = true;
                                recheck_request = true;
                            } else {
                                decided = Some((class, true));
                            }
                        }
                        RecordOwner::Foreign => {
                            if advanced
                                && let Some(n) = st.exit
                                && n != 0
                            {
                                // N1: bounded 1-recheck before overwritten:exit_<n>.
                                if !p.tip_rechecked {
                                    p.tip_rechecked = true;
                                    request_now = true;
                                    recheck_request = true;
                                } else {
                                    decided = Some((
                                        DeliverClass::Terminal(format!("overwritten:exit_{n}")),
                                        true,
                                    ));
                                }
                            } else {
                                let inner = classify_deliver(None, raw_bytes);
                                match inner {
                                    DeliverClass::Success { .. } => {
                                        if let Some(mc) =
                                            p.merged_commit.as_deref().filter(|s| is_full_sha40(s))
                                            && !tip_matches(mc, rec_tip.as_deref())
                                            && !p.tip_rechecked
                                        {
                                            p.tip_rechecked = true;
                                            request_now = true;
                                            recheck_request = true;
                                        } else {
                                            decided = Some((inner, true));
                                        }
                                    }
                                    _ if !advanced => {
                                        // N3 + S2 + F2: enforce grace FIRST; if a pre-existing
                                        // running service finished past grace, spend one rearm
                                        // before reporting false no_record.
                                        if epoch
                                            >= p.requested_epoch
                                                .saturating_add(DELIVER_START_GRACE_SECONDS)
                                        {
                                            if p.again && !p.tip_rechecked {
                                                p.tip_rechecked = true;
                                                // Wave 13 N-2: clear redundant `again` on rearm unless a newer merge coalesced.
                                                if p.again_merged_commit.is_none() {
                                                    p.again = false;
                                                }
                                                request_now = true;
                                                recheck_request = true;
                                            } else {
                                                decided = Some((
                                                    DeliverClass::Terminal("no_record".to_owned()),
                                                    false,
                                                ));
                                            }
                                        } else {
                                            p.before = cur_digest;
                                            state.deliver_run = Some(p);
                                            return true;
                                        }
                                    }
                                    _ => {
                                        // N4 + S2: single bounded recheck after own exit 0/None.
                                        if !p.tip_rechecked {
                                            p.tip_rechecked = true;
                                            request_now = true;
                                            recheck_request = true;
                                        } else {
                                            decided = Some((
                                                DeliverClass::Terminal(
                                                    "overwritten:foreign_error".to_owned(),
                                                ),
                                                true,
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some((class, keep_record)) = decided {
                    match class {
                        DeliverClass::Success { end, engine } => {
                            let reason = if engine { "installed_engine" } else { &end };
                            deliver_record(
                                state,
                                counters,
                                &p.event,
                                &rule.name,
                                "delivered",
                                reason,
                                ts,
                            );
                            if engine && p.pass == 1 && is_rule_active(state, &rule) {
                                // N5: pass 2 NEVER resets tip_rechecked.
                                p.pass = 2;
                                p.retries = 0;
                                p.requested = false;
                                request_now = true;
                            } else {
                                let _ = apply_rule_outcome_locked(
                                    state,
                                    &rule.name,
                                    true,
                                    None,
                                    ts,
                                    file_max_outbox_seq,
                                );
                                deliver_conclude(state, &rule, p, epoch);
                                return true;
                            }
                        }
                        DeliverClass::Transient(code) => {
                            if is_rule_active(state, &rule)
                                && p.retries < rule.effective_max_retries()
                            {
                                p.retries = p.retries.saturating_add(1);
                                p.requested = false;
                                deliver_record(
                                    state,
                                    counters,
                                    &p.event,
                                    &rule.name,
                                    "deliver_retry",
                                    &code,
                                    ts,
                                );
                                state.deliver_run = Some(p);
                                return true;
                            }
                            let reason = format!("left_to_timer:{code}");
                            deliver_record(
                                state, counters, &p.event, &rule.name, "skipped", &reason, ts,
                            );
                            deliver_conclude(state, &rule, p, epoch);
                            return true;
                        }
                        DeliverClass::Terminal(reason) => {
                            // A record left unchanged is an earlier delivery's: none of its members.
                            let record = st.record.as_deref().filter(|_| keep_record);
                            p.terminal = Some(deliver_terminal_of(&p, reason, record));
                        }
                    }
                }
            }
        }
    }
    if request_now {
        if !is_rule_active(state, &rule) {
            deliver_record(
                state,
                counters,
                &p.event,
                &rule.name,
                "skipped",
                "rule_disabled",
                ts,
            );
            state.deliver_run = None;
            return true;
        }
        if recheck_request {
            let check_commit = p
                .again_merged_commit
                .as_deref()
                .or(p.merged_commit.as_deref());
            // Park recheck into `deliver_ci_wait` preserving its bounded request budget
            // (`tip_rechecked`, `pass`, `retries`, `again`, `again_merged_commit`), so Step 4b
            // coalesces any new merges and Step 4c (`poll_deliver_ci_wait`) evaluates CI and
            // promotes once green.
            state.deliver_run = None;
            state.deliver_ci_wait = Some(DeliverCiWait {
                rule: rule.name.clone(),
                event: p.event.clone(),
                target_commit: check_commit.unwrap_or_default().to_owned(),
                started_at: epoch,
                coalesced: p.coalesced.clone(),
                from_again: p.from_again,
                tip_rechecked: p.tip_rechecked,
                pass: p.pass,
                retries: p.retries,
                again: p.again,
                again_merged_commit: p.again_merged_commit.clone(),
            });
            return true;
        }
        match deliver_request(sys, &rule.name) {
            Ok(before) => {
                p.rearm(before, epoch);
                let reason = if p.pass == 2 && p.retries == 0 {
                    "second_pass".to_owned()
                } else {
                    format!("retry_{}", p.retries)
                };
                deliver_record(
                    state,
                    counters,
                    &p.event,
                    &rule.name,
                    "deliver_requested",
                    &reason,
                    ts,
                );
                state.deliver_run = Some(p);
                return true;
            }
            Err(crate::door::DeliverError::Failed(_))
                if p.retries < rule.effective_max_retries() =>
            {
                p.retries = p.retries.saturating_add(1);
                state.deliver_run = Some(p);
                return true;
            }
            Err(crate::door::DeliverError::Refused("not_admitted", "rule_scope"))
                if p.from_again =>
            {
                deliver_record(
                    state,
                    counters,
                    &p.event,
                    &rule.name,
                    "skipped",
                    "nothing_left",
                    ts,
                );
                state.deliver_run = None;
                return true;
            }
            Err(e) => {
                let reason = match e {
                    crate::door::DeliverError::Refused(code, field) => {
                        format!("door_{code}_{field}")
                    }
                    crate::door::DeliverError::Failed(reason) => format!("request_failed:{reason}"),
                };
                p.terminal = Some(deliver_terminal_of(&p, reason, None));
            }
        }
    }
    if p.terminal.is_none() {
        state.deliver_run = Some(p);
        return true;
    }
    finish_deliver_terminal(
        sys,
        store_dir,
        state,
        &rule,
        p,
        ts,
        epoch,
        file_max_outbox_seq,
        counters,
    );
    true
}

/// Concludes a pending delivery that has reached a terminal error (`p.terminal.is_some()`):
/// opens its finding (retrying on retryable store errors without re-requesting delivery), emits
/// `deliver_terminal`, records `effect_failed` + fallback, preserves drift timestamp, and
/// concludes `p`.
#[allow(
    clippy::too_many_arguments,
    reason = "internal terminal conclusion helper shared by poll_deliver_run and poll_deliver_ci_wait"
)]
fn finish_deliver_terminal(
    sys: &mut impl System,
    store_dir: &Path,
    state: &mut DurableState,
    rule: &AutomationRule,
    mut p: DeliverPending,
    ts: &str,
    epoch: u64,
    file_max_outbox_seq: u64,
    counters: &mut TickCounters,
) {
    let Some(term) = p.terminal.clone() else {
        state.deliver_run = Some(p);
        return;
    };
    let finding = match deliver_finding(sys, store_dir, rule, &term) {
        Ok(key) => Ok(key),
        Err(EffectOutcome::Failed(_, true)) if p.finding_tries < rule.effective_max_retries() => {
            p.finding_tries = p.finding_tries.saturating_add(1);
            state.deliver_run = Some(p);
            return;
        }
        Err(EffectOutcome::Failed(code, _)) => Err(code),
        Err(_) => Err("finding_not_opened".to_owned()),
    };
    let key = finding.as_ref().ok().cloned();
    let id = format!("deliver-terminal:{}", term.digest);
    if !state.inbox.iter().any(|e| e.id == id) {
        if let Some(paused) = apply_rule_outcome_locked(
            state,
            &rule.name,
            false,
            Some(&term.reason),
            ts,
            file_max_outbox_seq,
        ) {
            let _ = open_auto_pause_finding(sys, store_dir, &paused);
        }
        state.inbox.push(InboxEvent {
            id,
            event_kind: DELIVER_TERMINAL.to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({
                "rule": rule.name,
                "event": p.event,
                "coalesced": p.coalesced,
                "pass": p.pass,
                "reason": term.reason,
                "end": term.end,
                "code": term.code,
                "install": term.install,
                "tip": term.tip,
                "finding": key,
            }),
            emitted_at: ts.to_owned(),
            emitted_epoch: epoch,
            processed: false,
        });
    }
    let reason = match &finding {
        Ok(_) => term.reason.clone(),
        Err(code) => format!("{}; finding_failed:{code}", term.reason),
    };
    deliver_record(
        state,
        counters,
        &p.event,
        &rule.name,
        "effect_failed",
        &reason,
        ts,
    );
    if rule.fallback_action.as_deref() == Some("notify:local")
        && state.outbox_pending.len() < OUTBOX_PENDING_LIMIT
    {
        let subject = state
            .inbox
            .iter()
            .find(|e| e.id == p.event)
            .and_then(|e| e.payload.get("unit").and_then(Value::as_str))
            .or_else(|| p.event.strip_prefix(LEVEL_MERGE_PREFIX))
            .map_or_else(|| p.event.clone(), str::to_owned);
        stage_outbox_entry(
            state,
            file_max_outbox_seq,
            ts,
            &rule.name,
            &p.event,
            format!("[fallback] {DELIVER_RUN} {subject}: {}", term.reason),
        );
        deliver_record(
            state,
            counters,
            &p.event,
            &rule.name,
            "fallback_fired",
            &term.reason,
            ts,
        );
        counters.fallback_fired += 1;
    }
    // SF-R2-5: We are strictly inside the terminal-failure branch (after `p.terminal` is `Some`).
    // Never leave drift silently cleared on a terminal failure — even if the failed build already
    // fetched `target_tip` (`term.tip == p.merged_commit`) without installing it.
    state.first_uninstalled_merge_at.get_or_insert(epoch);
    deliver_conclude(state, rule, p, epoch);
}

/// Independent CI wait poller (`MF-04`, `MF-04a`): runs on EVERY tick when `deliver_run.is_none()`
/// and `deliver_ci_wait.is_some()` (after Step 4b merge coalescing). Re-checks `is_rule_active`
/// on every tick and immediately before `deliver_request`; clears `deliver_ci_wait` with
/// `skipped`/`rule_disabled` without calling `deliver_request` whenever the rule is missing,
/// disabled, muted, or paused.
fn poll_deliver_ci_wait(
    sys: &mut impl System,
    store_dir: &Path,
    state: &mut DurableState,
    ts: &str,
    epoch: u64,
    file_max_outbox_seq: u64,
    counters: &mut TickCounters,
) -> bool {
    poll_deliver_ci_wait_with(
        sys,
        store_dir,
        state,
        ts,
        epoch,
        file_max_outbox_seq,
        counters,
        deliver_request,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal CI wait poller with injectable deliver_request for deterministic refusal tests"
)]
fn poll_deliver_ci_wait_with<S, F>(
    sys: &mut S,
    store_dir: &Path,
    state: &mut DurableState,
    ts: &str,
    epoch: u64,
    file_max_outbox_seq: u64,
    counters: &mut TickCounters,
    mut request_fn: F,
) -> bool
where
    S: System,
    F: FnMut(&mut S, &str) -> Result<DeliverBefore, crate::door::DeliverError>,
{
    if state.deliver_run.is_some() {
        return false;
    }
    let Some(mut w) = state.deliver_ci_wait.clone() else {
        return false;
    };
    let rule = state
        .rules
        .get(&w.rule)
        .filter(|r| r.effect_action == DELIVER_RUN)
        .cloned();
    let Some(rule) = rule.filter(|r| is_rule_active(state, r)) else {
        deliver_record(
            state,
            counters,
            &w.event,
            &w.rule,
            "skipped",
            "rule_disabled",
            ts,
        );
        state.deliver_ci_wait = None;
        return true;
    };
    let verdict = check_deliver_ci_gate(
        sys,
        (!w.target_commit.is_empty()).then_some(w.target_commit.as_str()),
    );
    if !ci_gate_ready(&verdict) {
        return false;
    }
    // Re-check `is_rule_active` immediately before `deliver_request` (`MF-04a`).
    if !is_rule_active(state, &rule) {
        deliver_record(
            state,
            counters,
            &w.event,
            &rule.name,
            "skipped",
            "rule_disabled",
            ts,
        );
        state.deliver_ci_wait = None;
        return true;
    }
    let is_recheck = w.tip_rechecked;
    let is_initial = !w.from_again && !is_recheck;
    let mark_done = |state: &mut DurableState, w: &DeliverCiWait| {
        state
            .event_rule_done
            .entry(w.event.clone())
            .or_default()
            .insert(rule.name.clone());
        for cid in &w.coalesced {
            state
                .event_rule_done
                .entry(cid.clone())
                .or_default()
                .insert(rule.name.clone());
        }
    };
    let stage_initial_fallback =
        |state: &mut DurableState, counters: &mut TickCounters, event_id: &str, reason: &str| {
            if rule.fallback_action.as_deref() == Some("notify:local")
                && state.outbox_pending.len() < OUTBOX_PENDING_LIMIT
            {
                let subject = state
                    .inbox
                    .iter()
                    .find(|e| e.id == event_id)
                    .and_then(|e| e.payload.get("unit").and_then(Value::as_str))
                    .or_else(|| event_id.strip_prefix(LEVEL_MERGE_PREFIX))
                    .map_or_else(|| event_id.to_owned(), str::to_owned);
                stage_outbox_entry(
                    state,
                    file_max_outbox_seq,
                    ts,
                    &rule.name,
                    event_id,
                    format!("[fallback] {DELIVER_RUN} {subject}: {reason}"),
                );
                deliver_record(
                    state,
                    counters,
                    event_id,
                    &rule.name,
                    "fallback_fired",
                    reason,
                    ts,
                );
                counters.fallback_fired += 1;
            }
        };
    let mut next = DeliverPending {
        rule: rule.name.clone(),
        event: w.event.clone(),
        coalesced: w.coalesced.clone(),
        again: w.again,
        pass: if is_recheck { w.pass.max(1) } else { 1 },
        requested: false,
        requested_epoch: epoch,
        before: None,
        retries: if is_recheck { w.retries } else { 0 },
        terminal: None,
        finding_tries: 0,
        from_again: w.from_again,
        before_invocation_id: None,
        merged_commit: (!w.target_commit.is_empty()).then(|| w.target_commit.clone()),
        again_merged_commit: if is_recheck {
            w.again_merged_commit.clone()
        } else {
            None
        },
        tip_rechecked: is_recheck,
    };
    match request_fn(sys, &rule.name) {
        Ok(before) => {
            state.deliver_ci_wait = None;
            state.first_uninstalled_merge_at = None;
            mark_done(state, &w);
            next.rearm(before, epoch);
            state.deliver_run = Some(next);
            if is_recheck {
                deliver_record(
                    state,
                    counters,
                    &w.event,
                    &rule.name,
                    "deliver_requested",
                    "recheck",
                    ts,
                );
            } else if w.from_again {
                deliver_record(
                    state,
                    counters,
                    &w.event,
                    &rule.name,
                    "deliver_requested",
                    "again",
                    ts,
                );
            } else {
                deliver_record(
                    state,
                    counters,
                    &w.event,
                    &rule.name,
                    "fired",
                    "requested",
                    ts,
                );
                counters.rules_fired += 1;
                counters.events_processed += 1;
                if let Some(r_mut) = state.rules.get_mut(&rule.name) {
                    r_mut.last_fired_at = Some(epoch);
                }
                let stats = state
                    .rule_stats
                    .entry(rule.name.clone())
                    .or_insert(RuleRunSummary {
                        fired: 0,
                        last_fired_at: None,
                    });
                stats.fired += 1;
                stats.last_fired_at = Some(ts.to_owned());
                prune_rule_from_event_map(&mut state.cooldown_skipped_events, &rule.name);
            }
        }
        Err(crate::door::DeliverError::Refused("not_admitted", "rule_scope")) if w.from_again => {
            state.deliver_ci_wait = None;
            mark_done(state, &w);
            deliver_record(
                state,
                counters,
                &w.event,
                &rule.name,
                "skipped",
                "nothing_left",
                ts,
            );
        }
        Err(crate::door::DeliverError::Refused(code, field)) if is_initial => {
            state.deliver_ci_wait = None;
            mark_done(state, &w);
            let reason = format!("door_{code}_{field}");
            deliver_record(
                state,
                counters,
                &w.event,
                &rule.name,
                "effect_failed",
                &reason,
                ts,
            );
            counters.events_processed += 1;
            stage_initial_fallback(state, counters, &w.event, &reason);
        }
        Err(crate::door::DeliverError::Refused(code, field)) => {
            state.deliver_ci_wait = None;
            mark_done(state, &w);
            let reason = format!("door_{code}_{field}");
            next.requested = true;
            next.terminal = Some(deliver_terminal_of(&next, reason, None));
            finish_deliver_terminal(
                sys,
                store_dir,
                state,
                &rule,
                next,
                ts,
                epoch,
                file_max_outbox_seq,
                counters,
            );
        }
        Err(crate::door::DeliverError::Failed(reason)) if is_initial => {
            let first = w.retries == 0;
            w.retries = w.retries.saturating_add(1);
            let budget = rule.effective_max_retries().saturating_add(1);
            if first {
                deliver_record(
                    state,
                    counters,
                    &w.event,
                    &rule.name,
                    "effect_failed",
                    &reason,
                    ts,
                );
            }
            counters.events_processed += 1;
            if w.retries < budget {
                state.deliver_ci_wait = Some(w);
            } else {
                state.deliver_ci_wait = None;
                mark_done(state, &w);
                stage_initial_fallback(state, counters, &w.event, &reason);
            }
        }
        Err(crate::door::DeliverError::Failed(reason)) => {
            state.deliver_ci_wait = None;
            mark_done(state, &w);
            if next.retries < rule.effective_max_retries() {
                next.retries = next.retries.saturating_add(1);
                next.requested = false;
                state.deliver_run = Some(next);
            } else {
                next.requested = true;
                next.terminal = Some(deliver_terminal_of(
                    &next,
                    format!("request_failed:{reason}"),
                    None,
                ));
                finish_deliver_terminal(
                    sys,
                    store_dir,
                    state,
                    &rule,
                    next,
                    ts,
                    epoch,
                    file_max_outbox_seq,
                    counters,
                );
            }
        }
    }
    true
}

/// The terminal end of `p` for `reason`, with the record's members when there is one.
fn deliver_terminal_of(
    p: &DeliverPending,
    reason: String,
    record: Option<&[u8]>,
) -> DeliverTerminal {
    let v: Value = record
        .and_then(|b| serde_json::from_slice(b).ok())
        .unwrap_or(Value::Null);
    let text = |k: &str| v[k].as_str().map(str::to_owned);
    let digest = match record {
        Some(b) => sha256_hex(b),
        None => sha256_hex(format!("{}:{}:{reason}", p.event, p.requested_epoch).as_bytes()),
    };
    DeliverTerminal {
        end: text("end"),
        code: text("code"),
        install: text("install"),
        tip: text("tip"),
        digest: digest[..16].to_owned(),
        reason,
    }
}

/// Concludes the pending delivery `p`: a later event folded into it populates `deliver_ci_wait`
/// (`from_again: true`) while the rule is active instead of calling `deliver_request` directly,
/// so `poll_deliver_ci_wait` gates promotion on `evaluate_ci_gate`.
fn deliver_conclude(
    state: &mut DurableState,
    rule: &AutomationRule,
    p: DeliverPending,
    epoch: u64,
) {
    state.deliver_run = None;
    if !(p.again && is_rule_active(state, rule)) {
        return;
    }
    let event = p
        .coalesced
        .last()
        .cloned()
        .unwrap_or_else(|| p.event.clone());
    let merged_commit = if event == p.event {
        p.merged_commit
    } else {
        p.again_merged_commit.or_else(|| {
            state
                .inbox
                .iter()
                .find(|e| e.id == event)
                .and_then(|e| e.payload.get("merged_commit").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
    };
    state.deliver_ci_wait = Some(DeliverCiWait {
        rule: rule.name.clone(),
        event,
        target_commit: merged_commit.unwrap_or_default(),
        started_at: epoch,
        coalesced: Vec::new(),
        from_again: true,
        tip_rechecked: false,
        pass: 1,
        retries: 0,
        again: false,
        again_merged_commit: None,
    });
}

/// The finding of a terminal delivery (`specs/ap/orchestrate.md` R22): one per reason, key
/// `deliver-run-<reason>` (lower-case letters, digits and `-`), opened by `open_finding` (kind
/// `incident`, severity `act`, detector `ap-deliver-run`) as agent `ap-orchestrate` claiming role
/// `lead`; a key in use is seen again (`see_finding_again`), and one no longer live reopened
/// (`reopen_finding`). Each request id is made of the rule, the verb, the key and the record's digest.
fn deliver_finding(
    sys: &mut impl System,
    store_dir: &Path,
    rule: &AutomationRule,
    term: &DeliverTerminal,
) -> Result<String, EffectOutcome> {
    let mut key: String = format!("deliver-run-{}", term.reason)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    key.truncate(100);
    let none = || "null".to_owned();
    let summary = truncate_utf8(
        &format!(
            "ap deliver ended {} after a merge (rule {})",
            term.reason, rule.name
        ),
        600,
    );
    let evidence = truncate_utf8(
        &format!(
            "end {}, code {}, install {}, tip {}, record {}",
            term.end.clone().unwrap_or_else(none),
            term.code.clone().unwrap_or_else(none),
            term.install.clone().unwrap_or_else(none),
            term.tip.clone().unwrap_or_else(none),
            term.digest
        ),
        2_000,
    );
    let actor = crate::store::Actor {
        agent: "ap-orchestrate",
        session: &rule.name,
        role: rule_effect_role(),
    };
    let finding = crate::host::id("finding", &key);
    let mut apply = |verb: &str, action: &str, parameters: Value| {
        let rid = effect_request_id(&rule.name, &format!("{verb}:{key}:{}", term.digest));
        let body = crate::store::body(&actor, action, rid, parameters);
        let v = store_effect_call(
            sys,
            store_dir,
            &["action", "apply", "--client", "ap"],
            &body,
        )?;
        match v["result"]["outcome"].as_str() {
            Some("applied" | "already_applied") => Ok(()),
            _ => Err(EffectOutcome::Failed(
                "store_answer_unreadable".to_owned(),
                true,
            )),
        }
    };
    let opened = apply(
        "open",
        "open_finding",
        json!({"finding": finding, "kind": "incident", "detector": DELIVER_DETECTOR,
            "summary": summary, "evidence": evidence, "severity": "act"}),
    );
    match opened {
        Err(EffectOutcome::Failed(code, false)) if code == "revision_conflict" => {}
        other => return other.map(|()| key.clone()),
    }
    match apply(
        "see",
        "see_finding_again",
        json!({"finding": finding, "evidence": evidence, "severity": "act"}),
    ) {
        Err(EffectOutcome::Failed(_, false)) => {}
        other => return other.map(|()| key.clone()),
    }
    apply(
        "reopen",
        "reopen_finding",
        json!({"finding": finding, "evidence": evidence}),
    )
    .map(|()| key.clone())
}

/// One `ont` call of an action effect with `--sql-store` (R12): `store_busy` asked again up to five
/// times; a refusal of the store is a final failure named by its code, anything else unreadable or
/// failed a failure a later tick may try again.
fn store_effect_call(
    sys: &mut impl System,
    store_dir: &Path,
    command: &[&str],
    body: &Value,
) -> Result<Value, EffectOutcome> {
    let again = |code: &str| EffectOutcome::Failed(code.to_owned(), true);
    let mut tries = 0usize;
    loop {
        let reply = orchestrate_ont_call(sys, store_dir, command, body, 30_000, None)
            .map_err(|f| again(f.code))?;
        let v: Value =
            serde_json::from_slice(&reply.bytes).map_err(|_| again("store_answer_unreadable"))?;
        if v["code"] == "store_busy" {
            if tries < 5 {
                tries += 1;
                sys.pause(Duration::from_millis(200));
                continue;
            }
            return Err(again("store_busy"));
        }
        if v["status"] == "refused"
            && let Some(code) = v["code"].as_str()
        {
            return Err(EffectOutcome::Failed(code.to_owned(), false));
        }
        if !reply.success || v["status"] != "ok" || !v["result"].is_object() {
            return Err(again("store_answer_unreadable"));
        }
        return Ok(v);
    }
}

/// The head revision and fields of one object by `ont get`, each field its value or null;
/// `None` when the store does not hold it (its refusal `unavailable`).
fn store_get_head_and_fields(
    sys: &mut impl System,
    store_dir: &Path,
    kind: &str,
    key: &str,
) -> Result<Option<(String, Value)>, EffectOutcome> {
    let object = crate::host::id(kind, key);
    let v = match store_effect_call(sys, store_dir, &["get"], &json!({ "id": object })) {
        Err(EffectOutcome::Failed(code, false)) if code == "unavailable" => return Ok(None),
        other => other?,
    };
    let unreadable = || EffectOutcome::Failed("store_answer_unreadable".to_owned(), true);
    let objects = v["result"]["objects"].as_array().ok_or_else(unreadable)?;
    let [o] = objects.as_slice() else {
        return Err(unreadable());
    };
    if o["id"]["native_key"] != key {
        return Err(unreadable());
    }
    let head = o["head"].as_str().ok_or_else(unreadable)?;
    let observation = o["observations"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|ob| ob["revision"] == head)
        .ok_or_else(unreadable)?;
    let fields = observation["fields"].as_object().ok_or_else(unreadable)?;
    Ok(Some((
        head.to_owned(),
        fields
            .iter()
            .map(|(k, f)| {
                let value = if f["kind"] == "value" {
                    f["value"].clone()
                } else {
                    Value::Null
                };
                (k.clone(), value)
            })
            .collect(),
    )))
}

/// The fields of the head of one object by `ont get`, each the value or null; `None` when the store
/// does not hold it (its refusal `unavailable`).
fn store_get_fields(
    sys: &mut impl System,
    store_dir: &Path,
    kind: &str,
    key: &str,
) -> Result<Option<Value>, EffectOutcome> {
    Ok(store_get_head_and_fields(sys, store_dir, kind, key)?.map(|(_, fields)| fields))
}

/// Whether a failed call is the bound of `Host::call` passing: `process_failed` with the cause
/// `timeout` (or a fake's code `timeout`).
fn is_call_timeout(f: &crate::host::Failure) -> bool {
    f.code == "timeout" || (f.code == "process_failed" && f.detail["cause"] == "timeout")
}

/// Runs one `store` use check (`specs/ap/orchestrate.md` R21, Design 11.7 K6): `ont fn <name>`
/// with `{"parameters": args}` (the value read is the function's `answer`) or `ont render` with
/// `{"view", "args"}` (the value read is the whole answer, a truncated rendering refused), each
/// with `--sql-store` and `ONT_ROLE` unchanged, `store_busy` asked again up to five times; then the
/// value at the RFC 6901 `pointer` must equal `equals`. A refusal of the store is a final failure
/// named by its code, an unreadable answer or a failed call one a later tick may try again; an
/// absent pointer is `use_check_pointer_absent`, another value `use_check_mismatch`.
fn run_use_check_store(
    sys: &mut impl System,
    store_dir: &Path,
    source: &UseCheckSource,
    check_args: &Value,
    pointer: &str,
    equals: &Value,
) -> Result<(), EffectOutcome> {
    let (command, body): (Vec<&str>, Value) = match source {
        UseCheckSource::Function(name) => (
            vec!["fn", name.as_str()],
            json!({ "parameters": check_args }),
        ),
        UseCheckSource::View(name) => (vec!["render"], json!({ "view": name, "args": check_args })),
    };
    let again = |code: &str| EffectOutcome::Failed(code.to_owned(), true);
    let within = (USE_CHECK_SECONDS + 30) * 1_000;
    let mut tries = 0usize;
    let v = loop {
        let reply =
            orchestrate_ont_call(sys, store_dir, &command, &body, within, None).map_err(|f| {
                again(if is_call_timeout(&f) {
                    "use_check_timeout"
                } else {
                    f.code
                })
            })?;
        let v: Value =
            serde_json::from_slice(&reply.bytes).map_err(|_| again("store_answer_unreadable"))?;
        if v["code"] == "store_busy" {
            if tries < 5 {
                tries += 1;
                sys.pause(Duration::from_millis(200));
                continue;
            }
            return Err(again("store_busy"));
        }
        if v["status"] == "refused"
            && let Some(code) = v["code"].as_str()
        {
            return Err(EffectOutcome::Failed(code.to_owned(), false));
        }
        if !reply.success {
            return Err(again("store_answer_unreadable"));
        }
        break v;
    };
    let value = match source {
        UseCheckSource::Function(name) => match v.get("answer") {
            Some(answer) if v["function"] == name.as_str() => answer.clone(),
            _ => return Err(again("store_answer_unreadable")),
        },
        UseCheckSource::View(_) => {
            if v["status"] != "ok" {
                return Err(again("store_answer_unreadable"));
            }
            if v["truncated"] == true {
                return Err(EffectOutcome::Failed(
                    "use_check_view_truncated".to_owned(),
                    false,
                ));
            }
            v
        }
    };
    match value.pointer(pointer) {
        None => Err(EffectOutcome::Failed(
            "use_check_pointer_absent".to_owned(),
            false,
        )),
        Some(found) if found == equals => Ok(()),
        Some(_) => Err(EffectOutcome::Failed(
            "use_check_mismatch".to_owned(),
            false,
        )),
    }
}

fn prune_notified_rules(state: &mut DurableState) -> bool {
    let active_rules: BTreeSet<String> = state
        .rules
        .values()
        .filter(|r| is_rule_active(state, r))
        .map(|r| r.name.clone())
        .collect();
    let evaluating_rules: BTreeSet<String> = state
        .rules
        .values()
        .filter(|r| rule_evaluates(state, r))
        .map(|r| r.name.clone())
        .collect();
    let active_urgent_rules: BTreeSet<String> = state
        .rules
        .values()
        .filter(|r| active_rules.contains(&r.name) && r.event_kind == "finding_urgent")
        .map(|r| r.name.clone())
        .collect();
    let mut changed = false;
    state.notified.retain(|_, rules_map| {
        let before = rules_map.len();
        rules_map.retain(|rule_name, _| active_urgent_rules.contains(rule_name));
        if rules_map.len() != before {
            changed = true;
        }
        !rules_map.is_empty()
    });
    state.failing_conditions.retain(|kind, rules_set| {
        let before = rules_set.len();
        rules_set.retain(|rule_name| {
            evaluating_rules.contains(rule_name)
                && state.rules.get(rule_name).is_some_and(|r| {
                    r.event_kind == *kind
                        || kind.strip_prefix("level:") == Some(r.effect_action.as_str())
                })
        });
        if rules_set.len() != before {
            changed = true;
        }
        !rules_set.is_empty()
    });
    if retain_active_event_rule_markers(
        &mut state.cooldown_skipped_events,
        &state.rules,
        &evaluating_rules,
        false,
    ) {
        changed = true;
    }
    if retain_active_event_rule_markers(
        &mut state.not_executed_events,
        &state.rules,
        &active_rules,
        true,
    ) {
        changed = true;
    }
    changed
}

fn prune_rule_from_event_map(map: &mut BTreeMap<String, BTreeSet<String>>, rule_name: &str) {
    map.retain(|_, rules_set| {
        rules_set.remove(rule_name);
        !rules_set.is_empty()
    });
}

fn retain_open_urgent_event_markers(
    map: &mut BTreeMap<String, BTreeSet<String>>,
    open_keys: &BTreeSet<String>,
) -> bool {
    let before = map.len();
    map.retain(
        |event_id, _| match event_id.strip_prefix("finding-urgent:") {
            Some(key) => open_keys.contains(key),
            None => true,
        },
    );
    map.len() != before
}

fn retain_current_digest_markers(
    map: &mut BTreeMap<String, BTreeSet<String>>,
    current_week: &str,
) -> bool {
    let before = map.len();
    map.retain(|event_id, _| match event_id.strip_prefix("digest:") {
        Some(week) => week == current_week,
        None => true,
    });
    map.len() != before
}

fn retain_active_event_rule_markers(
    map: &mut BTreeMap<String, BTreeSet<String>>,
    rules: &BTreeMap<String, AutomationRule>,
    active_rules: &BTreeSet<String>,
    require_legacy: bool,
) -> bool {
    let mut changed = false;
    map.retain(|event_id, rules_set| {
        let before = rules_set.len();
        rules_set.retain(|rule_name| {
            let Some(rule) = rules.get(rule_name) else {
                return false;
            };
            if !active_rules.contains(rule_name) {
                return false;
            }
            if require_legacy && ALLOWED_EFFECTS.contains(&rule.effect_action.as_str()) {
                return false;
            }
            if event_id.starts_with("finding-urgent:") {
                rule.event_kind == "finding_urgent"
            } else if event_id.starts_with("digest:") {
                rule.event_kind == "weekly_digest"
            } else {
                true
            }
        });
        if rules_set.len() != before {
            changed = true;
        }
        !rules_set.is_empty()
    });
    changed
}

fn parse_outbox_bytes(bytes: &[u8]) -> Result<Vec<OutboxEntry>, OrchestrateError> {
    let mut entries = Vec::new();
    for line in bytes.split(|&b| b == b'\n') {
        let trimmed = line.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_slice::<OutboxEntry>(trimmed) {
            Ok(entry) => entries.push(entry),
            // Any EOF-truncated line (including one cut inside a multi-byte UTF-8 character)
            // is a crash fragment wherever it sits (including a non-last fragment after a
            // subsequent append adds `\n`); every other parse error stays `outbox_corrupt`.
            Err(err) if err.is_eof() => {}
            Err(_) => {
                return Err(OrchestrateError::new(
                    "outbox_corrupt",
                    "outbox",
                    "outbox line is malformed",
                ));
            }
        }
    }
    Ok(entries)
}

enum SyntheticKind {
    FindingUrgent(String),
    WeeklyDigest(String),
}

struct FindingSummary {
    key: String,
    severity: String,
    kind: String,
    detector: String,
    summary: String,
    first_seen_at: String,
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal helper recording a rule ledger event for an inbox session"
)]
fn record_session_rule_ledger(
    state: &mut DurableState,
    event: &InboxEvent,
    rule: &AutomationRule,
    kind: EventKind,
    idem_prefix: &str,
    step_name: &str,
    outcome: &str,
    ts: &str,
    new_ledger_events: &mut Vec<SessionEvent>,
) {
    let Some(sess_id) = &event.session else {
        return;
    };
    let Some(sess) = state.sessions.get_mut(sess_id) else {
        return;
    };
    let seq = state.next_seq;
    state.next_seq += 1;
    let idem = format!("{idem_prefix}:{}:{}", event.id, rule.name);
    let p = if outcome == "fallback_fired" {
        json!({
            "rule": rule.name,
            "failed_effect": rule.effect_action,
            "fallback_action": step_name,
        })
    } else {
        json!({
            "rule": rule.name,
            "action": step_name,
            "event_id": event.id,
        })
    };
    let ev = SessionEvent {
        seq,
        session: sess_id.clone(),
        kind,
        idempotency_key: idem.clone(),
        step_name: step_name.to_owned(),
        outcome: outcome.to_owned(),
        payload_digest: payload_digest(&p),
        payload: p,
        at: ts.to_owned(),
    };
    // L3 affinity stays untouched across all rule effects.
    sess.ledger_seq = seq;
    sess.updated_at = ts.to_owned();
    state
        .idempotency_index
        .insert(idempotency_slot(sess_id, &idem), seq);
    new_ledger_events.push(ev);
}

/// Record a failed condition read as `evaluation_failed` (never `fallback_fired`), and only on
/// transition from healthy to failing so consecutive failing ticks do not grow `rule_runs`
/// (`/root/workspace/external/reference-docs/palantir/docs/foundry/automate/history.md:48`,
/// `/root/workspace/external/reference-docs/palantir/docs/foundry/automate/history.md:54-56`,
/// `/root/workspace/external/reference-docs/palantir/docs/foundry/automate/effects.md:30`).
fn record_condition_failure(
    state: &mut DurableState,
    event_kind: &str,
    err_event_id: &str,
    ts: &str,
    counters: &mut TickCounters,
) -> bool {
    let mut recorded = false;
    let rule_names: Vec<String> = state.rules.keys().cloned().collect();
    for rule_name in rule_names {
        let Some(rule) = state.rules.get(&rule_name).cloned() else {
            continue;
        };
        if rule.event_kind != event_kind
            || !rule_evaluates(state, &rule)
            || rule.effect_action != "notify:local"
        {
            continue;
        }
        let already_failing = state
            .failing_conditions
            .get(event_kind)
            .is_some_and(|s| s.contains(&rule.name));
        if already_failing {
            continue;
        }
        state
            .failing_conditions
            .entry(event_kind.to_owned())
            .or_default()
            .insert(rule.name.clone());
        recorded = true;
        let exec = RuleExecution {
            event_id: err_event_id.to_owned(),
            rule: rule.name.clone(),
            status: "evaluation_failed".to_owned(),
            action: rule.effect_action.clone(),
            at: ts.to_owned(),
            reason: None,
        };
        push_rule_run(state, exec.clone());
        counters.executions.push(exec);
    }
    recorded
}

fn format_outbox_text(event: &InboxEvent) -> String {
    match event.event_kind.as_str() {
        "finding_urgent" => {
            let raw_key = event
                .payload
                .get("finding")
                .and_then(Value::as_str)
                .or_else(|| event.id.strip_prefix("finding-urgent:"))
                .unwrap_or(&event.id);
            let hashed_key = finding_sha12(raw_key);
            let severity = sanitize_finding_severity(
                event
                    .payload
                    .get("severity")
                    .and_then(Value::as_str)
                    .unwrap_or("urgent"),
            );
            let kind = sanitize_finding_kind(
                event
                    .payload
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
            let detector = sanitize_detector(
                event
                    .payload
                    .get("detector")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
            // Never interpolate `finding.summary`.
            format!("[{severity}] {hashed_key} ({kind}/{detector})")
        }
        "weekly_digest" => {
            let week = event
                .payload
                .get("week")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let counts = &event.payload["counts"];
            let urgent = counts.get("urgent").and_then(Value::as_u64).unwrap_or(0);
            let act = counts.get("act").and_then(Value::as_u64).unwrap_or(0);
            let info = counts.get("info").and_then(Value::as_u64).unwrap_or(0);
            let oldest: Vec<String> = event
                .payload
                .get("oldest_act")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(finding_sha12)
                .collect();
            format!(
                "weekly digest {week}: urgent={urgent} act={act} info={info}; oldest_act=[{}]",
                oldest.join(", ")
            )
        }
        "check_host_switch" => {
            let host = event
                .payload
                .get("host")
                .and_then(Value::as_str)
                .unwrap_or("cloud");
            let reason = event
                .payload
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            format!("check_host_switch: host={host} reason={reason}")
        }
        "quota_weekly_low" => {
            let text = |key: &str| {
                event
                    .payload
                    .get(key)
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            };
            let pct = event
                .payload
                .get("remaining_pct")
                .and_then(Value::as_i64)
                .map_or_else(|| "unknown".to_owned(), |p| p.to_string());
            let account = normalize_quota_account_ingress(text("account"));
            format!(
                "quota_weekly_low: {} {account} {pct}% left, resets {}",
                text("runtime"),
                event
                    .payload
                    .get("resets_at")
                    .and_then(Value::as_str)
                    .unwrap_or("at an unknown time")
            )
        }
        "unit_stalled" => {
            let text = |key: &str| {
                event
                    .payload
                    .get(key)
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            };
            format!(
                "unit_stalled: {} state={} revision={} cause={}",
                text("unit"),
                text("state"),
                text("revision"),
                text("cause")
            )
        }
        _ => REDACTED_LEGACY_ENTRY.to_owned(),
    }
}

/// The first evaluating (Active or Muted) rule by name whose effect is `effect`: the one rule
/// that reads a level source (`specs/ap/orchestrate.md` R21, R22, R23). Muted rules evaluate and
/// record a muted audit outcome without executing external side-effects.
fn level_rule(state: &DurableState, effect: &str) -> Option<AutomationRule> {
    state
        .rules
        .values()
        .find(|r| rule_evaluates(state, r) && r.effect_action == effect)
        .cloned()
}

/// The cases the level reads of the enabled `deliver:run` and `unit:used` rules owe this tick
/// (`specs/ap/orchestrate.md` R21, R22), each an event never kept in the inbox with the rule that
/// acts on it, and whether the state changed. A read that answers forgets every mark of a case it
/// no longer lists; a read that fails records `evaluation_failed` once until one answers.
fn read_level_cases(
    sys: &mut impl System,
    store_dir: &Path,
    state: &mut DurableState,
    ts: &str,
    counters: &mut TickCounters,
) -> (Vec<(InboxEvent, String)>, bool) {
    let mut cases = Vec::new();
    let mut dirty = false;
    for (effect, prefix) in [
        (DELIVER_RUN, LEVEL_MERGE_PREFIX),
        (UNIT_USED, LEVEL_USE_PREFIX),
    ] {
        let Some(rule) = level_rule(state, effect) else {
            continue;
        };
        let read = if effect == DELIVER_RUN {
            read_merges_not_installed(sys, store_dir)
        } else {
            read_units_owing_check(sys, store_dir)
        };
        let kind = format!("level:{effect}");
        match read {
            Ok(found) => {
                if state.failing_conditions.remove(&kind).is_some() {
                    dirty = true;
                }
                let ids: BTreeSet<String> =
                    found.iter().map(|(k, _)| format!("{prefix}{k}")).collect();
                dirty |= retain_level_ids(state, prefix, &ids);
                for (key, payload) in found {
                    let event = InboxEvent {
                        id: format!("{prefix}{key}"),
                        event_kind: rule.event_kind.clone(),
                        session: None,
                        signal_kind: None,
                        payload,
                        emitted_at: ts.to_owned(),
                        emitted_epoch: 0,
                        processed: false,
                    };
                    cases.push((event, rule.name.clone()));
                }
            }
            Err(_) => dirty |= record_level_failure(state, &kind, &rule, ts, counters),
        }
    }
    (cases, dirty)
}

/// Whether the level rule `rule_name` acts on `event` this tick: it is not done with it, an
/// already-audited muted case or a merge already tracked in `deliver_ci_wait` is skipped so it
/// cannot starve later cases under `LEVEL_DECISIONS_MAX`, the rule's condition matches and its
/// cooldown has passed (a case in cooldown waits, recording nothing, since the next read lists it
/// again).
fn level_case_due(state: &DurableState, event: &InboxEvent, rule_name: &str, epoch: u64) -> bool {
    let Some(rule) = state.rules.get(rule_name) else {
        return false;
    };
    let mode = effective_rule_mode(state, rule).0;
    if mode == RuleMode::Muted
        && state
            .cooldown_skipped_events
            .get(&event.id)
            .is_some_and(|d| d.contains(rule_name))
    {
        return false;
    }
    if mode == RuleMode::Active
        && rule.effect_action == DELIVER_RUN
        && !event_is_p0_or_rollback(event)
        && state.deliver_ci_wait.as_ref().is_some_and(|w| {
            w.rule == rule_name && (w.event == event.id || w.coalesced.contains(&event.id))
        })
    {
        return false;
    }
    let done = state
        .event_rule_done
        .get(&event.id)
        .is_some_and(|d| d.contains(rule_name));
    let cooling = rule.last_fired_at.is_some_and(|last| {
        rule.cooldown_seconds > 0 && epoch < last.saturating_add(rule.cooldown_seconds)
    });
    !done && !cooling && rule.condition.matches(&event.payload)
}

/// Forgets the marks of the level cases of `prefix` a read no longer lists; true when one went.
fn retain_level_ids(state: &mut DurableState, prefix: &str, ids: &BTreeSet<String>) -> bool {
    let keep = |id: &String| !id.starts_with(prefix) || ids.contains(id);
    let before = state.event_rule_done.len()
        + state.effect_attempts.len()
        + state.effect_retries.len()
        + state.cooldown_skipped_events.len()
        + state.not_executed_events.len();
    state.event_rule_done.retain(|id, _| keep(id));
    state.effect_attempts.retain(|id, _| keep(id));
    state.effect_retries.retain(|id, _| keep(id));
    state.cooldown_skipped_events.retain(|id, _| keep(id));
    state.not_executed_events.retain(|id, _| keep(id));
    let after = state.event_rule_done.len()
        + state.effect_attempts.len()
        + state.effect_retries.len()
        + state.cooldown_skipped_events.len()
        + state.not_executed_events.len();
    before != after
}

/// Records `evaluation_failed` for the level rule `rule` once while its read (`kind`,
/// `level:<effect>`) fails; true when it recorded.
fn record_level_failure(
    state: &mut DurableState,
    kind: &str,
    rule: &AutomationRule,
    ts: &str,
    counters: &mut TickCounters,
) -> bool {
    if !state
        .failing_conditions
        .entry(kind.to_owned())
        .or_default()
        .insert(rule.name.clone())
    {
        return false;
    }
    let exec = RuleExecution {
        event_id: format!("store-refused:{kind}"),
        rule: rule.name.clone(),
        status: "evaluation_failed".to_owned(),
        action: rule.effect_action.clone(),
        at: ts.to_owned(),
        reason: None,
    };
    push_rule_run(state, exec.clone());
    counters.executions.push(exec);
    true
}

/// The merges landed and not installed (`specs/ap/orchestrate.md` R22): closed, outcome `landed`,
/// no `installed_at`; each its key and the payload `{merge, unit, merged_commit}`.
fn read_merges_not_installed(
    sys: &mut impl System,
    store_dir: &Path,
) -> Result<Vec<(String, Value)>, String> {
    let found = search_objects(
        sys,
        store_dir,
        "merge",
        json!({"all": [
            {"eq": ["status", "closed"]},
            {"eq": ["outcome", "landed"]},
            {"unresolved": "installed_at"}
        ]}),
        LEVEL_READ_MAX,
    )?;
    Ok(found
        .into_iter()
        .map(|(key, fields)| {
            let payload = json!({
                "merge": key,
                "unit": field_ref(&fields, "unit"),
                "merged_commit": field_str(&fields, "merged_commit"),
            });
            (key, payload)
        })
        .collect())
}

/// Exact predicate behind `read_units_owing_check` (reused by `owing_use` in `status`, SF-9).
fn is_typed_use_check(fields: &Map<String, Value>) -> bool {
    let use_text = field_str(fields, "use").unwrap_or_default();
    let notes = field_str(fields, "notes").unwrap_or_default();
    !use_text.starts_with("none:")
        && (use_check_command(&use_text).is_some() || use_check_command(&notes).is_some())
}

/// Computes deterministic per-rule health (`"ok" | "degraded" | "unknown"`, never `"idle"`).
/// Sorted by rule name; counts consecutive error outcomes since the newest healthy execution.
fn compute_rule_health(
    state: &DurableState,
    rule_runs: &BTreeMap<String, RuleRunSummary>,
) -> Vec<RuleHealth> {
    let mut out: Vec<RuleHealth> = state
        .rules
        .values()
        .map(|rule| {
            let level_key = format!("level:{}", rule.effect_action);
            let has_failing_condition = state
                .failing_conditions
                .get(&level_key)
                .is_some_and(|s| s.contains(&rule.name));
            let mut recent_error_count = usize::from(has_failing_condition);
            let mut last_evaluated_at: Option<String> = None;
            let mut seen_run = false;
            let mut hit_healthy = false;
            for exec in state.rule_runs.iter().rev() {
                if exec.rule != rule.name {
                    continue;
                }
                seen_run = true;
                if last_evaluated_at.is_none() {
                    last_evaluated_at = Some(exec.at.clone());
                }
                let is_err = matches!(
                    exec.status.as_str(),
                    "effect_failed" | "evaluation_failed" | "fallback_fired"
                );
                let is_healthy = exec.status == "fired";
                if is_err && !hit_healthy {
                    recent_error_count += 1;
                } else if is_healthy {
                    hit_healthy = true;
                }
            }
            let last_fired_at = rule_runs
                .get(&rule.name)
                .and_then(|s| s.last_fired_at.clone())
                .or_else(|| {
                    rule.last_fired_at
                        .map(|ep| stamp(UNIX_EPOCH + Duration::from_secs(ep)))
                });
            let (eff_mode, mode_conflict) = effective_rule_mode(state, rule);
            let status = if has_failing_condition || recent_error_count > 0 {
                "degraded"
            } else if eff_mode == RuleMode::Active && (seen_run || last_fired_at.is_some()) {
                "ok"
            } else {
                // Source events cannot be cleanly derived: always "unknown", NEVER "idle".
                "unknown"
            };
            RuleHealth {
                rule: rule.name.clone(),
                status: status.to_owned(),
                last_evaluated_at,
                last_fired_at,
                recent_error_count,
                effective_mode: Some(eff_mode),
                mode_conflict,
            }
        })
        .collect();
    out.sort_by(|a, b| a.rule.cmp(&b.rule));
    out
}

pub(crate) fn classify_owing_use_units(found: StoreObjects, cutoff: &str) -> OwingUseSummary {
    let truncated = found.len() >= LEVEL_READ_MAX;
    let cutoff_epoch = parse_utc_stamp(cutoff).or_else(|| {
        crate::check::parse_rfc3339_utc_secs(cutoff)
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map(|s| s as u64)
    });
    let mut typed = Vec::new();
    let mut manual = Vec::new();
    let mut manual_legacy = Vec::new();
    let mut manual_post = Vec::new();
    for (key, fields) in found {
        let use_text = field_str(&fields, "use").unwrap_or_default();
        if use_text.starts_with("none:") {
            continue;
        }
        if is_typed_use_check(&fields) {
            typed.push(key);
        } else {
            manual.push(key.clone());
            // Read `merged_at`, falling back to `ended_at` (never `done_at`), including when
            // `merged_at` is present but unparseable.
            // Missing or unparseable timestamps are never silently grandfathered (always actionable).
            let parsed_ts = field_str(&fields, "merged_at")
                .as_deref()
                .and_then(parse_utc_stamp)
                .or_else(|| {
                    field_str(&fields, "ended_at")
                        .as_deref()
                        .and_then(parse_utc_stamp)
                });
            let is_legacy = match (parsed_ts, cutoff_epoch) {
                (Some(ep), Some(cut)) => ep <= cut,
                _ => false,
            };
            if is_legacy {
                manual_legacy.push(key);
            } else {
                manual_post.push(key);
            }
        }
    }
    typed.sort();
    manual.sort();
    manual_legacy.sort();
    manual_post.sort();
    let typed_len = typed.len();
    let manual_len = manual.len();
    let manual_legacy_len = manual_legacy.len();
    let manual_post_len = manual_post.len();
    OwingUseSummary {
        total: typed_len + manual_len,
        typed_use_check_pending: typed_len,
        typed_use_check_units: typed,
        manual_use_text_owing: manual_len,
        manual_use_text_units: manual,
        manual_legacy_grandfathered: manual_legacy_len,
        manual_legacy_grandfathered_units: manual_legacy,
        manual_post_cutoff_owing: manual_post_len,
        manual_post_cutoff_units: manual_post,
        actionable_owing_use: typed_len + manual_post_len,
        legacy_manual_cutoff: cutoff.to_owned(),
        truncated,
    }
}

fn read_owing_use_summary(
    sys: &mut impl System,
    store_dir: &Path,
) -> Result<OwingUseSummary, String> {
    let policy = crate::work::policy(sys).ok().flatten();
    let cutoff = policy
        .as_ref()
        .and_then(|p| p.get("owing_use"))
        .and_then(|o| o.get("legacy_manual_cutoff"))
        .and_then(Value::as_str)
        .filter(|s| crate::check::parse_rfc3339_utc_secs(s).is_some())
        .unwrap_or(DEFAULT_LEGACY_MANUAL_CUTOFF);
    let found = search_objects(
        sys,
        store_dir,
        "unit",
        json!({"all": [
            {"in": ["state", ["merged", "done"]]},
            {"unresolved": "used_at"}
        ]}),
        LEVEL_READ_MAX,
    )?;
    Ok(classify_owing_use_units(found, cutoff))
}

/// The installed units owing a checked use (`specs/ap/orchestrate.md` R21): state `merged` or
/// `done`, no `used_at`, and a line `use_check:` in their `use` or `notes`; each its key and the
/// payload `{unit}`. A free-text use is a Lead's and is not listed.
fn read_units_owing_check(
    sys: &mut impl System,
    store_dir: &Path,
) -> Result<Vec<(String, Value)>, String> {
    let found = search_objects(
        sys,
        store_dir,
        "unit",
        json!({"all": [
            {"in": ["state", ["merged", "done"]]},
            {"unresolved": "used_at"}
        ]}),
        LEVEL_READ_MAX,
    )?;
    Ok(found
        .into_iter()
        .filter(|(_, fields)| is_typed_use_check(fields))
        .map(|(key, _)| {
            let payload = json!({ "unit": key });
            (key, payload)
        })
        .collect())
}

/// The objects of one search: each key with its head's fields.
type StoreObjects = Vec<(String, Map<String, Value>)>;

/// `ont search` of the `object_type` objects matching `where_clause` as role `dispatch`, every
/// page up to `max` objects: each object's key and its head's fields as the store gave them (read
/// with `field_str`, `field_ref`).
fn search_objects(
    sys: &mut impl System,
    store_dir: &Path,
    object_type: &str,
    where_clause: Value,
    max: usize,
) -> Result<StoreObjects, String> {
    let mut q = json!({"object_type": object_type, "where": where_clause, "limit": 100});
    let mut found = Vec::new();
    loop {
        let v = ont_dispatch_call(sys, store_dir, "search", &q)?;
        let r = &v["result"];
        if r["basis"]["qualified"] != true {
            return Err("store_answer_unqualified".to_owned());
        }
        let objects = r["objects"]
            .as_array()
            .ok_or_else(|| "store_answer_unreadable".to_owned())?;
        for o in objects {
            let key = o["id"]["native_key"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "store_answer_unreadable".to_owned())?;
            let fields = o["head"]["fields"]
                .as_object()
                .ok_or_else(|| "store_answer_unreadable".to_owned())?;
            found.push((key.to_owned(), fields.clone()));
        }
        if found.len() >= max {
            found.truncate(max);
            return Ok(found);
        }
        match &r["continuation"] {
            Value::Null => return Ok(found),
            c if c == &q["continuation"] => return Err("store_answer_unreadable".to_owned()),
            c => q["continuation"] = c.clone(),
        }
    }
}

/// The value of the field `name` as the store gave it: a bare value, or `{"kind":"value","value"}`
/// (another kind, such as unresolved, is none).
fn field_value<'a>(fields: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    let entry = fields.get(name)?;
    match entry.get("kind").and_then(Value::as_str) {
        Some("value") => entry.get("value"),
        Some(_) => None,
        None => match entry {
            Value::Null => None,
            Value::Object(o) if o.contains_key("value") => o.get("value"),
            other => Some(other),
        },
    }
}

/// The key a reference field names (`{"native_key": ..}`, or a bare key).
fn field_ref(fields: &Map<String, Value>, name: &str) -> Option<String> {
    let v = field_value(fields, name)?;
    v.get("native_key")
        .and_then(Value::as_str)
        .or_else(|| v.as_str())
        .map(str::to_owned)
}

/// The rows of `ont fn <name>` with `{"parameters": params}` as role `lead` (the role whose grant
/// holds `sql_wave_exceptions`), `store_busy` asked again up to five times.
fn ont_fn_rows(
    sys: &mut impl System,
    store_dir: &Path,
    name: &str,
    params: &Value,
) -> Result<Vec<Value>, String> {
    let body = json!({ "parameters": params });
    let mut tries = 0usize;
    loop {
        let reply = orchestrate_ont_call(
            sys,
            store_dir,
            &["fn", name],
            &body,
            30_000,
            Some(LEAD_START_ROLE),
        )
        .map_err(|f| f.code.to_owned())?;
        let v: Value = serde_json::from_slice(&reply.bytes)
            .map_err(|_| "store_answer_unreadable".to_owned())?;
        if v["code"] == "store_busy" && tries < 5 {
            tries += 1;
            sys.pause(Duration::from_millis(200));
            continue;
        }
        if v["status"] == "refused" || v["code"].is_string() || !reply.success {
            return Err(v["code"].as_str().unwrap_or("store_refused").to_owned());
        }
        if v["function"] != name {
            return Err("store_answer_unreadable".to_owned());
        }
        return v["answer"]
            .as_array()
            .cloned()
            .ok_or_else(|| "store_answer_unreadable".to_owned());
    }
}

/// The first 16 hex digits of the SHA-256 of `parts` joined by NUL bytes: a stable short name.
fn short_hash(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            h.update([0u8]);
        }
        h.update(p.as_bytes());
    }
    format!("{:x}", h.finalize())[..16].to_owned()
}

/// What `systemctl show` says of one unit: its `LoadState`, `ActiveState`, `Result` and
/// `ExecMainStatus`.
#[derive(Debug, Default)]
struct UnitShow {
    load: String,
    active: String,
    result: String,
    status: Option<i32>,
}

/// `systemctl show <service>` read for its states; the reason when it cannot be read.
fn systemd_show(sys: &mut impl System, service: &str) -> Result<UnitShow, String> {
    let words = args(&[
        "show",
        service,
        "--property=LoadState",
        "--property=ActiveState",
        "--property=Result",
        "--property=ExecMainStatus",
    ]);
    let reply = sys
        .call("systemctl", &words, &Value::Null, 30_000)
        .map_err(|f| format!("systemctl_{}", f.code))?;
    if !reply.success {
        return Err(format!("systemctl_exit_{}", reply.exit.unwrap_or(-1)));
    }
    let text = String::from_utf8_lossy(&reply.stdout).into_owned();
    let get = |key: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('='))
            .unwrap_or_default()
            .to_owned()
    };
    Ok(UnitShow {
        load: get("LoadState"),
        active: get("ActiveState"),
        result: get("Result"),
        status: get("ExecMainStatus").parse().ok(),
    })
}

/// The transient unit of the `command` use check `text` of `unit` (`specs/ap/orchestrate.md`
/// R21): `ap-use-check-<16 hex of SHA-256 of unit NUL text>.service`, the same on every tick.
pub fn use_check_service(unit: &str, text: &str) -> String {
    format!("ap-use-check-{}.service", short_hash(&[unit, text]))
}

/// Where a `command` use check stands this tick (`specs/ap/orchestrate.md` R21).
enum CommandCheck {
    /// Started this tick or still running: a later tick reads its end.
    Running,
    /// Exited 0; the unit stays loaded until `systemctl stop` after the use is recorded.
    Passed,
    /// Ended otherwise, with the reason; `true` when a later tick may try again.
    Failed(String, bool),
}

/// One step of a `command` use check in two phases (`specs/ap/orchestrate.md` R21): the tick that
/// finds no unit starts it with `systemd-run --no-block` and returns; a later tick reads its end
/// from `systemctl show`. The check's 300 seconds are its own, never the tick's 120.
fn command_check_step(sys: &mut impl System, service: &str, argv: &[String]) -> CommandCheck {
    let show = match systemd_show(sys, service) {
        Ok(s) => s,
        Err(reason) => return CommandCheck::Failed(reason, true),
    };
    match show.active.as_str() {
        "active" => return CommandCheck::Passed,
        "failed" => {
            let _ = sys.call(
                "systemctl",
                &args(&["reset-failed", service]),
                &Value::Null,
                30_000,
            );
            let reason = match show.result.as_str() {
                "timeout" => "use_check_timeout".to_owned(),
                "exit-code" => format!("use_check_exit_{}", show.status.unwrap_or(-1)),
                "signal" | "core-dump" => "use_check_killed".to_owned(),
                other => format!("use_check_{other}"),
            };
            return CommandCheck::Failed(reason, false);
        }
        "activating" | "deactivating" | "reloading" | "refreshing" => {
            return CommandCheck::Running;
        }
        _ => {}
    }
    if show.load != "not-found" {
        // Loaded and inactive: its start is still queued.
        return CommandCheck::Running;
    }
    match sys.call(
        "systemd-run",
        &use_check_unit_args(service, argv),
        &Value::Null,
        30_000,
    ) {
        Ok(r) if r.success => CommandCheck::Running,
        _ => CommandCheck::Failed("transient_unit_failed".to_owned(), true),
    }
}

/// Ends the transient unit of a passed `command` check; a failure is left to systemd.
fn end_check_service(sys: &mut impl System, service: &str) {
    let _ = sys.call("systemctl", &args(&["stop", service]), &Value::Null, 30_000);
}

/// One record of `lead:start` or of `question_due` (`specs/ap/orchestrate.md` R23).
fn lead_exec(
    rule: &str,
    event: &str,
    status: &str,
    action: &str,
    reason: &str,
    ts: &str,
) -> RuleExecution {
    RuleExecution {
        event_id: event.to_owned(),
        rule: rule.to_owned(),
        status: status.to_owned(),
        action: action.to_owned(),
        at: ts.to_owned(),
        reason: Some(reason.to_owned()),
    }
}

/// Keeps one record of `lead:start` (`lead_exec`) in `rule_runs` and the tick's executions; a
/// `fired` record also counts in the rule's statistics.
fn lead_record(state: &mut DurableState, counters: &mut TickCounters, exec: RuleExecution) {
    if exec.status == "fired" {
        counters.rules_fired += 1;
        let stats = state
            .rule_stats
            .entry(exec.rule.clone())
            .or_insert(RuleRunSummary {
                fired: 0,
                last_fired_at: None,
            });
        stats.fired += 1;
        stats.last_fired_at = Some(exec.at.clone());
    }
    push_rule_run(state, exec.clone());
    counters.executions.push(exec);
}

/// One action of `lead:start` as agent `ap-orchestrate` claiming role `lead` in `session`, with
/// request id `request_id`; the store's outcome or the failure's reason.
fn lead_apply(
    sys: &mut impl System,
    store_dir: &Path,
    session: &str,
    action: &str,
    request_id: &str,
    params: Value,
) -> Result<String, String> {
    let actor = crate::store::Actor {
        agent: "ap-orchestrate",
        session,
        role: LEAD_START_ROLE,
    };
    let body = crate::store::body(&actor, action, request_id.to_owned(), params);
    match store_effect_call(
        sys,
        store_dir,
        &["action", "apply", "--client", "ap"],
        &body,
    ) {
        Ok(v) => match v["result"]["outcome"].as_str() {
            Some(o @ ("applied" | "already_applied")) => Ok(o.to_owned()),
            _ => Err(format!("{action}:store_answer_unreadable")),
        },
        Err(EffectOutcome::Failed(code, _)) => Err(format!("{action}:{code}")),
        Err(_) => Err(format!("{action}:store_answer_unreadable")),
    }
}

/// The answer schema of the approve form's turn (`specs/ap/orchestrate.md` R23).
fn lead_answer_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "verdict": {"type": "string", "enum": ["approve", "reject"]},
            "reason": {"type": "string", "minLength": 1, "maxLength": 600}
        },
        "required": ["verdict", "reason"],
        "additionalProperties": false
    })
}

/// The most bytes of an approval packet the approve form reads (`specs/ap/orchestrate.md` R23).
pub const LEAD_PACKET_MAX_BYTES: u64 = 1 << 20;

/// The approval packet of `unit`'s `head` (`specs/ap/unit-run.md` R64), read as the approve form's
/// basis (`specs/ap/orchestrate.md` R23): `<units_dir>/<unit>/<head>.approval.md`, the unit's
/// directory and the file each taken without following a link, a regular file of at most
/// `LEAD_PACKET_MAX_BYTES`, whose SHA-256 is `digest`. Its path, or the reason no turn starts:
/// `packet_missing` (no such file, a link, not a regular file, unreadable or over the bound) or
/// `packet_digest_mismatch`.
fn lead_packet(units_dir: &Path, unit: &str, head: &str, digest: &str) -> Result<PathBuf, String> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt;
    let missing = || "packet_missing".to_owned();
    let word = |w: &str| {
        !w.is_empty()
            && !w.starts_with('.')
            && w.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    let head40 = head.len() == 40 && head.bytes().all(|b| b.is_ascii_hexdigit());
    if !word(unit) || !head40 || !units_dir.is_absolute() {
        return Err(missing());
    }
    let dir = units_dir.join(unit);
    match fs::symlink_metadata(&dir) {
        Ok(m) if m.is_dir() => {}
        _ => return Err(missing()),
    }
    let path = dir.join(format!("{head}.approval.md"));
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let file = options.open(&path).map_err(|_| missing())?;
    let regular = file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= LEAD_PACKET_MAX_BYTES);
    if !regular {
        return Err(missing());
    }
    let mut bytes = Vec::new();
    file.take(LEAD_PACKET_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| missing())?;
    if bytes.len() as u64 > LEAD_PACKET_MAX_BYTES {
        return Err(missing());
    }
    if !sha256_hex(&bytes).eq_ignore_ascii_case(digest.trim()) {
        return Err("packet_digest_mismatch".to_owned());
    }
    Ok(path)
}

/// The prompt of the approve form's turn: the unit's contract as the store holds it, its head, the
/// approval packet's absolute path and digest, the sections the verdict rests on, and the one
/// answer asked.
fn lead_approve_prompt(
    unit: &str,
    head: &str,
    digest: &str,
    packet: &Path,
    fields: &Value,
) -> String {
    let packet = packet.display();
    let mut out = format!(
        "You are the execution Lead of this wave, deciding one guarded head.\n\n\
         Unit: {unit}\nHead: {head}\nApproval packet: {packet}\n\
         Approval packet (sha256): {digest}\n\n\
         Read the approval packet at {packet} first; it is the basis of your verdict. Judge \
         whether the head of this unit may merge as its contract says, resting the verdict on \
         the packet's sections Diff, Checks and Owed Skips, and Verifier Report. Do not change \
         any file and do not run anything that writes. Answer with verdict approve or reject \
         and one reason of at most 600 bytes that names the section of the packet it rests on \
         (Diff, Checks and Owed Skips, or Verifier Report); a reject names what the amendment \
         must change.\n"
    );
    for name in [
        "class",
        "objective",
        "interface",
        "invariants",
        "acceptance",
        "not_built",
        "write_set",
        "repository",
        "branch",
    ] {
        let v = &fields[name];
        if v.is_null() {
            continue;
        }
        let text = match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        out.push_str(&format!("\n## {name}\n\n{}\n", text.trim_end()));
    }
    out
}

/// What the approve form's turn gave, read once it has ended: `None` while it runs.
fn lead_turn_answer(
    sys: &mut impl System,
    turn: &LeadTurn,
    epoch: u64,
) -> Option<Result<(String, String), String>> {
    let show = systemd_show(sys, &turn.service);
    let running = show.as_ref().is_ok_and(|s| {
        matches!(
            s.active.as_str(),
            "active" | "activating" | "deactivating" | "reloading" | "refreshing"
        )
    });
    let in_grace = epoch < turn.started.saturating_add(DELIVER_START_GRACE_SECONDS);
    let record = sys.read(&format!("{}.run.json", turn.out));
    let Ok(record) = record else {
        if running || in_grace {
            return None;
        }
        return Some(Err("turn_unrecorded".to_owned()));
    };
    let Ok(record) = serde_json::from_slice::<Value>(&record) else {
        return if running {
            None
        } else {
            Some(Err("turn_record_unreadable".to_owned()))
        };
    };
    let state = record["state"].as_str().unwrap_or("unreadable");
    // `ap run` keeps the record `running` from before the launch to its end (`specs/ap/run.md`
    // R11): the turn is followed while its unit runs, while `systemctl` cannot say, or within the
    // start grace; a record still `running` once the unit has ended is `turn_running`.
    if state == "running" && (running || show.is_err() || in_grace) {
        return None;
    }
    if state != "ok" {
        return Some(Err(format!("turn_{state}")));
    }
    let answer = sys
        .read(&turn.out)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let verdict = answer
        .as_ref()
        .and_then(|a| a["verdict"].as_str())
        .filter(|v| matches!(*v, "approve" | "reject"));
    let reason = answer
        .as_ref()
        .and_then(|a| a["reason"].as_str())
        .map(str::trim)
        .filter(|r| !r.is_empty());
    Some(match (verdict, reason) {
        (Some(v), Some(r)) => Ok((v.to_owned(), truncate_utf8(r, 600))),
        _ => Err("turn_answer_unreadable".to_owned()),
    })
}

/// Acts on the verdict of one approve turn (`specs/ap/orchestrate.md` R23): the decision, then
/// `approve_unit` with the head, or for a reject the repair route of `specs/ap/unit-run.md` (the
/// unit reopened, stopped and amended with the reason; never `reject_unit`). The reason of the
/// outcome.
fn lead_turn_act(
    sys: &mut impl System,
    store_dir: &Path,
    turn: &LeadTurn,
    verdict: &str,
    reason: &str,
) -> Result<String, String> {
    let rid = |step: &str| effect_request_id(&format!("{}-{step}", turn.rule), &turn.session);
    let approve = verdict == "approve";
    let decision = format!(
        "lead-{}-{}",
        turn.session.rsplit('-').next().unwrap_or("x"),
        verdict
    );
    lead_apply(
        sys,
        store_dir,
        &turn.session,
        "record_decision",
        &rid("decision"),
        json!({
            "decision": crate::host::id("decision", &decision),
            "wave": crate::host::id("wave", &turn.wave),
            "unit": crate::host::id("unit", &turn.unit),
            "kind": if approve { "approval_with_reason" } else { "repair_route" },
            "statement": truncate_utf8(
                &format!("{verdict} head {} of {}", turn.head, turn.unit),
                600,
            ),
            "reason": reason,
            "basis": truncate_utf8(&format!("approval packet {}", turn.digest), 300),
            "session": turn.session,
        }),
    )?;
    let unit = crate::host::id("unit", &turn.unit);
    if approve {
        lead_apply(
            sys,
            store_dir,
            &turn.session,
            "approve_unit",
            &rid("approve"),
            json!({"unit": unit, "head": turn.head, "reason": reason}),
        )?;
        return Ok("approved".to_owned());
    }
    // The repair route: the accepted unit goes back to running, then to stopped with the reason,
    // then is amended with it; the next run starts from the amendment (`unit-run.md`).
    lead_apply(
        sys,
        store_dir,
        &turn.session,
        "reopen_unit",
        &rid("reopen"),
        json!({"unit": unit, "cause": "lead_repair", "intent": crate::host::id("intent", &turn.intent)}),
    )?;
    lead_apply(
        sys,
        store_dir,
        &turn.session,
        "stop_unit",
        &rid("stop"),
        json!({"unit": unit, "cause": "lead_repair", "detail": truncate_utf8(reason, 1000)}),
    )?;
    let fields = match store_get_fields(sys, store_dir, "unit", &turn.unit) {
        Ok(Some(f)) => f,
        Ok(None) => return Err("amend_unit:unknown_unit".to_owned()),
        Err(EffectOutcome::Failed(code, _)) => return Err(format!("amend_unit:{code}")),
        Err(_) => return Err("amend_unit:store_answer_unreadable".to_owned()),
    };
    let old = fields["notes"].as_str().unwrap_or_default();
    let notes = truncate_utf8(
        &format!(
            "{}Lead repair: {reason}",
            if old.is_empty() {
                String::new()
            } else {
                format!("{}\n", old.trim_end())
            }
        ),
        3000,
    );
    let digest = crate::unit::render::page_digest(&turn.unit, &fields);
    lead_apply(
        sys,
        store_dir,
        &turn.session,
        "amend_unit",
        &rid("amend"),
        json!({"unit": unit, "notes": notes, "page_digest": digest}),
    )?;
    Ok("repair_route".to_owned())
}

/// How far ahead of the clock the release's `lease_until` is set: `take_wave` admits only a lease
/// ahead of the store's own clock, a whole-second stamp read when the store applies it.
pub const LEAD_RELEASE_SECONDS: u64 = 5;

/// Ends the wave lease the approve form took (`specs/ap/orchestrate.md` R23): `lease_until` a few
/// seconds past the clock read now, at the call, not the tick's start, which the store calls of the
/// tick may have left behind (`take_wave` needs a lease ahead of the store's clock).
fn lead_lease_end(
    sys: &mut impl System,
    store_dir: &Path,
    rule: &AutomationRule,
    turn: &LeadTurn,
    now: SystemTime,
) -> Result<String, String> {
    let clock = SystemTime::now().max(now);
    lead_apply(
        sys,
        store_dir,
        &turn.session,
        "take_wave",
        &effect_request_id(&format!("{}-release", rule.name), &turn.session),
        json!({
            "wave": crate::host::id("wave", &turn.wave),
            "intent": crate::host::id("intent", &turn.intent),
            "session": turn.session,
            "lease_until": stamp(clock + Duration::from_secs(LEAD_RELEASE_SECONDS)),
            "by": crate::host::id("request", rule.request.as_deref().unwrap_or_default()),
        }),
    )
}

/// One row of `sql_wave_exceptions`.
#[derive(Debug, Clone)]
struct WaveRow {
    wave: String,
    kind: String,
    subject: String,
    detail: String,
}

/// The `lead:start` effect and `question_due` of one tick (`specs/ap/orchestrate.md` R23); true
/// when the state changed. It follows the approve turns in flight, then, with the rule enabled,
/// reads `sql_wave_exceptions` for every wave not done or blocked, stages one `notify:local` line
/// per due question and `due_at`, and starts at most one Lead per wave whose lease is not ahead.
#[allow(
    clippy::too_many_arguments,
    reason = "internal tick step: the host, the store, the state, the clock, the outbox floor and the counters"
)]
fn lead_step(
    sys: &mut impl System,
    store_dir: &Path,
    state_dir: &Path,
    state: &mut DurableState,
    now: SystemTime,
    ts: &str,
    epoch: u64,
    file_max_outbox_seq: u64,
    counters: &mut TickCounters,
) -> bool {
    let mut dirty = false;
    // 1. The approve turns in flight: read each that ended, act on its verdict, end the lease.
    let turn_waves: Vec<String> = state.lead_turns.keys().cloned().collect();
    for wave in turn_waves {
        let Some(turn) = state.lead_turns.get(&wave).cloned() else {
            continue;
        };
        let Some(answer) = lead_turn_answer(sys, &turn, epoch) else {
            continue;
        };
        let rule = state.rules.get(&turn.rule).cloned();
        let event = format!("lead-turn:{}", turn.case);
        let acted = answer
            .and_then(|(verdict, reason)| lead_turn_act(sys, store_dir, &turn, &verdict, &reason));
        let (status, reason) = match &acted {
            Ok(r) => ("fired", r.clone()),
            Err(r) => ("effect_failed", r.clone()),
        };
        lead_record(
            state,
            counters,
            lead_exec(&turn.rule, &event, status, LEAD_START, &reason, ts),
        );
        if let Some(rule) = rule
            && rule.request.is_some()
            && let Err(r) = lead_lease_end(sys, store_dir, &rule, &turn, now)
        {
            let reason = format!("lease_not_ended:{r}");
            let exec = lead_exec(&turn.rule, &event, "effect_failed", LEAD_START, &reason, ts);
            lead_record(state, counters, exec);
        }
        state.lead_turns.remove(&wave);
        dirty = true;
    }
    // 2. The reads, with the rule Active or Muted.
    let Some(rule) = level_rule(state, LEAD_START) else {
        return dirty;
    };
    let is_muted = effective_rule_mode(state, &rule).0 == RuleMode::Muted;
    let before = state.lead_busy.len();
    state.lead_busy.retain(|_, until| *until > epoch);
    dirty |= state.lead_busy.len() != before;
    let kind = format!("level:{LEAD_START}");
    let waves = match search_objects(
        sys,
        store_dir,
        "wave",
        json!({"in": ["state", ["planned", "running"]]}),
        LEVEL_READ_MAX,
    ) {
        Ok(w) => w,
        Err(_) => return dirty | record_level_failure(state, &kind, &rule, ts, counters),
    };
    // Collect post-merge `deliver_terminal` inbox events (`MF-05`).
    let terminal_wave_events: Vec<(String, Option<String>)> = state
        .inbox
        .iter()
        .filter(|e| !e.processed && e.event_kind == DELIVER_TERMINAL)
        .map(|e| {
            let scope_wave = e
                .payload
                .get("wave")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            (e.id.clone(), scope_wave)
        })
        .collect();
    let mut yielded_sessions: BTreeSet<String> = BTreeSet::new();
    // Seed from DurableState.sessions (only non-terminal waiting/stale sessions, zero extra store calls).
    for (sess_key, sess) in &state.sessions {
        let updated_ts = parse_utc_stamp(&sess.updated_at);
        let is_waiting = sess.state == SessionState::WaitingSignal;
        let is_active = matches!(sess.state, SessionState::Queued | SessionState::Running);
        let is_stale = is_active
            && updated_ts.is_some_and(|u| epoch.saturating_sub(u) > SESSION_STALE_YIELD_SECONDS);
        if is_waiting || is_stale {
            yielded_sessions.insert(sess_key.clone());
        }
    }
    let any_external_session = waves.iter().any(|(_, fields)| {
        field_str(fields, "lead_session").is_some_and(|s| !state.sessions.contains_key(&s))
    });
    if (any_external_session || !terminal_wave_events.is_empty())
        && let Ok(agent_sessions) = search_objects(sys, store_dir, "agent_session", json!({}), 200)
    {
        for (sess_key, sfields) in agent_sessions {
            let sstate = field_str(&sfields, "state").unwrap_or_default();
            // Ignore terminal sessions (completed/failed/closed/cancelled) so history never yields a live lease.
            if !matches!(
                sstate.as_str(),
                "waiting_signal" | "queued" | "running" | "idle" | "waiting"
            ) {
                continue;
            }
            let updated_ts = field_str(&sfields, "updated_at").and_then(|s| parse_utc_stamp(&s));
            let is_waiting = sstate == "waiting_signal";
            let is_stale =
                updated_ts.is_some_and(|u| epoch.saturating_sub(u) > SESSION_STALE_YIELD_SECONDS);
            if is_waiting || is_stale {
                yielded_sessions.insert(sess_key.clone());
            }
        }
    }
    let mut rows: Vec<WaveRow> = Vec::new();
    let mut lease_ahead: BTreeSet<String> = BTreeSet::new();
    let mut stale_or_waiting_waves: BTreeSet<String> = BTreeSet::new();
    let mut intents: BTreeMap<String, String> = BTreeMap::new();
    let mut shadow_reported = crate::apollo_solver::ReportedState::collect_local(
        epoch,
        ts.to_owned(),
        Path::new(crate::apollo_solver::DEFAULT_SCHEMA_FREEZE_PATH),
    );
    shadow_reported.paused_rules = state.paused_rules.keys().cloned().collect();
    let mut live_wave_keys: BTreeSet<String> = BTreeSet::new();
    for (wave, fields) in &waves {
        live_wave_keys.insert(wave.clone());
        let lease = field_str(fields, "lead_lease_until").and_then(|s| parse_utc_stamp(&s));
        let holder_session = field_str(fields, "lead_session").unwrap_or_default();
        // Only the wave's CURRENT lead_session may yield its lease (never unrelated historical sessions).
        let holder_yielded =
            !holder_session.is_empty() && yielded_sessions.contains(&holder_session);
        if holder_yielded {
            stale_or_waiting_waves.insert(wave.clone());
        }
        if lease.is_some_and(|until| until > epoch) && !holder_yielded {
            lease_ahead.insert(wave.clone());
            let repo = field_str(fields, "repository")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "park-kyungchan/lifecycle-platform".to_owned());
            let pkey = crate::apollo_solver::PartitionKey::from_write_set(&repo, &[]).as_str();
            shadow_reported
                .active_leases
                .insert(format!("{pkey}#{wave}"), wave.clone());
        }
        if let Some(intent) = field_ref(fields, "intent") {
            intents.insert(wave.clone(), intent);
        }
        match ont_fn_rows(
            sys,
            store_dir,
            "sql_wave_exceptions",
            &json!({ "wave": wave }),
        ) {
            Ok(found) => rows.extend(found.iter().filter_map(|r| {
                Some(WaveRow {
                    wave: wave.clone(),
                    kind: r["kind"].as_str()?.to_owned(),
                    subject: r["subject"].as_str()?.to_owned(),
                    detail: r["detail"].as_str().unwrap_or_default().to_owned(),
                })
            })),
            Err(_) => return dirty | record_level_failure(state, &kind, &rule, ts, counters),
        }
    }
    // Prune closed waves from last_shadow_digests to prevent unbounded growth.
    let before_digests = state.last_shadow_digests.len();
    state
        .last_shadow_digests
        .retain(|k, _| live_wave_keys.contains(k));
    dirty |= state.last_shadow_digests.len() != before_digests;
    // Evaluate Apollo 5-Constraint Solver in shadow mode for active waves, writing deduplicated
    // entries strictly to `<state-dir>/plans-shadow.jsonl` (NEVER PG17 `orchestration_plan`).
    if !is_muted {
        let manual_pause = state
            .paused_rules
            .values()
            .find(|p| p.manual)
            .map(|p| format!("{}:{}", p.rule, p.reason));
        let auto_pause = state
            .paused_rules
            .values()
            .find(|p| !p.manual)
            .map(|p| format!("{}:{}", p.rule, p.reason));
        for (wave, fields) in &waves {
            let repo = field_str(fields, "repository")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "park-kyungchan/lifecycle-platform".to_owned());
            let cand = crate::apollo_solver::WavePlanCandidate {
                wave: wave.clone(),
                repository: repo,
                write_set: Vec::new(),
                action: Default::default(),
                prefers_pc: true,
                requires_owner_word: false,
                owner_word_granted: false,
                manual_suppression: manual_pause.clone(),
                auto_suppression: auto_pause.clone(),
                dependencies_installed: Vec::new(),
                required_dependencies: Vec::new(),
            };
            let plan = crate::apollo_solver::OrchestrateConstraintSolver::evaluate_wave(
                &cand,
                &shadow_reported,
            );
            if append_shadow_plan(state_dir, state, &plan, ts) {
                dirty = true;
            }
        }
    }
    if !terminal_wave_events.is_empty() {
        for (wave, _) in &waves {
            for (ev_id, scope_wave) in &terminal_wave_events {
                if let Some(target) = scope_wave.as_deref()
                    && target != wave
                {
                    continue;
                }
                if !rows
                    .iter()
                    .any(|r| r.wave == *wave && r.kind == DELIVER_TERMINAL && r.subject == *ev_id)
                {
                    rows.push(WaveRow {
                        wave: wave.clone(),
                        kind: DELIVER_TERMINAL.to_owned(),
                        subject: ev_id.clone(),
                        detail: "post_merge_deliver_terminal".to_owned(),
                    });
                }
            }
        }
    }
    if state.failing_conditions.remove(&kind).is_some() {
        dirty = true;
    }
    // 3. `question_due`: one line per question and `due_at`; the question is not changed.
    let mut due_seen: BTreeSet<String> = BTreeSet::new();
    let mut active_muted_events: BTreeSet<String> = BTreeSet::new();
    for row in rows.iter().filter(|r| r.kind == "question_due") {
        let mark = format!("{}|{}", row.subject, row.detail);
        due_seen.insert(mark.clone());
        let event = format!("question-due:{}", row.subject);
        if is_muted {
            active_muted_events.insert(event.clone());
            let already_recorded = state
                .cooldown_skipped_events
                .get(&event)
                .is_some_and(|rules| rules.contains(&rule.name));
            if !already_recorded {
                state
                    .cooldown_skipped_events
                    .entry(event.clone())
                    .or_default()
                    .insert(rule.name.clone());
                let exec = lead_exec(
                    &rule.name,
                    &event,
                    "muted",
                    "notify:local",
                    "rule_muted",
                    ts,
                );
                lead_record(state, counters, exec);
                dirty = true;
            }
            continue;
        }
        if state.question_notified.contains(&mark)
            || state.outbox_pending.len() >= OUTBOX_PENDING_LIMIT
        {
            continue;
        }
        stage_outbox_entry(
            state,
            file_max_outbox_seq,
            ts,
            &rule.name,
            &event,
            format!(
                "question_due: {} wave={} due_at={}",
                row.subject, row.wave, row.detail
            ),
        );
        let exec = lead_exec(
            &rule.name,
            &event,
            "fired",
            "notify:local",
            "question_due",
            ts,
        );
        lead_record(state, counters, exec);
        state.question_notified.insert(mark);
        dirty = true;
    }
    let before = state.question_notified.len();
    state.question_notified.retain(|m| due_seen.contains(m));
    dirty |= state.question_notified.len() != before;
    // 4. The cases a Lead is started for: approve rows first, one start per wave per tick.
    let mut cases: Vec<&WaveRow> = rows.iter().filter(|r| r.kind != "question_due").collect();
    cases.sort_by_key(|r| {
        (
            r.kind != "approve",
            r.wave.clone(),
            r.kind.clone(),
            r.subject.clone(),
        )
    });
    if is_muted {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for row in cases {
            let case = format!("{}|{}|{}", row.wave, row.kind, row.subject);
            seen.insert(case.clone());
            let event = format!("lead-case:{case}");
            active_muted_events.insert(event.clone());
            let already_recorded = state
                .cooldown_skipped_events
                .get(&event)
                .is_some_and(|rules| rules.contains(&rule.name));
            if !already_recorded {
                state
                    .cooldown_skipped_events
                    .entry(event.clone())
                    .or_default()
                    .insert(rule.name.clone());
                lead_record(
                    state,
                    counters,
                    lead_exec(&rule.name, &event, "muted", LEAD_START, "rule_muted", ts),
                );
                dirty = true;
            }
        }
        let mut pruned_skipped = false;
        state.cooldown_skipped_events.retain(|ev_id, rules| {
            let is_lead_ev = ev_id.starts_with("question-due:") || ev_id.starts_with("lead-case:");
            if is_lead_ev && !active_muted_events.contains(ev_id) && rules.remove(&rule.name) {
                pruned_skipped = true;
                return !rules.is_empty();
            }
            true
        });
        dirty |= pruned_skipped;
        let before_cases = state.lead_cases.len();
        state
            .lead_cases
            .retain(|k, _| seen.contains(k) || state.lead_turns.values().any(|t| t.case == *k));
        dirty |= state.lead_cases.len() != before_cases;
        return dirty;
    }
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut started_waves: BTreeSet<String> = BTreeSet::new();
    for row in cases {
        let case = format!("{}|{}|{}", row.wave, row.kind, row.subject);
        seen.insert(case.clone());
        let entry = state.lead_cases.entry(case.clone()).or_insert_with(|| {
            dirty = true;
            LeadCase {
                first_seen: epoch,
                starts: 0,
                last_start: 0,
                asked: false,
            }
        });
        let c = entry.clone();
        // MF-05: bypass 600s LEAD_HOLDBACK_SECONDS on urgent post-merge/CI wakeup events when
        // the wave's session is waiting_signal or stale >5m.
        let is_urgent_wakeup = matches!(
            row.kind.as_str(),
            DELIVER_TERMINAL | "ci_failed" | "unit_merged"
        ) && stale_or_waiting_waves.contains(&row.wave);
        let holdback_ok =
            is_urgent_wakeup || epoch >= c.first_seen.saturating_add(LEAD_HOLDBACK_SECONDS);
        // Only bypass holdback on the initial urgent wakeup (c.starts == 0); keep cooldown on retries
        // so persistent faults never cause a retry storm.
        let retry_ok = c.starts == 0 || epoch >= c.last_start.saturating_add(LEAD_HOLDBACK_SECONDS);
        if c.asked
            || lease_ahead.contains(&row.wave)
            || state.lead_turns.contains_key(&row.wave)
            || state.lead_busy.contains_key(&row.wave)
            || started_waves.contains(&row.wave)
            || !holdback_ok
            || !retry_ok
        {
            continue;
        }
        started_waves.insert(row.wave.clone());
        let event = format!("lead-case:{case}");
        let Some(intent) = intents.get(&row.wave).cloned() else {
            lead_record(
                state,
                counters,
                lead_exec(
                    &rule.name,
                    &event,
                    "skipped",
                    LEAD_START,
                    "wave_without_intent",
                    ts,
                ),
            );
            dirty = true;
            continue;
        };
        if c.starts >= LEAD_STARTS_MAX {
            let reason = match lead_ask_and_block(sys, store_dir, &rule, row, &intent, &case) {
                Ok(()) => "starts_exhausted_asked".to_owned(),
                Err(r) => r,
            };
            let ok = reason == "starts_exhausted_asked";
            if ok && let Some(e) = state.lead_cases.get_mut(&case) {
                e.asked = true;
            }
            let status = if ok { "skipped" } else { "effect_failed" };
            lead_record(
                state,
                counters,
                lead_exec(&rule.name, &event, status, LEAD_START, &reason, ts),
            );
            dirty = true;
            continue;
        }
        if let Some(e) = state.lead_cases.get_mut(&case) {
            e.starts = e.starts.saturating_add(1);
            e.last_start = epoch;
        }
        dirty = true;
        let started = if row.kind == "approve" {
            lead_start_approve(
                sys, store_dir, state_dir, &rule, row, &intent, &case, now, epoch,
            )
            .map(|turn| {
                state.lead_turns.insert(row.wave.clone(), turn);
                "approve_turn_started".to_owned()
            })
        } else {
            lead_start_exception(sys, store_dir, row).map(|()| {
                state.lead_busy.insert(
                    row.wave.clone(),
                    epoch.saturating_add(LEAD_EXCEPTION_MINUTES * 60),
                );
                "exception_lead_started".to_owned()
            })
        };
        let (status, reason) = match started {
            Ok(r) => ("fired", r),
            Err(r) => ("effect_failed", r),
        };
        lead_record(
            state,
            counters,
            lead_exec(&rule.name, &event, status, LEAD_START, &reason, ts),
        );
        if status == "fired"
            && let Some(r_mut) = state.rules.get_mut(&rule.name)
        {
            r_mut.last_fired_at = Some(epoch);
        }
    }
    let before = state.lead_cases.len();
    state.lead_cases.retain(|k, _| seen.contains(k));
    dirty |= state.lead_cases.len() != before;
    dirty
}

/// The third case of one subject (`specs/ap/orchestrate.md` R23): one question to `design_lead`,
/// then `block_wave`.
fn lead_ask_and_block(
    sys: &mut impl System,
    store_dir: &Path,
    rule: &AutomationRule,
    row: &WaveRow,
    intent: &str,
    case: &str,
) -> Result<(), String> {
    let question = format!("lead-start-{}", short_hash(&[case]));
    let text = truncate_utf8(
        &format!(
            "Wave {} still owes its Lead {} for {} ({}) after {LEAD_STARTS_MAX} Lead starts; the wave is blocked until a design Lead decides.",
            row.wave, row.kind, row.subject, row.detail
        ),
        1200,
    );
    lead_apply(
        sys,
        store_dir,
        &rule.name,
        "ask_question",
        &effect_request_id(&format!("{}-ask", rule.name), &question),
        json!({
            "question": crate::host::id("question", &question),
            "intent": crate::host::id("intent", intent),
            "wave": crate::host::id("wave", &row.wave),
            "from": "ap-orchestrate",
            "to": "design_lead",
            "class": "decision",
            "text": text,
        }),
    )?;
    lead_apply(
        sys,
        store_dir,
        &rule.name,
        "block_wave",
        &effect_request_id(&format!("{}-block", rule.name), &question),
        json!({
            "wave": crate::host::id("wave", &row.wave),
            "reason": truncate_utf8(
                &format!("lead_starts_exhausted: {} {}; question {question}", row.kind, row.subject),
                600,
            ),
        }),
    )
    .map(|_| ())
}

/// The model of the Lead: the first pair of `scheduling.lead_preference` on `cli` (any CLI when
/// `cli` is none), as `(cli, model)`.
fn lead_preference(
    sys: &impl System,
    cli: Option<&str>,
) -> Result<(Value, String, String), String> {
    let policy = crate::lead::policy(sys, None).map_err(|f| f.code.to_owned())?;
    let pairs = crate::policy::scheduling(&policy)
        .map_err(|f| f.code.to_owned())?
        .unwrap_or_default();
    let (c, m) = pairs
        .into_iter()
        .find(|(c, _)| cli.is_none_or(|want| c == want))
        .ok_or_else(|| "no_lead_preference".to_owned())?;
    Ok((policy, c, m))
}

/// The approve form (`specs/ap/orchestrate.md` R23): the wave taken by the rule's request, then one
/// `ap run` turn over the packet in a transient systemd unit, which a later tick reads.
#[allow(
    clippy::too_many_arguments,
    reason = "internal start of one turn: the host, the store, the state dir, the rule, the case and the clock"
)]
fn lead_start_approve(
    sys: &mut impl System,
    store_dir: &Path,
    state_dir: &Path,
    rule: &AutomationRule,
    row: &WaveRow,
    intent: &str,
    case: &str,
    now: SystemTime,
    epoch: u64,
) -> Result<LeadTurn, String> {
    let unit = row.subject.clone();
    let digest = row.detail.clone();
    let fields = match store_get_fields(sys, store_dir, "unit", &unit) {
        Ok(Some(f)) => f,
        Ok(None) => return Err("unknown_unit".to_owned()),
        Err(EffectOutcome::Failed(code, _)) => return Err(code),
        Err(_) => return Err("store_answer_unreadable".to_owned()),
    };
    let head = fields["head"]
        .as_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "unit_without_head".to_owned())?
        .to_owned();
    let (policy, _, model) = lead_preference(sys, Some("claude"))?;
    // The packet is the basis: a packet missing or not the one the store recorded starts no turn.
    let (units_dir, _) = crate::unit::drive::units(&policy).map_err(|f| f.code.to_owned())?;
    let packet = lead_packet(Path::new(&units_dir), &unit, &head, &digest)?;
    let packet_dir = packet
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "packet_missing".to_owned())?;
    let keys = [
        "claude/reviewer".to_owned(),
        format!("claude/{model}"),
        "claude".to_owned(),
    ];
    let accounts = keys
        .iter()
        .find_map(|k| policy["accounts"].get(k.as_str()))
        .and_then(Value::as_array)
        .ok_or_else(|| "account_not_mapped".to_owned())?;
    let accounts: Vec<&str> = accounts.iter().filter_map(Value::as_str).take(5).collect();
    let Some((account, next_accounts)) = accounts.split_first() else {
        return Err("account_not_mapped".to_owned());
    };
    let id = short_hash(&[case, &head, &digest, &epoch.to_string()]);
    let session = format!("ap-orchestrate-lead-{id}");
    let service = format!("ap-lead-turn-{id}.service");
    let dir = state_dir.join("lead").join(&id);
    let out = dir.join("answer.json");
    let prompt_path = dir.join("prompt.md");
    let schema_path = dir.join("schema.json");
    let request_path = dir.join("request.json");
    let mut request = json!({
        "role": "reviewer",
        "runtime": "claude",
        "account": account,
        "model": model,
        "effort": "high",
        "permission_mode": "dontAsk",
        "timeout_seconds": LEAD_TURN_SECONDS,
        "cwd": packet_dir.to_string_lossy(),
        "prompt": prompt_path.to_string_lossy(),
        "out": out.to_string_lossy(),
        "answer_schema": schema_path.to_string_lossy(),
    });
    if !next_accounts.is_empty() {
        request["next_accounts"] = json!(next_accounts);
    }
    let schema = serde_json::to_vec_pretty(&lead_answer_schema()).unwrap_or_default();
    let prompt = lead_approve_prompt(&unit, &head, &digest, &packet, &fields);
    fs::create_dir_all(&dir)
        .and_then(|()| fs::write(&prompt_path, prompt))
        .and_then(|()| fs::write(&schema_path, schema))
        .and_then(|()| {
            fs::write(
                &request_path,
                serde_json::to_vec_pretty(&request).unwrap_or_default(),
            )
        })
        .map_err(|_| "turn_files_unwritable".to_owned())?;
    let turn = LeadTurn {
        rule: rule.name.clone(),
        case: case.to_owned(),
        wave: row.wave.clone(),
        intent: intent.to_owned(),
        unit,
        head,
        digest,
        session: session.clone(),
        service: service.clone(),
        out: out.to_string_lossy().into_owned(),
        started: epoch,
    };
    lead_apply(
        sys,
        store_dir,
        &session,
        "take_wave",
        &effect_request_id(&format!("{}-take", rule.name), &session),
        json!({
            "wave": crate::host::id("wave", &row.wave),
            "intent": crate::host::id("intent", intent),
            "session": session,
            "lease_until": stamp(now + Duration::from_secs(LEAD_LEASE_SECONDS)),
            "by": crate::host::id("request", rule.request.as_deref().unwrap_or_default()),
        }),
    )?;
    let input = format!("StandardInput=file:{}", request_path.to_string_lossy());
    let runtime = format!("RuntimeMaxSec={LEAD_LEASE_SECONDS}");
    let mut words = args(&[
        "--unit",
        &service,
        "--no-block",
        "--quiet",
        "--collect",
        "--expand-environment=no",
        "-p",
        &input,
        "-p",
        &runtime,
    ]);
    // The turn's environment as `ap work` passes a run's (`HOME`, `PATH` and the kept names): a
    // transient unit inherits none of the tick's.
    for (k, v) in sys.environment() {
        if crate::run::KEEP.contains(&k.as_str()) || (k == "AP_POLICY_FILE" && !v.is_empty()) {
            words.push("--setenv".to_owned());
            words.push(format!("{k}={v}"));
        }
    }
    words.extend(args(&["--", AP_PROGRAM, "run"]));
    match sys.call("systemd-run", &words, &Value::Null, 30_000) {
        Ok(r) if r.success => Ok(turn),
        _ => {
            let _ = lead_lease_end(sys, store_dir, rule, &turn, now);
            Err("transient_unit_failed".to_owned())
        }
    }
}

/// The exception form (`specs/ap/orchestrate.md` R23): `ap lead start --role exception_lead` with
/// the model of `scheduling.lead_preference`, bounded to 60 minutes.
fn lead_start_exception(
    sys: &mut impl System,
    store_dir: &Path,
    row: &WaveRow,
) -> Result<(), String> {
    let (_, cli, model) = lead_preference(sys, None)?;
    let store_str = store_dir.to_string_lossy();
    let minutes = LEAD_EXCEPTION_MINUTES.to_string();
    let words = args(&[
        "lead",
        "start",
        "--cli",
        &cli,
        "--model",
        &model,
        "--wave",
        &row.wave,
        "--role",
        "exception_lead",
        "--minutes",
        &minutes,
        "--store",
        store_str.as_ref(),
    ]);
    match sys.call(AP_PROGRAM, &words, &Value::Null, 90_000) {
        Ok(r) if r.success => Ok(()),
        Ok(r) => {
            let code = serde_json::from_slice::<Value>(&r.bytes)
                .ok()
                .and_then(|v| v["code"].as_str().map(str::to_owned));
            Err(format!(
                "lead_start_{}",
                code.unwrap_or_else(|| format!("exit_{}", r.exit.unwrap_or(-1)))
            ))
        }
        Err(f) => Err(format!("lead_start_{}", f.code)),
    }
}

/// Calls `ont` directly when running as root (or without a door service socket), or routes
/// transparently over `/run/ap-door/door.sock` (`AP_DOOR_SERVICE`) when running as non-root
/// `ap-rule` (`specs/ap/door.md` R11).
fn orchestrate_ont_call(
    sys: &mut impl System,
    store_dir: &Path,
    command: &[&str],
    body: &Value,
    ms: u64,
    role_override: Option<&str>,
) -> Result<crate::host::Reply, crate::host::Failure> {
    let store_str = store_dir.to_string_lossy();
    let Some(sock) = crate::store::service_socket(sys) else {
        let mut cmd_args = args(command);
        cmd_args.extend(args(&["--sql-store", store_str.as_ref()]));
        return match role_override {
            Some(role) => sys.call_env("ont", &cmd_args, body, ms, &[("ONT_ROLE", role)]),
            None => sys.call("ont", &cmd_args, body, ms),
        };
    };
    let mut req = match command {
        [op @ ("get" | "search" | "aggregate" | "log" | "describe" | "render")] => {
            json!({ "door": 1, "verb": "read", "op": op, "input": body })
        }
        ["action", op @ ("validate" | "apply"), ..] => {
            json!({ "door": 1, "verb": "action", "op": op, "input": body })
        }
        ["fn", name] => {
            json!({ "door": 1, "verb": "fn", "name": name, "input": body })
        }
        _ => {
            return Err(crate::host::fail(
                "not_admitted",
                "verb",
                json!(command.first().copied().unwrap_or("")),
            ));
        }
    };
    let env = sys.environment();
    let env_role = env
        .iter()
        .find_map(|(k, v)| (k == "ONT_ROLE" && !v.is_empty()).then(|| v.clone()));
    // Under the door service, `ap-rule` holds role `rule` only; prefer its own `ONT_ROLE` for
    // reads/functions when it is set rather than claiming `dispatch` or `lead`.
    let body_role = body.get("role").and_then(Value::as_str).map(str::to_owned);
    let role = body_role
        .or(env_role)
        .or_else(|| role_override.map(str::to_owned));
    req["store"] = json!(store_str.as_ref());
    req["agent"] = json!("ap-orchestrate");
    if let Some(r) = role {
        req["role"] = json!(r);
    }
    crate::door::call_service(Path::new(&sock), &req, ms)
}

fn ont_dispatch_call(
    sys: &mut impl System,
    store_dir: &Path,
    subcommand: &str,
    body: &Value,
) -> Result<Value, String> {
    let mut tries = 0usize;
    loop {
        let reply = orchestrate_ont_call(
            sys,
            store_dir,
            &[subcommand],
            body,
            30_000,
            Some("dispatch"),
        )
        .map_err(|f| f.code.to_owned())?;
        let v: Value = serde_json::from_slice(&reply.bytes)
            .map_err(|_| "store_answer_unreadable".to_owned())?;
        if v["code"] == "store_busy" && tries < 5 {
            tries += 1;
            sys.pause(Duration::from_millis(200));
            continue;
        }
        if v["status"] == "refused" || v["code"].is_string() || !reply.success {
            return Err(v["code"].as_str().unwrap_or("store_refused").to_owned());
        }
        if !v["result"].is_object() {
            return Err("store_answer_unreadable".to_owned());
        }
        return Ok(v);
    }
}

/// The text of the field `name` as the store gave it (`field_value`).
fn field_str(fields: &Map<String, Value>, name: &str) -> Option<String> {
    field_value(fields, name)
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn search_findings(
    sys: &mut impl System,
    store_dir: &Path,
    where_clause: Value,
) -> Result<Vec<FindingSummary>, String> {
    let found = search_objects(sys, store_dir, "finding", where_clause, usize::MAX)?;
    Ok(found
        .into_iter()
        .map(|(key, fields)| FindingSummary {
            key,
            severity: field_str(&fields, "severity").unwrap_or_default(),
            kind: field_str(&fields, "kind").unwrap_or_default(),
            detector: field_str(&fields, "detector").unwrap_or_default(),
            summary: field_str(&fields, "summary").unwrap_or_default(),
            first_seen_at: field_str(&fields, "first_seen_at").unwrap_or_default(),
        })
        .collect())
}

fn fetch_open_urgent_findings(
    sys: &mut impl System,
    store_dir: &Path,
) -> Result<Vec<FindingSummary>, String> {
    search_findings(
        sys,
        store_dir,
        json!({
            "all": [
                {"eq": ["state", "open"]},
                {"eq": ["severity", "urgent"]}
            ]
        }),
    )
}

fn fetch_weekly_digest(
    sys: &mut impl System,
    store_dir: &Path,
) -> Result<(BTreeMap<String, u64>, Vec<String>), String> {
    let agg_body = json!({
        "object_type": "finding",
        "where": {"eq": ["state", "open"]},
        "group_by": ["severity"],
        "metrics": ["count"],
    });
    let agg = ont_dispatch_call(sys, store_dir, "aggregate", &agg_body)?;
    if agg["result"]["basis"]["qualified"] != true {
        return Err("store_answer_unqualified".to_owned());
    }
    let mut counts: BTreeMap<String, u64> = BTreeMap::from([
        ("info".to_owned(), 0),
        ("act".to_owned(), 0),
        ("urgent".to_owned(), 0),
    ]);
    let groups = agg["result"]["groups"]
        .as_array()
        .ok_or_else(|| "store_answer_unreadable".to_owned())?;
    for g in groups {
        let Some(sev) = g["key"]["severity"].as_str() else {
            continue;
        };
        let Some(cnt) = g["count"].as_u64() else {
            return Err("store_answer_unreadable".to_owned());
        };
        counts.insert(sev.to_owned(), cnt);
    }

    let act_rows = search_findings(
        sys,
        store_dir,
        json!({
            "all": [
                {"eq": ["state", "open"]},
                {"eq": ["severity", "act"]}
            ]
        }),
    )?;
    let mut act_pairs: Vec<(String, String)> = act_rows
        .into_iter()
        .map(|f| (f.first_seen_at, f.key))
        .collect();
    act_pairs.sort();
    let oldest_act: Vec<String> = act_pairs
        .into_iter()
        .take(DIGEST_OLDEST_ACT_LIMIT)
        .map(|(_, k)| k)
        .collect();
    Ok((counts, oldest_act))
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        y,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m_adj = i64::from(m) + if m > 2 { -3 } else { 9 };
    let doy = (153 * m_adj + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// ISO 8601 week-year and week (`%G-W%V`) in UTC for `now` (`specs/ap/orchestrate.md` R11).
pub fn iso_week_year(now: SystemTime) -> String {
    let secs = now_epoch(now);
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    // 1970-01-01 (days == 0) was Thursday (ISO weekday 4).
    let iso_weekday = (days + 3).rem_euclid(7) + 1;
    let thursday = days + (4 - iso_weekday);
    let (iso_year, _, _) = civil_from_days(thursday);
    let jan1 = days_from_civil(iso_year, 1, 1);
    let week = (thursday - jan1) / 7 + 1;
    format!("{iso_year:04}-W{week:02}")
}

fn parse_utc_stamp(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    let hh: u64 = s[11..13].parse().ok()?;
    let mm: u64 = s[14..16].parse().ok()?;
    let ss: u64 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    let days = days_from_civil(y, m, d);
    if days < 0 {
        return None;
    }
    Some(u64::try_from(days).ok()? * 86_400 + hh * 3_600 + mm * 60 + ss)
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn classify_sessions(
    sessions: &BTreeMap<String, AgentSession>,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut ready = Vec::new();
    let mut running = Vec::new();
    let mut waiting = Vec::new();
    for s in sessions.values() {
        match s.state {
            SessionState::Queued => ready.push(s.id.clone()),
            SessionState::Running => running.push(s.id.clone()),
            SessionState::WaitingSignal => waiting.push(s.id.clone()),
            SessionState::Completed | SessionState::Failed | SessionState::Paused => {}
        }
    }
    (ready, running, waiting)
}

struct CliOptions {
    state_dir: PathBuf,
    store_dir: PathBuf,
}

fn parse_cli_options(rest: &[OsString]) -> Result<CliOptions, OrchestrateError> {
    let mut state_dir: Option<PathBuf> = None;
    let mut store_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < rest.len() {
        let Some(flag) = rest[i].to_str() else {
            return Err(OrchestrateError::new(
                "usage",
                "args",
                "argument must be UTF-8",
            ));
        };
        if flag != "--state-dir" && flag != "--store" {
            return Err(OrchestrateError::new(
                "usage",
                "args",
                "expected optional --state-dir <dir> and --store <dir>",
            ));
        }
        let Some(val_os) = rest.get(i + 1) else {
            return Err(OrchestrateError::new(
                "usage",
                "args",
                "expected directory value after option",
            ));
        };
        let field = if flag == "--state-dir" {
            "state_dir"
        } else {
            "store"
        };
        let val = val_os
            .to_str()
            .ok_or_else(|| OrchestrateError::new("invalid_input", field, "path must be UTF-8"))?;
        if val.is_empty() {
            return Err(OrchestrateError::new(
                "invalid_input",
                field,
                "path must not be empty",
            ));
        }
        if flag == "--state-dir" {
            if state_dir.is_some() {
                return Err(OrchestrateError::new(
                    "usage",
                    "args",
                    "duplicate --state-dir",
                ));
            }
            state_dir = Some(PathBuf::from(val));
        } else {
            if store_dir.is_some() {
                return Err(OrchestrateError::new("usage", "args", "duplicate --store"));
            }
            store_dir = Some(PathBuf::from(val));
        }
        i += 2;
    }
    Ok(CliOptions {
        state_dir: state_dir.unwrap_or_else(|| PathBuf::from(DEFAULT_STATE_DIR)),
        store_dir: store_dir.unwrap_or_else(|| PathBuf::from(DEFAULT_STORE_DIR)),
    })
}

fn read_stdin_json<T: for<'de> Deserialize<'de>>() -> Result<T, OrchestrateError> {
    let mut bytes = Vec::new();
    let read_ok = std::io::stdin()
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .is_ok();
    if !read_ok {
        return Err(OrchestrateError::new(
            "io_error",
            "stdin",
            "failed to read stdin",
        ));
    }
    if bytes.len() as u64 > LIMIT {
        return Err(OrchestrateError::new(
            "input_too_large",
            "stdin",
            "stdin exceeds 1 MiB limit",
        ));
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| OrchestrateError::new("invalid_input", "stdin", "invalid JSON request body"))
}

fn emit_json(value: &Value) -> ExitCode {
    if writeln!(std::io::stdout(), "{value}").is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(4)
    }
}

fn emit_err(err: &OrchestrateError) -> ExitCode {
    let _ = writeln!(std::io::stderr(), "{}", err.to_json());
    let code = match err.code {
        "usage" | "invalid_input" | "invalid_effect" | "input_too_large" => 2,
        "io_error" | "state_corrupt" | "ledger_corrupt" | "outbox_corrupt" => 4,
        _ => 3,
    };
    ExitCode::from(code)
}

fn parse_subcommand_dir_options(rest: &[OsString]) -> Result<CliOptions, OrchestrateError> {
    let mut state_dir: Option<PathBuf> = None;
    let mut store_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < rest.len() {
        let Some(tok) = rest[i].to_str() else {
            return Err(OrchestrateError::new(
                "usage",
                "args",
                "argument must be UTF-8",
            ));
        };
        if tok == "--state-dir" || tok == "--store" {
            let Some(val_os) = rest.get(i + 1) else {
                return Err(OrchestrateError::new(
                    "usage",
                    "args",
                    "expected directory value after option",
                ));
            };
            let field = if tok == "--state-dir" {
                "state_dir"
            } else {
                "store"
            };
            let val = val_os.to_str().ok_or_else(|| {
                OrchestrateError::new("invalid_input", field, "path must be UTF-8")
            })?;
            if val.is_empty() {
                return Err(OrchestrateError::new(
                    "invalid_input",
                    field,
                    "path must not be empty",
                ));
            }
            if tok == "--state-dir" {
                if state_dir.is_some() {
                    return Err(OrchestrateError::new(
                        "usage",
                        "args",
                        "duplicate --state-dir",
                    ));
                }
                state_dir = Some(PathBuf::from(val));
            } else {
                if store_dir.is_some() {
                    return Err(OrchestrateError::new("usage", "args", "duplicate --store"));
                }
                store_dir = Some(PathBuf::from(val));
            }
            i += 2;
        } else if tok == "--wave" || tok == "--reason" || tok == "--evidence-ref" {
            i += 2;
        } else {
            i += 1;
        }
    }
    Ok(CliOptions {
        state_dir: state_dir.unwrap_or_else(|| PathBuf::from(DEFAULT_STATE_DIR)),
        store_dir: store_dir.unwrap_or_else(|| PathBuf::from(DEFAULT_STORE_DIR)),
    })
}

/// CLI entrypoint for `ap orchestrate <start|step|signal|emit|rule|tick|status|plan|pause|disable|resume|run|set-coalesce> [--state-dir <dir>] [--store <dir>]`.
pub fn cli(argv: &[OsString]) -> ExitCode {
    let Some(sub) = argv.first().and_then(|s| s.to_str()) else {
        return emit_err(&OrchestrateError::new(
            "usage",
            "args",
            "expected subcommand: start, step, signal, emit, rule, tick, status, plan, pause, disable, resume, run, set-coalesce",
        ));
    };
    let opts = if matches!(
        sub,
        "plan" | "pause" | "disable" | "resume" | "run" | "set-coalesce"
    ) {
        match parse_subcommand_dir_options(&argv[1..]) {
            Ok(o) => o,
            Err(e) => return emit_err(&e),
        }
    } else {
        match parse_cli_options(&argv[1..]) {
            Ok(o) => o,
            Err(e) => return emit_err(&e),
        }
    };
    let orch = Orchestrator::with_store(opts.state_dir, opts.store_dir);
    let now = SystemTime::now();

    match sub {
        "start" => {
            let req: StartRequest = match read_stdin_json() {
                Ok(r) => r,
                Err(e) => return emit_err(&e),
            };
            match orch.start_session(&req, now) {
                Ok((session, already_exists)) => emit_json(&json!({
                    "status": "ok",
                    "already_exists": already_exists,
                    "session": session,
                })),
                Err(e) => emit_err(&e),
            }
        }
        "step" => {
            let req: StepRequest = match read_stdin_json() {
                Ok(r) => r,
                Err(e) => return emit_err(&e),
            };
            match orch.execute_step(&req, now) {
                Ok(res) => match serde_json::to_value(res) {
                    Ok(v) => emit_json(&v),
                    Err(_) => emit_err(&OrchestrateError::new(
                        "io_error",
                        "stdout",
                        "serialization failed",
                    )),
                },
                Err(e) => emit_err(&e),
            }
        }
        "signal" => {
            let req: SignalRequest = match read_stdin_json() {
                Ok(r) => r,
                Err(e) => return emit_err(&e),
            };
            match orch.signal_recv(
                &req.session,
                &req.signal_kind,
                req.payload,
                req.idempotency_key.as_deref(),
                req.resume_state,
                now,
            ) {
                Ok(res) => match serde_json::to_value(res) {
                    Ok(v) => emit_json(&v),
                    Err(_) => emit_err(&OrchestrateError::new(
                        "io_error",
                        "stdout",
                        "serialization failed",
                    )),
                },
                Err(e) => emit_err(&e),
            }
        }
        "emit" => {
            let req: EmitRequest = match read_stdin_json() {
                Ok(r) => r,
                Err(e) => return emit_err(&e),
            };
            match orch.emit_event(&req, now) {
                Ok(ev) => emit_json(&json!({
                    "status": "ok",
                    "event": ev,
                })),
                Err(e) => emit_err(&e),
            }
        }
        "rule" => {
            let rule: AutomationRule = match read_stdin_json() {
                Ok(r) => r,
                Err(e) => return emit_err(&e),
            };
            match orch.upsert_rule(rule) {
                Ok(saved) => emit_json(&json!({
                    "status": "ok",
                    "rule": saved,
                })),
                Err(e) => emit_err(&e),
            }
        }
        "tick" => match orch.tick(now) {
            Ok(report) => {
                if orch.store_dir.join("roles.json").exists()
                    || crate::store::service_socket(&Host).is_some()
                {
                    let sync = orch.sync_to_store(&mut Host);
                    if let Some(reason) = sync.skipped {
                        let _ = writeln!(
                            std::io::stderr(),
                            "orchestrate: sync_to_store skipped: {reason}"
                        );
                    } else if sync.rules_failed > 0 || sync.sessions_failed > 0 {
                        let _ = writeln!(
                            std::io::stderr(),
                            "orchestrate: sync_to_store partial failure: rules_failed={} sessions_failed={} err={}",
                            sync.rules_failed,
                            sync.sessions_failed,
                            sync.last_error.as_deref().unwrap_or("unknown")
                        );
                    }
                    let _ = orch.refresh_local_host_if_due(&mut Host, now);
                    let _ = orch.refresh_pc_host_if_due(&mut Host, now);
                }
                match serde_json::to_value(report) {
                    Ok(v) => emit_json(&v),
                    Err(_) => emit_err(&OrchestrateError::new(
                        "io_error",
                        "stdout",
                        "serialization failed",
                    )),
                }
            }
            Err(e) => emit_err(&e),
        },
        "status" => match orch.status_with_store(&mut Host) {
            Ok(report) => match serde_json::to_value(report) {
                Ok(v) => emit_json(&v),
                Err(_) => emit_err(&OrchestrateError::new(
                    "io_error",
                    "stdout",
                    "serialization failed",
                )),
            },
            Err(e) => emit_err(&e),
        },
        "plan" => {
            let mut wave_filter: Option<String> = None;
            let mut idx = 1;
            while idx < argv.len() {
                let tok = argv[idx].to_string_lossy();
                match tok.as_ref() {
                    "--explain" | "--json" => idx += 1,
                    "--wave" => {
                        if let Some(w) = argv.get(idx + 1) {
                            wave_filter = Some(w.to_string_lossy().into_owned());
                        }
                        idx += 2;
                    }
                    "--state-dir" | "--store" => idx += 2,
                    _ => idx += 1,
                }
            }
            match orch.explain_plan(wave_filter.as_deref(), now) {
                Ok(v) => emit_json(&v),
                Err(e) => emit_err(&e),
            }
        }
        "pause" => {
            let mut positional = Vec::new();
            let mut reason = "manual_pause".to_owned();
            let mut idx = 1;
            while idx < argv.len() {
                let tok = argv[idx].to_string_lossy();
                match tok.as_ref() {
                    "--state-dir" | "--store" => idx += 2,
                    "--reason" => {
                        if let Some(r) = argv.get(idx + 1) {
                            reason = r.to_string_lossy().into_owned();
                        }
                        idx += 2;
                    }
                    _ => {
                        positional.push(tok.into_owned());
                        idx += 1;
                    }
                }
            }
            let Some(name) = positional.first() else {
                return emit_err(&OrchestrateError::new(
                    "usage",
                    "args",
                    "expected rule name",
                ));
            };
            match orch.pause_rule(name, &reason, now) {
                Ok(rec) => {
                    if orch.store_dir.join("roles.json").exists()
                        || crate::store::service_socket(&Host).is_some()
                    {
                        let sync = orch.sync_to_store(&mut Host);
                        if let Some(reason) = sync.skipped {
                            let _ = writeln!(
                                std::io::stderr(),
                                "orchestrate: sync_to_store skipped after pause: {reason}"
                            );
                        } else if sync.rules_failed > 0 || sync.last_error.is_some() {
                            let _ = writeln!(
                                std::io::stderr(),
                                "orchestrate: sync_to_store failed after pause: err={}",
                                sync.last_error.as_deref().unwrap_or("unknown")
                            );
                        }
                    }
                    emit_json(&json!({"status": "paused", "pause": rec}))
                }
                Err(e) => emit_err(&e),
            }
        }
        "disable" => {
            let mut positional = Vec::new();
            let mut reason = "manual_disable".to_owned();
            let mut idx = 1;
            while idx < argv.len() {
                let tok = argv[idx].to_string_lossy();
                match tok.as_ref() {
                    "--state-dir" | "--store" => idx += 2,
                    "--reason" => {
                        let Some(r) = argv.get(idx + 1) else {
                            return emit_err(&OrchestrateError::new(
                                "usage",
                                "reason",
                                "expected slug value after --reason",
                            ));
                        };
                        reason = r.to_string_lossy().into_owned();
                        if !valid_identifier(&reason, 128) {
                            return emit_err(&OrchestrateError::new(
                                "invalid_input",
                                "reason",
                                "reason must be 1..=128 safe identifier characters",
                            ));
                        }
                        idx += 2;
                    }
                    _ => {
                        positional.push(tok.into_owned());
                        idx += 1;
                    }
                }
            }
            let Some(name) = positional.first() else {
                return emit_err(&OrchestrateError::new(
                    "usage",
                    "args",
                    "expected rule name",
                ));
            };
            match orch.disable_rule(name, &reason, now) {
                Ok(rec) => {
                    if orch.store_dir.join("roles.json").exists()
                        || crate::store::service_socket(&Host).is_some()
                    {
                        let sync = orch.sync_to_store(&mut Host);
                        if let Some(reason) = sync.skipped {
                            let _ = writeln!(
                                std::io::stderr(),
                                "orchestrate: sync_to_store skipped after disable: {reason}"
                            );
                        } else if sync.rules_failed > 0 || sync.last_error.is_some() {
                            let _ = writeln!(
                                std::io::stderr(),
                                "orchestrate: sync_to_store failed after disable: err={}",
                                sync.last_error.as_deref().unwrap_or("unknown")
                            );
                        }
                    }
                    emit_json(&json!({"status": "disabled", "pause": rec}))
                }
                Err(e) => emit_err(&e),
            }
        }
        "run" => {
            let mut positional = Vec::new();
            let mut manual = false;
            let mut idx = 1;
            while idx < argv.len() {
                let tok = argv[idx].to_string_lossy();
                match tok.as_ref() {
                    "--state-dir" | "--store" => idx += 2,
                    "--manual" => {
                        manual = true;
                        idx += 1;
                    }
                    other if other.starts_with('-') => {
                        return emit_err(&OrchestrateError::new(
                            "usage",
                            "args",
                            format!("unknown option: {other}"),
                        ));
                    }
                    _ => {
                        positional.push(tok.into_owned());
                        idx += 1;
                    }
                }
            }
            let Some(name) = positional.first() else {
                return emit_err(&OrchestrateError::new(
                    "usage",
                    "args",
                    "usage: ap orchestrate run <rule> --manual",
                ));
            };
            if !manual {
                return emit_err(&OrchestrateError::new(
                    "usage",
                    "args",
                    "usage: ap orchestrate run <rule> --manual",
                ));
            }
            match orch.check_manual_run_allowed(name) {
                Ok(()) => {
                    let state = match orch.load_state() {
                        Ok(s) => s,
                        Err(e) => return emit_err(&e),
                    };
                    let mode = state
                        .rules
                        .get(name)
                        .map(|r| effective_rule_mode(&state, r).0)
                        .unwrap_or(RuleMode::Active);
                    emit_json(&json!({
                        "status": "ok",
                        "rule": name,
                        "manual": true,
                        "mode": mode,
                        "note": "manual run admitted",
                    }))
                }
                Err(e) => emit_err(&e),
            }
        }
        "resume" => {
            let mut positional = Vec::new();
            let mut evidence_ref: Option<String> = None;
            let mut reason: Option<String> = None;
            let mut idx = 1;
            while idx < argv.len() {
                let tok = argv[idx].to_string_lossy();
                match tok.as_ref() {
                    "--state-dir" | "--store" => idx += 2,
                    "--evidence-ref" => {
                        let Some(v) = argv.get(idx + 1) else {
                            return emit_err(&OrchestrateError::new(
                                "usage",
                                "evidence_ref",
                                "expected value after --evidence-ref",
                            ));
                        };
                        if evidence_ref.is_some() {
                            return emit_err(&OrchestrateError::new(
                                "usage",
                                "evidence_ref",
                                "duplicate --evidence-ref",
                            ));
                        }
                        evidence_ref = Some(v.to_string_lossy().into_owned());
                        idx += 2;
                    }
                    "--reason" => {
                        let Some(v) = argv.get(idx + 1) else {
                            return emit_err(&OrchestrateError::new(
                                "usage",
                                "reason",
                                "expected slug value after --reason",
                            ));
                        };
                        if reason.is_some() {
                            return emit_err(&OrchestrateError::new(
                                "usage",
                                "reason",
                                "duplicate --reason",
                            ));
                        }
                        let r = v.to_string_lossy().into_owned();
                        if !valid_identifier(&r, 128) {
                            return emit_err(&OrchestrateError::new(
                                "invalid_input",
                                "reason",
                                "reason must be 1..=128 safe identifier characters",
                            ));
                        }
                        reason = Some(r);
                        idx += 2;
                    }
                    _ => {
                        positional.push(tok.into_owned());
                        idx += 1;
                    }
                }
            }
            let Some(name) = positional.first() else {
                return emit_err(&OrchestrateError::new(
                    "usage",
                    "args",
                    "expected rule name",
                ));
            };
            match orch.resume_rule_with_sys(
                &mut Host,
                name,
                evidence_ref.as_deref(),
                reason.as_deref(),
            ) {
                Ok(rule) => {
                    if orch.store_dir.join("roles.json").exists()
                        || crate::store::service_socket(&Host).is_some()
                    {
                        let sync = orch.sync_to_store(&mut Host);
                        if let Some(reason) = sync.skipped {
                            let _ = writeln!(
                                std::io::stderr(),
                                "orchestrate: sync_to_store skipped after resume: {reason}"
                            );
                        } else if sync.rules_failed > 0 || sync.last_error.is_some() {
                            let _ = writeln!(
                                std::io::stderr(),
                                "orchestrate: sync_to_store failed after resume: err={}",
                                sync.last_error.as_deref().unwrap_or("unknown")
                            );
                        }
                    }
                    let mut out = json!({"status": "resumed", "rule": rule});
                    if let Some(ev) = evidence_ref {
                        out["evidence_ref"] = json!(ev);
                    }
                    if let Some(r) = reason {
                        out["reason"] = json!(r);
                    }
                    emit_json(&out)
                }
                Err(e) => emit_err(&e),
            }
        }
        "set-coalesce" => {
            let mut positional = Vec::new();
            let mut idx = 1;
            while idx < argv.len() {
                let tok = argv[idx].to_string_lossy();
                match tok.as_ref() {
                    "--state-dir" | "--store" => idx += 2,
                    _ => {
                        positional.push(tok.into_owned());
                        idx += 1;
                    }
                }
            }
            if positional.len() != 1 {
                return emit_err(&OrchestrateError::new(
                    "usage",
                    "args",
                    "usage: ap orchestrate set-coalesce <SECONDS|default>",
                ));
            }
            let val = if positional[0] == "default" {
                None
            } else {
                match positional[0].parse::<u64>() {
                    Ok(s) => Some(s),
                    Err(_) => {
                        return emit_err(&OrchestrateError::new(
                            "usage",
                            "seconds",
                            "expected non-negative integer seconds (0..=3600) or 'default'",
                        ));
                    }
                }
            };
            match orch.set_deliver_coalesce(val) {
                Ok(v) => emit_json(&v),
                Err(e) => emit_err(&e),
            }
        }
        _ => emit_err(&OrchestrateError::new(
            "usage",
            "args",
            "unknown orchestrate subcommand",
        )),
    }
}

fn apply_rule_outcome_locked(
    state: &mut DurableState,
    rule_name: &str,
    ok: bool,
    failure_signature: Option<&str>,
    at: &str,
    file_max_outbox_seq: u64,
) -> Option<AutoPauseRecord> {
    if !state.rules.contains_key(rule_name) {
        return None;
    }
    let entry = RuleOutcomeEntry {
        ok,
        failure_signature: failure_signature.map(str::to_owned),
        at: at.to_owned(),
    };
    let hist = state
        .rule_recent_outcomes
        .entry(rule_name.to_owned())
        .or_default();
    hist.push(entry);
    if hist.len() > AUTO_PAUSE_WINDOW_SIZE {
        let drop_n = hist.len() - AUTO_PAUSE_WINDOW_SIZE;
        hist.drain(0..drop_n);
    }
    let mut consec = 0usize;
    let sig = failure_signature.unwrap_or("unknown");
    if !ok {
        for e in hist.iter().rev() {
            if !e.ok && e.failure_signature.as_deref().unwrap_or("unknown") == sig {
                consec += 1;
            } else {
                break;
            }
        }
    }
    let window_fails = hist.iter().filter(|e| !e.ok).count();
    let (trip_reason, mode) = if consec >= AUTO_PAUSE_CONSECUTIVE_FAILURES {
        (
            Some(format!("{consec}x_consecutive:{sig}")),
            RuleMode::Paused,
        )
    } else if hist.len() >= AUTO_PAUSE_WINDOW_SIZE && window_fails >= AUTO_PAUSE_WINDOW_FAILURES {
        (
            Some(format!("fail_rate_{window_fails}_of_{}", hist.len())),
            RuleMode::Muted,
        )
    } else {
        (None, RuleMode::Active)
    };
    if let Some(reason) = trip_reason {
        if let Some(r) = state.rules.get_mut(rule_name) {
            r.enabled = false;
        }
        state.rule_modes.insert(rule_name.to_owned(), mode);
        let rec = AutoPauseRecord {
            rule: rule_name.to_owned(),
            reason: reason.clone(),
            paused_at: at.to_owned(),
            failure_signature: sig.to_owned(),
            consecutive_failures: consec,
            manual: false,
            mode,
        };
        state.paused_rules.insert(rule_name.to_owned(), rec.clone());
        let label = if mode == RuleMode::Muted {
            "auto-muted"
        } else {
            "auto-paused"
        };
        stage_outbox_entry(
            state,
            file_max_outbox_seq,
            at,
            rule_name,
            &format!("auto_paused:{rule_name}"),
            format!("[{label}] {rule_name}: {reason}"),
        );
        Some(rec)
    } else {
        None
    }
}

fn ev_unverified(detail: impl Into<String>) -> OrchestrateError {
    OrchestrateError::new("evidence_ref_unverified", "evidence_ref", detail)
}

fn parse_ap_version_sha(stdout: &str) -> Option<String> {
    let first = stdout.lines().next().unwrap_or_default();
    let words: Vec<&str> = first.split_whitespace().collect();
    let cand = match words.as_slice() {
        ["ap", _, k] => Some(*k),
        ["ap", k] => Some(*k),
        _ => None,
    }?;
    if cand.len() == 40 && cand.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(cand.to_ascii_lowercase())
    } else {
        None
    }
}

fn verify_finding_evidence(
    sys: &mut impl System,
    store_dir: &Path,
    rule_name: &str,
    rec: &AutoPauseRecord,
    paused_at_epoch: u64,
    key: &str,
) -> Result<(), OrchestrateError> {
    if !valid_identifier(key, 128) {
        return Err(ev_unverified("finding key invalid"));
    }
    let Some(Value::Object(fields)) = store_get_fields(sys, store_dir, "finding", key)
        .map_err(|_| ev_unverified("finding read failed"))?
    else {
        return Err(ev_unverified(format!("finding {key} not found")));
    };
    let state = field_str(&fields, "state").unwrap_or_default();
    if !matches!(state.as_str(), "closed" | "planned") {
        return Err(ev_unverified(format!(
            "finding {key} state {state} is not closed or planned"
        )));
    }
    let max_ts = |obj: &Map<String, Value>, keys: &[&str]| -> Option<u64> {
        keys.iter()
            .filter_map(|k| field_str(obj, k).as_deref().and_then(parse_utc_stamp))
            .max()
    };
    let mut ev_ts = max_ts(
        &fields,
        &["updated_at", "closed_at", "ended_at", "last_seen_at"],
    );
    if ev_ts.is_none_or(|t| t < paused_at_epoch) && state == "planned" {
        if let Some(unit_key) = field_ref(&fields, "unit")
            && let Ok(Some(Value::Object(uf))) = store_get_fields(sys, store_dir, "unit", &unit_key)
        {
            ev_ts = ev_ts.max(max_ts(&uf, &["added_at", "amended_at"]));
        }
        if let Some(intent_key) = field_ref(&fields, "intent")
            && let Ok(Some(Value::Object(inf))) =
                store_get_fields(sys, store_dir, "intent", &intent_key)
        {
            ev_ts = ev_ts.max(max_ts(&inf, &["added_at", "amended_at"]));
        }
    }
    let causal_ok = ev_ts.is_some_and(|t| t >= paused_at_epoch);
    if !causal_ok {
        return Err(ev_unverified(format!(
            "finding {key} lacks causal timestamp >= paused_at"
        )));
    }
    let rule_lc = rule_name.to_ascii_lowercase();
    let sig_lc = rec.failure_signature.to_ascii_lowercase();
    let has_sig = !sig_lc.is_empty() && sig_lc != "unknown";
    let hay = [
        field_str(&fields, "summary").unwrap_or_default(),
        field_str(&fields, "evidence").unwrap_or_default(),
        field_str(&fields, "detector").unwrap_or_default(),
    ]
    .join(" ")
    .to_ascii_lowercase();
    if !hay.contains(&rule_lc) && !(has_sig && hay.contains(&sig_lc)) {
        return Err(ev_unverified(format!(
            "finding {key} does not name rule {rule_name} or failure_signature"
        )));
    }
    Ok(())
}

fn verify_request_evidence(
    sys: &mut impl System,
    store_dir: &Path,
    rule_name: &str,
    paused_at_epoch: u64,
    key: &str,
) -> Result<(), OrchestrateError> {
    if !valid_identifier(key, 128) {
        return Err(ev_unverified("request key invalid"));
    }
    let Some(Value::Object(fields)) = store_get_fields(sys, store_dir, "request", key)
        .map_err(|_| ev_unverified("request read failed"))?
    else {
        return Err(ev_unverified(format!("request {key} not found")));
    };
    let status = field_str(&fields, "status").unwrap_or_default();
    if status != "current" {
        return Err(ev_unverified(format!(
            "request {key} status {status} is not current"
        )));
    }
    let kind = field_str(&fields, "kind").unwrap_or_default();
    if !matches!(kind.as_str(), "decision" | "order") {
        return Err(ev_unverified(format!(
            "request {key} kind {kind} is not decision or order"
        )));
    }
    let said_at = field_str(&fields, "said_at")
        .and_then(|s| parse_utc_stamp(&s))
        .ok_or_else(|| ev_unverified(format!("request {key} lacks parseable said_at")))?;
    if said_at < paused_at_epoch {
        return Err(ev_unverified(format!(
            "request {key} said_at precedes paused_at"
        )));
    }
    let rule_lc = rule_name.to_ascii_lowercase();
    let hay = [
        field_str(&fields, "words").unwrap_or_default(),
        field_str(&fields, "reading").unwrap_or_default(),
    ]
    .join(" ")
    .to_ascii_lowercase();
    if !hay.contains(&rule_lc) && !hay.contains("resume") {
        return Err(ev_unverified(format!(
            "request {key} does not name rule {rule_name} or resume"
        )));
    }
    Ok(())
}

fn verify_installed_commit_evidence(
    sys: &mut impl System,
    store_dir: &Path,
    paused_at_epoch: u64,
    sha_raw: &str,
) -> Result<(), OrchestrateError> {
    if sha_raw.len() != 40 || !sha_raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ev_unverified(
            "installed_commit must be a 40-hex commit SHA",
        ));
    }
    let sha = sha_raw.to_ascii_lowercase();
    let ver_reply = sys
        .call(
            DEFAULT_INSTALLED_AP,
            &["--version".to_owned()],
            &Value::Null,
            10_000,
        )
        .map_err(|_| ev_unverified("cannot run installed ap --version"))?;
    if !ver_reply.success {
        return Err(ev_unverified("installed ap --version failed"));
    }
    let stdout = String::from_utf8_lossy(&ver_reply.stdout);
    let installed_sha = parse_ap_version_sha(&stdout)
        .ok_or_else(|| ev_unverified("installed ap --version names no 40-hex commit SHA"))?;
    if installed_sha != sha {
        return Err(ev_unverified(format!(
            "installed ap SHA {installed_sha} does not match {sha}"
        )));
    }

    let installs = search_objects(
        sys,
        store_dir,
        "install",
        json!({
            "all": [
                {"eq": ["status", "closed"]},
                {"eq": ["outcome", "installed"]},
                {"eq": ["to", sha]}
            ]
        }),
        100,
    )
    .map_err(|_| ev_unverified("work store install lookup failed"))?;
    let verified = installs.into_iter().any(|(_, fields)| {
        let status = field_str(&fields, "status").unwrap_or_default();
        let outcome = field_str(&fields, "outcome").unwrap_or_default();
        let to = field_str(&fields, "to")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let started_at = field_str(&fields, "started_at").and_then(|s| parse_utc_stamp(&s));
        let closed_at = field_str(&fields, "closed_at").and_then(|s| parse_utc_stamp(&s));
        status == "closed"
            && outcome == "installed"
            && to == sha
            && started_at.is_some_and(|t| t >= paused_at_epoch)
            && closed_at.is_some_and(|t| t > paused_at_epoch)
    });
    if !verified {
        return Err(ev_unverified(format!(
            "no closed installed work-store install object for {sha} after paused_at"
        )));
    }
    Ok(())
}

fn verify_resume_evidence(
    sys: &mut impl System,
    store_dir: &Path,
    rule_name: &str,
    rec: &AutoPauseRecord,
    evidence_ref: &str,
) -> Result<(), OrchestrateError> {
    let paused_at_epoch = parse_utc_stamp(&rec.paused_at)
        .ok_or_else(|| ev_unverified("pause record lacks parseable paused_at"))?;
    if let Some(key) = evidence_ref.strip_prefix("finding:") {
        verify_finding_evidence(sys, store_dir, rule_name, rec, paused_at_epoch, key)
    } else if let Some(key) = evidence_ref.strip_prefix("request:") {
        verify_request_evidence(sys, store_dir, rule_name, paused_at_epoch, key)
    } else if let Some(sha) = evidence_ref.strip_prefix("installed_commit:") {
        verify_installed_commit_evidence(sys, store_dir, paused_at_epoch, sha)
    } else {
        Err(ev_unverified(
            "evidence_ref must use finding:<key>, request:<key>, or installed_commit:<sha>",
        ))
    }
}

/// Append a deduplicated shadow solver plan line to `<state-dir>/plans-shadow.jsonl` (`MF-01`/`MF-04`).
/// Never writes to PG17 `orchestration_plan`. Returns true when `state.last_shadow_digests` changed.
fn append_shadow_plan(
    state_dir: &Path,
    state: &mut DurableState,
    plan: &crate::apollo_solver::WavePlan,
    ts: &str,
) -> bool {
    let blocking_codes: Vec<&str> = plan
        .blocking_constraints
        .iter()
        .map(|b| b.blocking.code.as_str())
        .collect();
    let digest_input = format!(
        "{}|{:?}|{}",
        plan.wave,
        plan.status,
        blocking_codes.join(",")
    );
    let digest = sha256_hex(digest_input.as_bytes());
    let short = digest[..digest.len().min(16)].to_owned();
    if state
        .last_shadow_digests
        .get(&plan.wave)
        .map(String::as_str)
        == Some(short.as_str())
    {
        return false;
    }
    let line = json!({
        "at": ts,
        "wave": plan.wave,
        "partition_key": plan.partition_key,
        "status": plan.status,
        "blocking_codes": blocking_codes,
        "digest": short,
    });
    if let Ok(encoded) = serde_json::to_string(&line) {
        let path = state_dir.join("plans-shadow.jsonl");
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path)
            && writeln!(f, "{encoded}").is_ok()
        {
            state.last_shadow_digests.insert(plan.wave.clone(), short);
            return true;
        }
    }
    false
}

/// Open an `act` finding in PG17 when Automatic Pausing / Auto-Mute trips (`MF-04`).
fn open_auto_pause_finding(
    sys: &mut impl System,
    store_dir: &Path,
    rec: &AutoPauseRecord,
) -> Result<(), EffectOutcome> {
    let key = format!(
        "auto-pause-{}",
        rec.rule
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            })
            .collect::<String>()
    );
    let actor = crate::store::Actor {
        agent: "ap-orchestrate",
        session: &rec.rule,
        role: rule_effect_role(),
    };
    let rid = effect_request_id(
        &rec.rule,
        &format!("auto-pause:{}:{}", rec.paused_at, rec.reason),
    );
    let body = crate::store::body(
        &actor,
        "open_finding",
        rid,
        json!({
            "finding": crate::host::id("finding", &key),
            "kind": "incident",
            "severity": "act",
            "detector": "ap-orchestrate",
            "summary": truncate_utf8(&format!("rule {} {:?}: {}", rec.rule, rec.mode, rec.reason), 600),
            "evidence": truncate_utf8(&format!("paused_at={} sig={} consec={}", rec.paused_at, rec.failure_signature, rec.consecutive_failures), 2000),
        }),
    );
    let _ = store_effect_call(
        sys,
        store_dir,
        &["action", "apply", "--client", "ap"],
        &body,
    )?;
    Ok(())
}

impl Orchestrator {
    /// Refresh `object_host` (`local`) readings in PG17 every 5 minutes (`HOST_REFRESH_INTERVAL_SECONDS`)
    /// under role `dispatch` (`record_host_readings`, `MF-04`). Best-effort; never fails `tick`.
    pub fn refresh_local_host_if_due(&self, sys: &mut impl System, now: SystemTime) -> bool {
        let now_s = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        if rustix::process::geteuid().as_raw() != 0 {
            return false;
        }
        let Ok(_lock) = self.acquire_lock() else {
            return false;
        };
        let Ok(mut state) = self.load_state() else {
            return false;
        };
        if state
            .last_host_refresh_epoch
            .is_some_and(|prev| now_s.saturating_sub(prev) < HOST_REFRESH_INTERVAL_SECONDS)
        {
            return false;
        }
        let cpus = std::thread::available_parallelism()
            .map(|n| i64::try_from(n.get()).unwrap_or(1))
            .unwrap_or(1);
        let Some(load_x100) = fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
            .map(|v| (v * 100.0).round() as i64)
        else {
            return false;
        };
        let Ok(stat) = rustix::fs::statvfs("/") else {
            return false;
        };
        let free = (stat.f_bavail as u128).saturating_mul(stat.f_frsize as u128);
        let available_mb = i64::try_from(free / (1024 * 1024)).unwrap_or(i64::MAX);
        let node = fs::read_to_string("/etc/hostname")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "local".to_owned());
        let observed_at = crate::run::stamp(now);
        let host = crate::host::id("host", "local");
        let existing_decl = store_get_head_and_fields(sys, &self.store_dir, "host", "local")
            .ok()
            .flatten()
            .and_then(|(_, f)| {
                let n = f["node"].as_str()?.to_owned();
                let m = f["machine"].as_str()?.to_owned();
                let d = f["declared_at"].as_str()?.to_owned();
                Some((n, m, d))
            });
        let (node, machine, declared_at) =
            existing_decl.unwrap_or((node, "local".to_owned(), observed_at.clone()));
        let parameters = json!({
            "host": host,
            "node": node,
            "machine": machine,
            "declared_at": declared_at,
            "cpus": cpus,
            "load_x100": load_x100,
            "available_mb": available_mb,
            "observed_at": observed_at,
        });
        let actor = crate::store::Actor {
            agent: "ap-orchestrate",
            session: "host-refresh",
            role: "dispatch",
        };
        let rid = format!("hr-local-{now_s}");
        let body = crate::store::body(&actor, "record_host_readings", rid, parameters);
        if store_effect_call(
            sys,
            &self.store_dir,
            &["action", "apply", "--client", "ap"],
            &body,
        )
        .is_ok()
        {
            state.last_host_refresh_epoch = Some(now_s);
            let _ = self.save_state_atomic(&state);
            return true;
        }
        false
    }

    /// Refresh `object_host` (`pc`) readings in PG17 every 5 minutes (`HOST_REFRESH_INTERVAL_SECONDS`)
    /// following Palantir Apollo's intermittent-agent best-effort model. Advances the throttle
    /// timestamp under the orchestrator lock and releases the lock before any store/network call
    /// so `emit`/`rule` callers never wait on a probe. Total worst-case bound is ~20 s:
    /// `store::host_active_holds` (10 s) + `tailscale ssh` probe (5 s) +
    /// `check::record_host_readings` (5 s). Best-effort: failed applies, active holds, and offline
    /// probes all consume the 5-minute window without failing or blocking `tick`.
    /// Note: stored `available_mb` reports WSL `MemAvailable` only (matching `run/pc.rs` R76);
    /// `ap check` placement additionally checks Windows free memory (`check.rs:841`).
    pub fn refresh_pc_host_if_due(&self, sys: &mut impl System, now: SystemTime) -> bool {
        if rustix::process::geteuid().as_raw() != 0 {
            return false;
        }
        self.refresh_pc_host_if_due_with(sys, now, |s, pc, scratch| {
            let env = s.environment();
            let cwd = scratch.to_string_lossy();
            let cmd = format!(
                "sh -c {} ap-orch-pc-probe",
                crate::check::quote(PC_HOST_PROBE_SCRIPT)
            );
            let call = crate::deliver::SshCall {
                env: &env,
                cwd: &cwd,
                ssh: &pc.ssh,
                cmd: &cmd,
                stdin: None,
                ms: PC_HOST_PROBE_TIMEOUT_MS,
                scratch,
            };
            crate::deliver::tailscale_ssh(s, &call)
        })
    }

    /// Inner implementation of `refresh_pc_host_if_due` with an injectable probe for deterministic
    /// unit tests (reachable, unreachable/offline, active hold, malformed output, transient get
    /// failure, fail-open hold check, and cadence throttling).
    fn refresh_pc_host_if_due_with<S: System>(
        &self,
        sys: &mut S,
        now: SystemTime,
        probe: impl FnOnce(&mut S, &crate::check::Pc, &Path) -> Option<(bool, String, String)>,
    ) -> bool {
        let now_s = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        // Phase 1 (locked): check cadence and reserve the 5-minute slot, then release the lock
        // before any store or network call so concurrent CLI commands never stall on a probe.
        {
            let Ok(_lock) = self.acquire_lock() else {
                return false;
            };
            let Ok(mut state) = self.load_state() else {
                return false;
            };
            if state
                .last_pc_host_refresh_epoch
                .is_some_and(|prev| now_s.saturating_sub(prev) < HOST_REFRESH_INTERVAL_SECONDS)
            {
                return false;
            }
            state.last_pc_host_refresh_epoch = Some(now_s);
            if self.save_state_atomic(&state).is_err() {
                return false;
            }
        }
        // Phase 2 (unlocked): policy read -> hold check (10 s) -> probe (5 s) -> record (5 s).
        let Some(policy_path) = sys.policy_file() else {
            return false;
        };
        let Ok(policy_bytes) = sys.read(&policy_path.to_string_lossy()) else {
            return false;
        };
        let Ok(policy) = serde_json::from_slice::<Value>(&policy_bytes) else {
            return false;
        };
        let Ok(Some(pc)) = crate::check::hosts(&policy) else {
            return false;
        };
        let store_str = self.store_dir.to_string_lossy();
        // Honor active holds on `pc` via `sql_check_host` (Apollo suppression window).
        // An unreadable or absent function continues best-effort rather than wedging refresh.
        if crate::store::host_active_holds(sys, Some(store_str.as_ref()), "pc").is_ok_and(|n| n > 0)
        {
            return false;
        }
        let Some((true, out, _)) = probe(sys, &pc, &self.state_dir) else {
            return false;
        };
        let Some(first_line) = out.lines().next() else {
            return false;
        };
        let Some(parsed) = crate::check::probe_line(first_line.trim()) else {
            return false;
        };
        let observed_at = crate::run::stamp(now);
        let reading = crate::check::reading_of(&parsed, parsed.wsl_mb, &observed_at);
        crate::check::record_host_readings(
            sys,
            Some(store_str.as_ref()),
            "ap-orchestrate",
            &pc,
            &reading,
        )
    }

    /// Record a rule execution outcome and trip Automatic Pausing (`>=3` consecutive identical
    /// terminal failures -> `Paused`) or Auto-Mute (`>=80%` fail rate over 30 runs -> `Muted`).
    pub fn record_rule_outcome(
        &self,
        rule_name: &str,
        ok: bool,
        failure_signature: Option<&str>,
        now: SystemTime,
    ) -> Result<Option<AutoPauseRecord>, OrchestrateError> {
        let _lock = self.acquire_lock()?;
        let mut state = self.load_state()?;
        if !state.rules.contains_key(rule_name) {
            return Err(OrchestrateError::new("unknown_rule", "rule", rule_name));
        }
        let at = crate::run::stamp(now);
        let file_max = self.max_outbox_seq_in_file();
        let paused =
            apply_rule_outcome_locked(&mut state, rule_name, ok, failure_signature, &at, file_max);
        self.save_state_atomic(&state)?;
        Ok(paused)
    }

    pub fn pause_rule(
        &self,
        rule_name: &str,
        reason: &str,
        now: SystemTime,
    ) -> Result<AutoPauseRecord, OrchestrateError> {
        let _lock = self.acquire_lock()?;
        let mut state = self.load_state()?;
        let rule = state
            .rules
            .get_mut(rule_name)
            .ok_or_else(|| OrchestrateError::new("unknown_rule", "rule", rule_name))?;
        rule.enabled = false;
        let existing_auto = state
            .paused_rules
            .get(rule_name)
            .filter(|r| !r.manual)
            .cloned();
        let next_mode = existing_auto
            .as_ref()
            .map(normalized_pause_mode)
            .filter(|m| rule_mode_severity(*m) > rule_mode_severity(RuleMode::Paused))
            .unwrap_or(RuleMode::Paused);
        state.rule_modes.insert(rule_name.to_owned(), next_mode);
        let rec = if let Some(prev) = existing_auto {
            // Preserve auto-pause provenance so manual pause cannot bypass `--evidence-ref`.
            AutoPauseRecord {
                rule: rule_name.to_owned(),
                reason: prev.reason,
                paused_at: prev.paused_at,
                failure_signature: prev.failure_signature,
                consecutive_failures: prev.consecutive_failures,
                manual: false,
                mode: next_mode,
            }
        } else {
            AutoPauseRecord {
                rule: rule_name.to_owned(),
                reason: reason.to_owned(),
                paused_at: crate::run::stamp(now),
                failure_signature: "manual".to_owned(),
                consecutive_failures: 0,
                manual: true,
                mode: RuleMode::Paused,
            }
        };
        state.paused_rules.insert(rule_name.to_owned(), rec.clone());
        self.save_state_atomic(&state)?;
        Ok(rec)
    }

    pub fn disable_rule(
        &self,
        rule_name: &str,
        reason: &str,
        now: SystemTime,
    ) -> Result<AutoPauseRecord, OrchestrateError> {
        let _lock = self.acquire_lock()?;
        let mut state = self.load_state()?;
        let rule = state
            .rules
            .get_mut(rule_name)
            .ok_or_else(|| OrchestrateError::new("unknown_rule", "rule", rule_name))?;
        rule.enabled = false;
        state
            .rule_modes
            .insert(rule_name.to_owned(), RuleMode::Disabled);
        let existing_auto = state
            .paused_rules
            .get(rule_name)
            .filter(|r| !r.manual)
            .cloned();
        let rec = if let Some(prev) = existing_auto {
            // Preserve auto-pause provenance so manual disable cannot bypass `--evidence-ref`.
            AutoPauseRecord {
                rule: rule_name.to_owned(),
                reason: reason.to_owned(),
                paused_at: prev.paused_at,
                failure_signature: prev.failure_signature,
                consecutive_failures: prev.consecutive_failures,
                manual: false,
                mode: RuleMode::Disabled,
            }
        } else {
            AutoPauseRecord {
                rule: rule_name.to_owned(),
                reason: reason.to_owned(),
                paused_at: crate::run::stamp(now),
                failure_signature: "manual_disable".to_owned(),
                consecutive_failures: 0,
                manual: true,
                mode: RuleMode::Disabled,
            }
        };
        state.paused_rules.insert(rule_name.to_owned(), rec.clone());
        self.save_state_atomic(&state)?;
        Ok(rec)
    }

    /// Check whether a manual run of `rule_name` is permitted (`Disabled` refuses manual runs, `SF-02`).
    pub fn check_manual_run_allowed(&self, rule_name: &str) -> Result<(), OrchestrateError> {
        let state = self.load_state()?;
        let rule = state
            .rules
            .get(rule_name)
            .ok_or_else(|| OrchestrateError::new("unknown_rule", "rule", rule_name))?;
        if effective_rule_mode(&state, rule).0 == RuleMode::Disabled {
            return Err(OrchestrateError::new(
                "rule_disabled",
                "rule",
                format!("rule {rule_name} is Disabled; manual runs are refused until resumed"),
            ));
        }
        Ok(())
    }

    pub fn resume_rule(&self, rule_name: &str) -> Result<AutomationRule, OrchestrateError> {
        self.resume_rule_with_sys(&mut Host, rule_name, None, None)
    }

    pub fn resume_rule_with_evidence(
        &self,
        rule_name: &str,
        evidence_ref: Option<&str>,
        reason: Option<&str>,
    ) -> Result<AutomationRule, OrchestrateError> {
        self.resume_rule_with_sys(&mut Host, rule_name, evidence_ref, reason)
    }

    pub fn resume_rule_with_sys(
        &self,
        sys: &mut impl System,
        rule_name: &str,
        evidence_ref: Option<&str>,
        _reason: Option<&str>,
    ) -> Result<AutomationRule, OrchestrateError> {
        let _lock = self.acquire_lock()?;
        let mut state = self.load_state()?;
        if !state.rules.contains_key(rule_name) {
            return Err(OrchestrateError::new("unknown_rule", "rule", rule_name));
        }
        if let Some(rec) = state.paused_rules.get(rule_name) {
            let trimmed_ev = evidence_ref.map(str::trim).filter(|s| !s.is_empty());
            if !rec.manual {
                let Some(ev_ref) = trimmed_ev else {
                    return Err(OrchestrateError::new(
                        "evidence_ref_unverified",
                        "evidence_ref",
                        format!("auto-paused rule {rule_name} requires verified --evidence-ref"),
                    ));
                };
                verify_resume_evidence(sys, &self.store_dir, rule_name, rec, ev_ref)?;
            } else if let Some(ev_ref) = trimmed_ev {
                verify_resume_evidence(sys, &self.store_dir, rule_name, rec, ev_ref)?;
            }
        }
        let rule = state
            .rules
            .get_mut(rule_name)
            .ok_or_else(|| OrchestrateError::new("unknown_rule", "rule", rule_name))?;
        rule.enabled = true;
        let saved = rule.clone();
        state
            .rule_modes
            .insert(rule_name.to_owned(), RuleMode::Active);
        state.paused_rules.remove(rule_name);
        state.rule_recent_outcomes.remove(rule_name);
        self.save_state_atomic(&state)?;
        Ok(saved)
    }

    /// Strictly read-only Apollo 5-Constraint explainability view (`ap orchestrate plan --explain`).
    pub fn explain_plan(
        &self,
        wave_filter: Option<&str>,
        now: SystemTime,
    ) -> Result<Value, OrchestrateError> {
        use crate::apollo_solver::{
            DEFAULT_SCHEMA_FREEZE_PATH, OrchestrateConstraintSolver, PartitionKey, ReportedState,
            WavePlanCandidate,
        };
        let state = self.load_state()?;
        let now_secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let mut reported = ReportedState::collect_local(
            now_secs,
            crate::run::stamp(now),
            Path::new(DEFAULT_SCHEMA_FREEZE_PATH),
        );
        reported.paused_rules = state.paused_rules.keys().cloned().collect();
        let manual_pause = state
            .paused_rules
            .values()
            .find(|p| p.manual)
            .map(|p| format!("{}:{}", p.rule, p.reason));
        let auto_pause = state
            .paused_rules
            .values()
            .find(|p| !p.manual)
            .map(|p| format!("{}:{}", p.rule, p.reason));
        for (wave, until) in &state.lead_busy {
            if *until > now_secs {
                reported
                    .active_leases
                    .insert(PartitionKey::Core.as_str(), wave.clone());
            }
        }
        let mut partition_queues: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for p in [
            PartitionKey::Core,
            PartitionKey::Content,
            PartitionKey::Dashboard,
            PartitionKey::Academy,
        ] {
            partition_queues.insert(p.as_str(), Vec::new());
        }
        let mut candidates = Vec::new();
        if let Some(wf) = wave_filter {
            candidates.push(WavePlanCandidate {
                wave: wf.to_owned(),
                repository: "park-kyungchan/lifecycle-platform".to_owned(),
                write_set: vec![],
                action: Default::default(),
                prefers_pc: true,
                requires_owner_word: false,
                owner_word_granted: false,
                manual_suppression: manual_pause.clone(),
                auto_suppression: auto_pause.clone(),
                dependencies_installed: vec![],
                required_dependencies: vec![],
            });
        } else {
            for wave in state.lead_cases.keys() {
                let name = wave.split('|').next().unwrap_or(wave).to_owned();
                candidates.push(WavePlanCandidate {
                    wave: name,
                    repository: "park-kyungchan/lifecycle-platform".to_owned(),
                    write_set: vec![],
                    action: Default::default(),
                    prefers_pc: true,
                    requires_owner_word: false,
                    owner_word_granted: false,
                    manual_suppression: manual_pause.clone(),
                    auto_suppression: auto_pause.clone(),
                    dependencies_installed: vec![],
                    required_dependencies: vec![],
                });
            }
        }
        let mut plans = Vec::new();
        let mut blocking_constraints = Vec::new();
        for cand in &candidates {
            let plan = OrchestrateConstraintSolver::evaluate_wave(cand, &reported);
            partition_queues
                .entry(plan.partition_key.clone())
                .or_default()
                .push(plan.wave.clone());
            for b in &plan.blocking_constraints {
                blocking_constraints.push(b.clone());
            }
            plans.push(plan);
        }
        let unblock_action = blocking_constraints
            .first()
            .map(|b| b.unblock_action.clone());
        Ok(json!({
            "mode": "explain_read_only",
            "deliver_coalesce_seconds": effective_coalesce_seconds(&state),
            "reported_state": reported,
            "plans": plans,
            "blocking_constraints": blocking_constraints,
            "unblock_action": unblock_action,
            "partition_queues": partition_queues,
            "paused_rules": state.paused_rules,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct UnitTempDir(PathBuf);
    impl UnitTempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("ap-orch-unit-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let _ = fs::create_dir_all(&dir);
            Self(dir)
        }
    }
    impl Drop for UnitTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    #[allow(
        clippy::unwrap_used,
        reason = "unit test assertions panic on unexpected error"
    )]
    fn parse_outbox_ignores_eof_fragment_only_and_deliver_dedups_by_tail_id() {
        let valid_prefix = "{\"id\":\"n1\",\"at\":\"2026-12-08T09:59:00Z\",\"rule\":\"urgent-notify\",\"event\":\"finding-urgent:f-0\",\"text\":\"[urgent] f-0\"}\n";

        for (tag, corrupt_tail) in [
            ("data", "{\"corrupt\":true}"),
            ("syntax", "{not-valid-json"),
            (
                "trailing",
                "{\"id\":\"n2\",\"at\":\"2026-12-08T10:00:00Z\",\"rule\":\"urgent-notify\",\"event\":\"finding-urgent:f-1\",\"text\":\"[urgent] f-1\"}BAD",
            ),
        ] {
            let dir = UnitTempDir::new(tag);
            let orch = Orchestrator::with_store(&dir.0, "/fake/sql-store");
            let content = format!("{valid_prefix}{corrupt_tail}");
            fs::write(orch.outbox_path(), &content).unwrap();

            let pending = vec![OutboxEntry {
                id: "n2".to_owned(),
                at: "2026-12-08T10:00:00Z".to_owned(),
                rule: "urgent-notify".to_owned(),
                event: "finding-urgent:f-2".to_owned(),
                text: "[urgent] f-2".to_owned(),
            }];
            let err = orch.deliver_pending_outbox(&pending).unwrap_err();
            assert_eq!(err.code, "outbox_corrupt", "tag={tag}");
            assert_eq!(
                fs::read_to_string(orch.outbox_path()).unwrap(),
                content,
                "deliver must not shorten or erase corrupt line for {tag}"
            );
        }

        // Reading tolerates an incomplete EOF fragment without trailing newline and without modifying disk.
        let dir_eof = UnitTempDir::new("eof");
        let orch_eof = Orchestrator::with_store(&dir_eof.0, "/fake/sql-store");
        let eof_content =
            format!("{valid_prefix}{{\"id\":\"n2\",\"at\":\"2026-12-08T10:01:00Z\",\"rule\":\"urg");
        fs::write(orch_eof.outbox_path(), &eof_content).unwrap();
        let parsed = orch_eof.read_outbox_entries().unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "n1");
        assert_eq!(
            fs::read_to_string(orch_eof.outbox_path()).unwrap(),
            eof_content
        );

        // Delivery checks tail IDs across len(pending): skips n1, appends n2.
        let dir_del = UnitTempDir::new("tail-id");
        let orch_del = Orchestrator::with_store(&dir_del.0, "/fake/sql-store");
        fs::write(orch_del.outbox_path(), valid_prefix).unwrap();
        let pending = vec![
            OutboxEntry {
                id: "n1".to_owned(),
                at: "2026-12-08T09:59:00Z".to_owned(),
                rule: "urgent-notify".to_owned(),
                event: "finding-urgent:f-0".to_owned(),
                text: "[urgent] f-0".to_owned(),
            },
            OutboxEntry {
                id: "n2".to_owned(),
                at: "2026-12-08T10:00:00Z".to_owned(),
                rule: "urgent-notify".to_owned(),
                event: "finding-urgent:f-2".to_owned(),
                text: "[urgent] f-2".to_owned(),
            },
        ];
        orch_del.deliver_pending_outbox(&pending).unwrap();
        let after = orch_del.read_outbox_entries().unwrap();
        assert_eq!(after.len(), 2);
        assert_eq!(after[0].id, "n1");
        assert_eq!(after[1].id, "n2");
    }

    #[test]
    #[allow(
        clippy::unwrap_used,
        reason = "unit test assertions panic on unexpected error"
    )]
    fn evaluate_rules_stages_outbox_pending_in_memory_without_disk_writes() {
        let dir = UnitTempDir::new("decide-in-mem");
        let orch = Orchestrator::with_store(&dir.0, "/fake/sql-store");
        let rule = AutomationRule {
            name: "r1".to_owned(),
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
            max_retries: None,
            request: None,
        };
        orch.upsert_rule(rule).unwrap();
        let mut state = orch.load_state().unwrap();
        let event = InboxEvent {
            id: "finding-urgent:f-1".to_owned(),
            event_kind: "finding_urgent".to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({"finding": "f-1", "severity": "urgent"}),
            emitted_at: "2026-12-08T10:00:00Z".to_owned(),
            emitted_epoch: 1_796_000_000,
            processed: false,
        };
        let mut counters = TickCounters::default();
        let outcome = evaluate_rules_for_event(
            &mut state,
            &event,
            Some(&SyntheticKind::FindingUrgent("f-1".to_owned())),
            "2026-12-08T10:00:00Z",
            1_796_000_000,
            0,
            &mut counters,
        );
        assert!(outcome.any_recorded);
        assert_eq!(state.outbox_seq, 1);
        assert_eq!(state.outbox_pending.len(), 1);
        assert_eq!(state.outbox_pending[0].id, "n1");
        assert_eq!(
            state
                .notified
                .get("f-1")
                .and_then(|m| m.get("r1"))
                .map(String::as_str),
            Some("urgent")
        );
        // Decide phase does not touch disk (state.json unchanged, outbox.jsonl absent).
        assert!(!orch.outbox_path().exists());
        let on_disk = orch.load_state().unwrap();
        assert!(on_disk.outbox_pending.is_empty());
        assert!(on_disk.notified.is_empty());
        assert!(on_disk.rule_runs.is_empty());
    }

    struct FakePcSystem {
        policy: Vec<u8>,
        active_holds: u64,
        hold_fails: bool,
        get_fails: bool,
        calls: Vec<(Vec<String>, Value)>,
    }

    impl FakePcSystem {
        fn new(active_holds: u64) -> Self {
            let policy = serde_json::to_vec(&json!({
                "hosts": {
                    "pc": {
                        "ssh": "apcheck@ap-checks",
                        "work": "/home/apcheck/work/ap-checks",
                        "busy_load": 1.0,
                        "min_available_mb": 4096,
                        "max_slots": 3,
                        "cargo_jobs": 6
                    }
                }
            }))
            .unwrap_or_default();
            Self {
                policy,
                active_holds,
                hold_fails: false,
                get_fails: false,
                calls: Vec::new(),
            }
        }
    }

    impl System for FakePcSystem {
        fn policy_file(&self) -> Option<PathBuf> {
            Some(PathBuf::from("/fake/policy.json"))
        }

        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            if path == "/fake/policy.json" {
                Ok(self.policy.clone())
            } else {
                Err(std::io::Error::from(std::io::ErrorKind::NotFound))
            }
        }

        fn environment(&self) -> Vec<(String, String)> {
            Vec::new()
        }

        fn call(
            &mut self,
            _program: &str,
            args: &[String],
            input: &Value,
            _ms: u64,
        ) -> crate::host::Answer {
            self.calls.push((args.to_vec(), input.clone()));
            let resp = if args.starts_with(&["fn".to_owned(), "sql_check_host".to_owned()]) {
                if self.hold_fails {
                    json!({ "status": "refused", "code": "store_busy" })
                } else {
                    json!({
                        "function": "sql_check_host",
                        "answer": { "active_holds": self.active_holds }
                    })
                }
            } else if args.starts_with(&["get".to_owned()]) {
                if self.get_fails {
                    json!({ "status": "refused", "code": "store_busy" })
                } else {
                    json!({
                        "status": "ok",
                        "result": {
                            "objects": [{
                                "id": crate::host::id("host", "pc"),
                                "head": "rev-1",
                                "observations": [{
                                    "revision": "rev-1",
                                    "fields": {
                                        "node": { "kind": "value", "value": "ap-checks" },
                                        "machine": { "kind": "value", "value": "pc" },
                                        "declared_at": { "kind": "value", "value": "2026-11-22T10:22:02Z" }
                                    }
                                }]
                            }]
                        }
                    })
                }
            } else if args.starts_with(&["action".to_owned(), "apply".to_owned()]) {
                json!({
                    "status": "ok",
                    "result": { "outcome": "applied" }
                })
            } else {
                json!({ "status": "refused", "code": "unexpected_call" })
            };
            Ok(crate::host::Reply {
                success: true,
                exit: Some(0),
                bytes: serde_json::to_vec(&resp).unwrap_or_default(),
                stdout: Vec::new(),
            })
        }
    }

    #[test]
    #[allow(
        clippy::unwrap_used,
        reason = "unit test assertions panic on unexpected error"
    )]
    fn refresh_pc_host_records_readings_throttles_and_skips_when_offline_or_held() {
        let t0 = UNIX_EPOCH + Duration::from_secs(1_797_692_400);

        // 1. Reachable PC records live readings and preserves declaration.
        let dir = UnitTempDir::new("pc-refresh-ok");
        let orch = Orchestrator::with_store(&dir.0, "/fake/sql-store");
        let mut sys = FakePcSystem::new(0);
        let ok = orch.refresh_pc_host_if_due_with(&mut sys, t0, |_, _, _| {
            Some((true, "22 0.04 14957308\n".to_owned(), String::new()))
        });
        assert!(ok);
        let state = orch.load_state().unwrap();
        assert_eq!(state.last_pc_host_refresh_epoch, Some(1_797_692_400));
        let apply = sys
            .calls
            .iter()
            .find(|(a, _)| a.starts_with(&["action".to_owned(), "apply".to_owned()]))
            .unwrap();
        assert_eq!(apply.1["action_type"], "record_host_readings");
        assert_eq!(apply.1["role"], "dispatch");
        assert_eq!(apply.1["parameters"]["node"], "ap-checks");
        assert_eq!(apply.1["parameters"]["machine"], "pc");
        assert_eq!(apply.1["parameters"]["declared_at"], "2026-11-22T10:22:02Z");
        assert_eq!(apply.1["parameters"]["cpus"], 22);
        assert_eq!(apply.1["parameters"]["load_x100"], 4);
        assert_eq!(apply.1["parameters"]["available_mb"], 14_606);

        // 2. Cadence throttling skips probe and store calls inside HOST_REFRESH_INTERVAL_SECONDS.
        let mut sys2 = FakePcSystem::new(0);
        let mut probed = false;
        let throttled = orch.refresh_pc_host_if_due_with(
            &mut sys2,
            t0 + Duration::from_secs(HOST_REFRESH_INTERVAL_SECONDS - 1),
            |_, _, _| {
                probed = true;
                Some((true, "22 0.10 14000000\n".to_owned(), String::new()))
            },
        );
        assert!(!throttled);
        assert!(!probed);
        assert!(sys2.calls.is_empty());

        // 3. Unreachable/offline PC skips gracefully and advances throttle timestamp.
        let dir_off = UnitTempDir::new("pc-refresh-offline");
        let orch_off = Orchestrator::with_store(&dir_off.0, "/fake/sql-store");
        let mut sys_off = FakePcSystem::new(0);
        let offline = orch_off.refresh_pc_host_if_due_with(&mut sys_off, t0, |_, _, _| None);
        assert!(!offline);
        assert_eq!(
            orch_off.load_state().unwrap().last_pc_host_refresh_epoch,
            Some(1_797_692_400)
        );
        assert!(
            !sys_off
                .calls
                .iter()
                .any(|(a, _)| a.starts_with(&["action".to_owned(), "apply".to_owned()]))
        );

        // 4. Active hold on `pc` skips probing and consumes the 5-minute window.
        let dir_held = UnitTempDir::new("pc-refresh-held");
        let orch_held = Orchestrator::with_store(&dir_held.0, "/fake/sql-store");
        let mut sys_held = FakePcSystem::new(1);
        let mut probed_held = false;
        let held = orch_held.refresh_pc_host_if_due_with(&mut sys_held, t0, |_, _, _| {
            probed_held = true;
            Some((true, "22 0.04 14957308\n".to_owned(), String::new()))
        });
        assert!(!held);
        assert!(!probed_held);
        assert_eq!(
            orch_held.load_state().unwrap().last_pc_host_refresh_epoch,
            Some(1_797_692_400)
        );

        // 5. Probe returning non-zero exit or malformed 2-field line skips apply.
        for (tag, result) in [
            ("exit-false", (false, "22 0.04 14957308\n", "")),
            ("malformed-2f", (true, "22 0.04\n", "")),
        ] {
            let dir_bad = UnitTempDir::new(tag);
            let orch_bad = Orchestrator::with_store(&dir_bad.0, "/fake/sql-store");
            let mut sys_bad = FakePcSystem::new(0);
            let ok_bad = orch_bad.refresh_pc_host_if_due_with(&mut sys_bad, t0, |_, _, _| {
                Some((result.0, result.1.to_owned(), result.2.to_owned()))
            });
            assert!(!ok_bad, "tag={tag}");
            assert!(
                !sys_bad
                    .calls
                    .iter()
                    .any(|(a, _)| a.starts_with(&["action".to_owned(), "apply".to_owned()])),
                "tag={tag}"
            );
        }

        // 6. Refused `sql_check_host` fails open and still probes/records.
        let dir_ho = UnitTempDir::new("pc-refresh-hold-open");
        let orch_ho = Orchestrator::with_store(&dir_ho.0, "/fake/sql-store");
        let mut sys_ho = FakePcSystem::new(0);
        sys_ho.hold_fails = true;
        let ok_ho = orch_ho.refresh_pc_host_if_due_with(&mut sys_ho, t0, |_, _, _| {
            Some((true, "22 0.04 14957308\n".to_owned(), String::new()))
        });
        assert!(ok_ho);

        // 7. Transient `get` failure aborts without calling `apply`.
        let dir_gf = UnitTempDir::new("pc-refresh-get-fail");
        let orch_gf = Orchestrator::with_store(&dir_gf.0, "/fake/sql-store");
        let mut sys_gf = FakePcSystem::new(0);
        sys_gf.get_fails = true;
        let ok_gf = orch_gf.refresh_pc_host_if_due_with(&mut sys_gf, t0, |_, _, _| {
            Some((true, "22 0.04 14957308\n".to_owned(), String::new()))
        });
        assert!(!ok_gf);
        assert!(
            !sys_gf
                .calls
                .iter()
                .any(|(a, _)| a.starts_with(&["action".to_owned(), "apply".to_owned()]))
        );
    }
}

#[cfg(test)]
mod w16_health_tests {
    use super::*;

    fn mk_rule(name: &str, effect: &str, enabled: bool) -> AutomationRule {
        AutomationRule {
            name: name.to_owned(),
            event_kind: "merge_installed".to_owned(),
            condition: RuleCondition::default(),
            effect_action: effect.to_owned(),
            fallback_action: None,
            enabled,
            cooldown_seconds: 0,
            last_fired_at: None,
            max_retries: Some(3),
            request: None,
        }
    }

    #[test]
    fn rule_health_reports_unknown_never_idle_and_detects_degraded_and_ok() {
        let mut state = DurableState::default();
        state
            .rules
            .insert("r-unknown".into(), mk_rule("r-unknown", "unit:used", true));
        state.rules.insert(
            "r-disabled".into(),
            mk_rule("r-disabled", "unit:used", false),
        );
        state
            .rules
            .insert("r-ok".into(), mk_rule("r-ok", "notify:local", true));
        state
            .rules
            .insert("r-deg".into(), mk_rule("r-deg", "deliver:run", true));
        state.rule_runs.push(RuleExecution {
            event_id: "e1".into(),
            rule: "r-ok".into(),
            status: "fired".into(),
            action: "notify:local".into(),
            at: "2026-12-20T04:00:00Z".into(),
            reason: None,
        });
        state
            .failing_conditions
            .entry("level:deliver:run".into())
            .or_default()
            .insert("r-deg".into());

        let runs = BTreeMap::new();
        let health: BTreeMap<String, RuleHealth> = compute_rule_health(&state, &runs)
            .into_iter()
            .map(|h| (h.rule.clone(), h))
            .collect();

        assert_eq!(health["r-unknown"].status, "unknown");
        assert_eq!(health["r-disabled"].status, "unknown");
        assert_ne!(health["r-unknown"].status, "idle");
        assert_eq!(health["r-ok"].status, "ok");
        assert_eq!(health["r-deg"].status, "degraded");
        assert_eq!(health["r-deg"].recent_error_count, 1);
    }

    #[test]
    fn is_typed_use_check_matches_owing_use_split_contract() {
        let mut typed = Map::new();
        typed.insert(
            "use".into(),
            json!("use_check: {\"kind\":\"command\",\"argv\":[\"/bin/true\"]}"),
        );
        assert!(is_typed_use_check(&typed));

        let mut manual = Map::new();
        manual.insert("use".into(), json!("Lead checks live output"));
        assert!(!is_typed_use_check(&manual));

        let mut none_use = Map::new();
        none_use.insert("use".into(), json!("none: internal refactor"));
        assert!(!is_typed_use_check(&none_use));

        let mut in_notes = Map::new();
        in_notes.insert("use".into(), json!("see notes"));
        in_notes.insert(
            "notes".into(),
            json!("- use_check: {\"kind\":\"owed\",\"event\":\"work@59\"}"),
        );
        assert!(is_typed_use_check(&in_notes));
    }

    #[test]
    fn status_report_keeps_existing_fields_and_adds_rule_health() {
        let dir = std::env::temp_dir().join(format!("w16-status-compat-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let orch = Orchestrator::with_store(&dir, "/fake/store");
        let report = orch.status().expect("status ok");
        let _ = fs::remove_dir_all(&dir);
        let v = serde_json::to_value(&report).expect("serialize ok");
        assert_eq!(v["status"], "ok");
        assert!(v.get("sessions_count").is_some());
        assert!(v.get("rule_runs").is_some());
        assert!(v.get("rule_health").is_some());
        assert!(v.get("owing_use").is_none());
    }

    #[test]
    fn effective_rule_mode_covers_all_10_partition_rows() {
        let mk_rec = |mode: RuleMode| AutoPauseRecord {
            rule: "r".into(),
            reason: "sig".into(),
            paused_at: "2026-12-20T00:00:00Z".into(),
            failure_signature: "sig".into(),
            consecutive_failures: 3,
            manual: false,
            mode,
        };
        let eval = |enabled: bool, map_m: Option<RuleMode>, rec_m: Option<RuleMode>| {
            let mut state = DurableState::default();
            let rule = mk_rule("r", "notify:local", enabled);
            if let Some(m) = map_m {
                state.rule_modes.insert("r".into(), m);
            }
            if let Some(m) = rec_m {
                state.paused_rules.insert("r".into(), mk_rec(m));
            }
            effective_rule_mode(&state, &rule)
        };
        // Row 1: None, None, enabled=true -> Active, None
        assert_eq!(eval(true, None, None), (RuleMode::Active, None));
        // Row 2: None, None, enabled=false -> Disabled, None
        assert_eq!(eval(false, None, None), (RuleMode::Disabled, None));
        // Row 3: Some(Active), None, enabled=true -> Active, None
        assert_eq!(
            eval(true, Some(RuleMode::Active), None),
            (RuleMode::Active, None)
        );
        // Row 4: Some(Active), None, enabled=false -> Disabled, EnabledFalseWithActiveMode
        assert_eq!(
            eval(false, Some(RuleMode::Active), None),
            (
                RuleMode::Disabled,
                Some(ConflictKind::EnabledFalseWithActiveMode)
            )
        );
        // Rows 5-7: Some(Muted|Paused|Disabled), None -> m_map, None
        assert_eq!(
            eval(true, Some(RuleMode::Muted), None),
            (RuleMode::Muted, None)
        );
        assert_eq!(
            eval(false, Some(RuleMode::Paused), None),
            (RuleMode::Paused, None)
        );
        assert_eq!(
            eval(true, Some(RuleMode::Disabled), None),
            (RuleMode::Disabled, None)
        );
        // Row 8: None, Some(rec) -> rec.mode, None
        assert_eq!(
            eval(true, None, Some(RuleMode::Paused)),
            (RuleMode::Paused, None)
        );
        assert_eq!(
            eval(false, None, Some(RuleMode::Muted)),
            (RuleMode::Muted, None)
        );
        // Row 9: equal non-Active -> x, None
        assert_eq!(
            eval(false, Some(RuleMode::Paused), Some(RuleMode::Paused)),
            (RuleMode::Paused, None)
        );
        assert_eq!(
            eval(false, Some(RuleMode::Disabled), Some(RuleMode::Disabled)),
            (RuleMode::Disabled, None)
        );
        assert_eq!(
            eval(false, Some(RuleMode::Muted), Some(RuleMode::Muted)),
            (RuleMode::Muted, None)
        );
        // Row 10: mismatch or Active+paused -> max_severity, ZombieOrModeMismatch
        assert_eq!(
            eval(true, Some(RuleMode::Active), Some(RuleMode::Paused)),
            (RuleMode::Paused, Some(ConflictKind::ZombieOrModeMismatch))
        );
        assert_eq!(
            eval(false, Some(RuleMode::Muted), Some(RuleMode::Disabled)),
            (RuleMode::Disabled, Some(ConflictKind::ZombieOrModeMismatch))
        );
        assert_eq!(
            eval(false, Some(RuleMode::Paused), Some(RuleMode::Muted)),
            (RuleMode::Paused, Some(ConflictKind::ZombieOrModeMismatch))
        );
        // Legacy paused_rules record with mode=Active/missing normalizes to Paused (or Muted for fail_rate_*).
        assert_eq!(
            eval(true, Some(RuleMode::Active), Some(RuleMode::Active)),
            (RuleMode::Paused, Some(ConflictKind::ZombieOrModeMismatch))
        );
        // Verify Row 8 legacy normalization never returns Active.
        let mut legacy_state = DurableState::default();
        let legacy_rule = mk_rule("r", "notify:local", true);
        legacy_state.paused_rules.insert(
            "r".into(),
            AutoPauseRecord {
                rule: "r".into(),
                reason: "fail_rate_24_of_30".into(),
                paused_at: "2026-12-20T00:00:00Z".into(),
                failure_signature: "busy".into(),
                consecutive_failures: 1,
                manual: false,
                mode: RuleMode::Active,
            },
        );
        assert_eq!(
            effective_rule_mode(&legacy_state, &legacy_rule),
            (RuleMode::Muted, None)
        );
        legacy_state.paused_rules.insert(
            "r".into(),
            AutoPauseRecord {
                rule: "r".into(),
                reason: "operator_hold".into(),
                paused_at: "2026-12-20T00:00:00Z".into(),
                failure_signature: "manual".into(),
                consecutive_failures: 0,
                manual: true,
                mode: RuleMode::Active,
            },
        );
        assert_eq!(
            effective_rule_mode(&legacy_state, &legacy_rule),
            (RuleMode::Paused, None)
        );
    }

    #[test]
    fn classify_owing_use_units_splits_legacy_cutoff_and_never_uses_done_at() {
        let mk_unit = |entries: &[(&str, &str)]| -> Map<String, Value> {
            entries
                .iter()
                .map(|(k, v)| ((*k).to_owned(), json!({"kind": "value", "value": *v})))
                .collect()
        };
        let found = vec![
            (
                "u-typed".into(),
                mk_unit(&[
                    ("use", "use_check: {\"kind\":\"owed\",\"event\":\"e\"}"),
                    ("merged_at", "2026-12-01T00:00:00Z"),
                ]),
            ),
            (
                "u-legacy-merged".into(),
                mk_unit(&[
                    ("use", "manual check"),
                    ("merged_at", "2026-12-21T00:00:00Z"),
                ]),
            ),
            (
                "u-legacy-ended-fallback".into(),
                mk_unit(&[
                    ("use", "manual check"),
                    ("ended_at", "2026-12-20T23:59:59Z"),
                ]),
            ),
            (
                "u-post-cutoff".into(),
                mk_unit(&[
                    ("use", "manual check"),
                    ("merged_at", "2026-12-21T00:00:01Z"),
                ]),
            ),
            (
                "u-done-at-only".into(),
                mk_unit(&[("use", "manual check"), ("done_at", "2026-01-01T00:00:00Z")]),
            ),
            (
                "u-unparseable-merged".into(),
                mk_unit(&[
                    ("use", "manual check"),
                    ("merged_at", "not-a-date"),
                    ("ended_at", "2026-01-01T00:00:00Z"),
                ]),
            ),
            (
                "u-unparseable-both".into(),
                mk_unit(&[
                    ("use", "manual check"),
                    ("merged_at", "not-a-date"),
                    ("ended_at", "also-bad"),
                ]),
            ),
            ("u-missing-ts".into(), mk_unit(&[("use", "manual check")])),
            ("u-none".into(), mk_unit(&[("use", "none: refactor")])),
        ];
        let s = classify_owing_use_units(found, DEFAULT_LEGACY_MANUAL_CUTOFF);
        assert_eq!(s.legacy_manual_cutoff, "2026-12-21T00:00:00Z");
        assert_eq!(s.typed_use_check_pending, 1);
        assert_eq!(s.manual_legacy_grandfathered, 3);
        assert_eq!(
            s.manual_legacy_grandfathered_units,
            vec![
                "u-legacy-ended-fallback",
                "u-legacy-merged",
                "u-unparseable-merged",
            ]
        );
        assert_eq!(s.manual_post_cutoff_owing, 4);
        assert_eq!(
            s.manual_post_cutoff_units,
            vec![
                "u-done-at-only",
                "u-missing-ts",
                "u-post-cutoff",
                "u-unparseable-both",
            ]
        );
        assert_eq!(s.actionable_owing_use, 5);
        assert_eq!(s.total, 8);
        assert_eq!(s.manual_use_text_owing, 7);

        // Custom RFC3339 offset cutoff (+09:00 == 2026-12-20T15:00:00Z).
        let s_offset = classify_owing_use_units(
            vec![
                (
                    "u-before".into(),
                    mk_unit(&[("use", "manual"), ("merged_at", "2026-12-20T14:59:59Z")]),
                ),
                (
                    "u-after".into(),
                    mk_unit(&[("use", "manual"), ("merged_at", "2026-12-20T15:00:01Z")]),
                ),
            ],
            "2026-12-21T00:00:00+09:00",
        );
        assert_eq!(s_offset.manual_legacy_grandfathered_units, vec!["u-before"]);
        assert_eq!(s_offset.manual_post_cutoff_units, vec!["u-after"]);
    }

    #[test]
    fn mf04_wave_closed_bypasses_coalesce_only_while_p0_and_rollback_bypass_both() {
        struct CiBypassSys {
            ci_body: Value,
            starts: usize,
            gh_calls: usize,
        }
        impl System for CiBypassSys {
            fn call(
                &mut self,
                program: &str,
                args: &[String],
                _input: &Value,
                _ms: u64,
            ) -> crate::host::Answer {
                let ok = |bytes: Vec<u8>| {
                    Ok(crate::host::Reply {
                        success: true,
                        exit: Some(0),
                        bytes: bytes.clone(),
                        stdout: bytes,
                    })
                };
                if program == "gh" {
                    self.gh_calls += 1;
                    return ok(serde_json::to_vec(&self.ci_body).unwrap());
                }
                if program == "systemctl" {
                    if args.first().map(String::as_str) == Some("start") {
                        self.starts += 1;
                        return ok(Vec::new());
                    }
                    return ok(b"ActiveState=inactive\nExecMainStatus=0\n".to_vec());
                }
                panic!("unexpected call {program} {args:?}");
            }
            fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
                if path == crate::door::DELIVER_REQUEST {
                    return Ok(br#"{"repository":"o/r","state":"/fake/deliver","ci_gate":{"required_check":"rust","app_id":15368}}"#.to_vec());
                }
                Err(std::io::Error::from(std::io::ErrorKind::NotFound))
            }
        }

        let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let pending_ci = json!({
            "total_count": 1,
            "check_runs": [{"id": 1, "name": "rust", "status": "in_progress", "conclusion": null, "app": {"id": 15368}}]
        });
        let rule = AutomationRule {
            name: "deliver-run-on-merge".to_owned(),
            event_kind: "unit_merged".to_owned(),
            condition: RuleCondition {
                always: true,
                ..Default::default()
            },
            effect_action: DELIVER_RUN.to_owned(),
            fallback_action: Some("notify:local".to_owned()),
            enabled: true,
            cooldown_seconds: 0,
            last_fired_at: None,
            max_retries: Some(2),
            request: None,
        };
        let mk_event = |kind: &str, payload: Value| InboxEvent {
            id: "level:merge:m-1".to_owned(),
            event_kind: kind.to_owned(),
            session: None,
            signal_kind: None,
            payload,
            emitted_at: "2026-12-21T00:00:00Z".to_owned(),
            emitted_epoch: 1000,
            processed: false,
        };

        // 1. `wave_closed` bypasses 180s coalesce window, evaluates CI gate, and parks in deliver_ci_wait.
        let mut st = DurableState::default();
        st.rules.insert(rule.name.clone(), rule.clone());
        let mut sys = CiBypassSys {
            ci_body: pending_ci.clone(),
            starts: 0,
            gh_calls: 0,
        };
        let ev = mk_event("wave_closed", json!({"merged_commit": sha}));
        let out = deliver_run_effect(&mut sys, &mut st, &rule, &ev, 1000);
        assert!(matches!(out, EffectOutcome::Pending));
        assert_eq!(sys.starts, 0, "wave_closed must respect evaluate_ci_gate");
        assert_eq!(
            sys.gh_calls, 1,
            "wave_closed must bypass coalesce and check CI"
        );
        assert!(st.first_uninstalled_merge_at.is_none());
        let wait = st
            .deliver_ci_wait
            .expect("wave_closed parked in deliver_ci_wait");
        assert_eq!(wait.target_commit, sha);

        // 2. `p0` and `rollback` bypass BOTH coalesce and evaluate_ci_gate.
        for payload in [
            json!({"merged_commit": sha, "priority": "p0"}),
            json!({"merged_commit": sha, "rollback": true}),
        ] {
            let mut st = DurableState::default();
            st.rules.insert(rule.name.clone(), rule.clone());
            let mut sys = CiBypassSys {
                ci_body: pending_ci.clone(),
                starts: 0,
                gh_calls: 0,
            };
            let ev = mk_event("unit_merged", payload.clone());
            let out = deliver_run_effect(&mut sys, &mut st, &rule, &ev, 1000);
            assert!(
                matches!(out, EffectOutcome::Applied(ref r) if r == "requested"),
                "{payload}: {out:?}"
            );
            assert_eq!(sys.starts, 1, "{payload} must bypass both");
            assert_eq!(sys.gh_calls, 0, "{payload} must skip evaluate_ci_gate");
            assert!(st.deliver_ci_wait.is_none());
            assert!(st.deliver_run.is_some());
        }
    }

    // spec: specs/ap/orchestrate.md#R22
    #[test]
    fn mf04_repair_initial_door_refusal_is_final_and_never_retried() {
        use crate::host::{Answer, Reply};
        struct PassedCiSys {
            ci_body: Value,
            store_calls: usize,
        }
        impl System for PassedCiSys {
            fn call(
                &mut self,
                program: &str,
                _args: &[String],
                _input: &Value,
                _ms: u64,
            ) -> Answer {
                let ok = |bytes: Vec<u8>| {
                    Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: bytes.clone(),
                        stdout: bytes,
                    })
                };
                if program == "gh" {
                    return ok(serde_json::to_vec(&self.ci_body).unwrap());
                }
                if program == "ont" {
                    self.store_calls += 1;
                    return ok(serde_json::to_vec(
                        &json!({"status": "ok", "result": {"outcome": "applied"}}),
                    )
                    .unwrap());
                }
                panic!("unexpected call {program}");
            }
            fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
                if path == crate::door::DELIVER_REQUEST {
                    return Ok(br#"{"repository":"o/r","state":"/fake/deliver","ci_gate":{"required_check":"rust","app_id":15368}}"#.to_vec());
                }
                Err(std::io::Error::from(std::io::ErrorKind::NotFound))
            }
        }

        let sha = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let passed_ci = json!({
            "total_count": 1,
            "check_runs": [{"id": 7, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 15368}}]
        });
        let rule = AutomationRule {
            name: "deliver-run-on-merge".to_owned(),
            event_kind: "unit_merged".to_owned(),
            condition: RuleCondition {
                always: true,
                ..Default::default()
            },
            effect_action: DELIVER_RUN.to_owned(),
            fallback_action: Some("notify:local".to_owned()),
            enabled: true,
            cooldown_seconds: 0,
            last_fired_at: None,
            max_retries: Some(2),
            request: None,
        };

        // 1. Legacy 6-field DeliverCiWait JSON deserializes with safe defaults and omits defaults on serialize.
        let legacy: DeliverCiWait = serde_json::from_value(json!({
            "rule": "deliver-run-on-merge",
            "event": "level:merge:m-1",
            "target_commit": sha,
            "started_at": 1000,
            "coalesced": ["level:merge:m-2"],
            "from_again": false
        }))
        .unwrap();
        assert!(!legacy.tip_rechecked);
        assert_eq!(legacy.pass, 1);
        assert_eq!(legacy.retries, 0);
        let serialized = serde_json::to_value(&legacy).unwrap();
        let obj = serialized.as_object().unwrap();
        assert_eq!(obj.len(), 6, "defaults must be omitted: {serialized}");

        // 2. Initial door refusal after CI-wait promotion is a FINAL effect_failed + fallback_fired:
        //    deliver_run stays None, event_rule_done is marked, and a later tick NEVER retries.
        let mut st = DurableState::default();
        st.rules.insert(rule.name.clone(), rule.clone());
        st.deliver_ci_wait = Some(legacy);
        let mut sys = PassedCiSys {
            ci_body: passed_ci.clone(),
            store_calls: 0,
        };
        let mut counters = TickCounters::default();
        let mut request_calls = 0usize;
        let dirty = poll_deliver_ci_wait_with(
            &mut sys,
            Path::new("/fake/store"),
            &mut st,
            "2026-12-21T00:01:00Z",
            1060,
            0,
            &mut counters,
            |_sys, _rule| {
                request_calls += 1;
                Err(crate::door::DeliverError::Refused("not_admitted", "role"))
            },
        );
        assert!(dirty);
        assert_eq!(request_calls, 1);
        assert!(st.deliver_ci_wait.is_none());
        assert!(
            st.deliver_run.is_none(),
            "initial door refusal must NOT enqueue deliver_run for retry"
        );
        assert!(st.event_rule_done["level:merge:m-1"].contains(&rule.name));
        assert!(st.event_rule_done["level:merge:m-2"].contains(&rule.name));
        let execs: Vec<(&str, Option<&str>)> = counters
            .executions
            .iter()
            .map(|e| (e.status.as_str(), e.reason.as_deref()))
            .collect();
        assert_eq!(
            execs,
            vec![
                ("effect_failed", Some("door_not_admitted_role")),
                ("fallback_fired", Some("door_not_admitted_role")),
            ]
        );
        assert_eq!(st.outbox_pending.len(), 1);
        assert!(
            st.outbox_pending[0]
                .text
                .contains("[fallback] deliver:run m-1: door_not_admitted_role")
        );
        // Subsequent poll_deliver_run + poll_deliver_ci_wait must do nothing (0 retries).
        let mut counters2 = TickCounters::default();
        assert!(!poll_deliver_run(
            &mut sys,
            Path::new("/fake/store"),
            &mut st,
            "2026-12-21T00:02:00Z",
            1120,
            0,
            &mut counters2,
        ));
        assert!(!poll_deliver_ci_wait_with(
            &mut sys,
            Path::new("/fake/store"),
            &mut st,
            "2026-12-21T00:02:00Z",
            1120,
            0,
            &mut counters2,
            |_sys, _rule| {
                request_calls += 1;
                Err(crate::door::DeliverError::Refused("not_admitted", "role"))
            },
        ));
        assert_eq!(request_calls, 1, "initial door refusal must never retry");

        // 3. Initial transient systemctl failure retries within 1 + max_retries (3 attempts),
        //    recording effect_failed once and fallback_fired when exhausted.
        let mut st_f = DurableState::default();
        st_f.rules.insert(rule.name.clone(), rule.clone());
        st_f.deliver_ci_wait = Some(DeliverCiWait {
            rule: rule.name.clone(),
            event: "level:merge:m-fail".to_owned(),
            target_commit: sha.to_owned(),
            started_at: 1000,
            coalesced: Vec::new(),
            from_again: false,
            tip_rechecked: false,
            pass: 1,
            retries: 0,
            again: false,
            again_merged_commit: None,
        });
        let mut fail_calls = 0usize;
        for attempt in 1..=3 {
            let mut c = TickCounters::default();
            assert!(poll_deliver_ci_wait_with(
                &mut sys,
                Path::new("/fake/store"),
                &mut st_f,
                "2026-12-21T00:01:00Z",
                1060 + attempt,
                0,
                &mut c,
                |_sys, _rule| {
                    fail_calls += 1;
                    Err(crate::door::DeliverError::Failed(
                        "systemctl_exit_5".to_owned(),
                    ))
                },
            ));
            let ex: Vec<(&str, Option<&str>)> = c
                .executions
                .iter()
                .map(|e| (e.status.as_str(), e.reason.as_deref()))
                .collect();
            match attempt {
                1 => {
                    assert_eq!(ex, vec![("effect_failed", Some("systemctl_exit_5"))]);
                    assert!(st_f.deliver_ci_wait.is_some());
                }
                2 => {
                    assert!(ex.is_empty());
                    assert!(st_f.deliver_ci_wait.is_some());
                }
                3 => {
                    assert_eq!(ex, vec![("fallback_fired", Some("systemctl_exit_5"))]);
                    assert!(st_f.deliver_ci_wait.is_none());
                    assert!(st_f.deliver_run.is_none());
                    assert!(st_f.event_rule_done["level:merge:m-fail"].contains(&rule.name));
                }
                _ => unreachable!(),
            }
        }
        assert_eq!(fail_calls, 3);

        // 4. Parked recheck door refusal concludes terminally without setting requested=false.
        let mut st_r = DurableState::default();
        st_r.rules.insert(rule.name.clone(), rule.clone());
        st_r.deliver_ci_wait = Some(DeliverCiWait {
            rule: rule.name.clone(),
            event: "level:merge:m-rec".to_owned(),
            target_commit: sha.to_owned(),
            started_at: 1000,
            coalesced: Vec::new(),
            from_again: false,
            tip_rechecked: true,
            pass: 2,
            retries: 1,
            again: false,
            again_merged_commit: None,
        });
        let mut c_r = TickCounters::default();
        assert!(poll_deliver_ci_wait_with(
            &mut sys,
            Path::new("/fake/store"),
            &mut st_r,
            "2026-12-21T00:03:00Z",
            1180,
            0,
            &mut c_r,
            |_sys, _rule| Err(crate::door::DeliverError::Refused("not_admitted", "uid")),
        ));
        assert!(st_r.deliver_ci_wait.is_none());
        assert!(st_r.deliver_run.is_none());
        assert!(
            c_r.executions.iter().any(|e| e.status == "effect_failed"
                && e.reason.as_deref() == Some("door_not_admitted_uid"))
        );
    }
}
