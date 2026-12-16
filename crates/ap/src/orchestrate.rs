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

/// Default persistent directory for orchestrator WAL and state snapshot.
pub const DEFAULT_STATE_DIR: &str = "/var/lib/agent-platform/orchestrator";

/// Default SQL Ontology store directory (`specs/ap/orchestrate.md` R12).
pub const DEFAULT_STORE_DIR: &str = "/var/lib/ontology-platform/ont/v2";

/// Closed list of effect actions accepted by `ap orchestrate rule` (`specs/ap/orchestrate.md` R6, R21).
pub const ALLOWED_EFFECTS: &[&str] = &["notify:local", UNIT_USED, DELIVER_RUN];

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

/// The event kind `deliver:run` emits on a terminal end of a delivery (`specs/ap/orchestrate.md` R22).
pub const DELIVER_TERMINAL: &str = "deliver_terminal";

/// The role a `deliver:run` effect claims for its finding (`open_finding`, `see_finding_again`,
/// `reopen_finding`): `lead`, whose grant holds them, while `deploy/roles.json` has no role `rule`.
pub const DELIVER_FINDING_ROLE: &str = "lead";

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

/// The bound of one `use_check` in seconds: `RuntimeMaxSec` of a `command` check's transient unit
/// (`specs/ap/orchestrate.md` R21).
pub const USE_CHECK_SECONDS: u64 = 300;

/// The role a `unit:used` effect claims for `record_use`: the role whose grant holds that action
/// (`specs/ap/roles.md` R2) until the role `rule` of `specs/ap/roles.md` R7 exists.
pub const UNIT_USED_ROLE: &str = "lead";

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
        rustix::fs::flock(&f, rustix::fs::FlockOperation::LockExclusive)
            .map_err(|_| OrchestrateError::new("busy", "lock", "cannot lock state directory"))?;
        Ok(f)
    }

    fn load_state(&self) -> Result<DurableState, OrchestrateError> {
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
        let mut line = serde_json::to_vec(entry).map_err(|_| {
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
        let existing = self.read_outbox_entries()?;
        let tail_start = existing.len().saturating_sub(pending.len());
        // Deduplicate on `(id, rule, event)` so a restored `state.json` reusing an id
        // cannot suppress a different `(rule, event)` notification.
        let tail_ids: BTreeSet<(&str, &str, &str)> = existing[tail_start..]
            .iter()
            .filter(|e| !e.id.is_empty())
            .map(|e| (e.id.as_str(), e.rule.as_str(), e.event.as_str()))
            .collect();
        for entry in pending {
            if !tail_ids.contains(&(entry.id.as_str(), entry.rule.as_str(), entry.event.as_str())) {
                self.append_outbox(entry)?;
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
                "effect_action must be one of: notify:local, unit:used, deliver:run",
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
        state.rules.insert(rule.name.clone(), rule.clone());
        prune_notified_rules(&mut state);
        self.save_state_atomic(&state)?;
        Ok(rule)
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
            .any(|r| r.enabled && r.event_kind == "finding_urgent");
        let has_weekly_digest_rule = state
            .rules
            .values()
            .any(|r| r.enabled && r.event_kind == "weekly_digest");
        let current_week = iso_week_year(now);
        let needs_weekly_digest = has_weekly_digest_rule
            && state.last_digest_week.as_deref() != Some(current_week.as_str());

        if state.outbox_pending.is_empty()
            && !has_unprocessed
            && !has_finding_urgent_rule
            && !needs_weekly_digest
            && state.deliver_run.is_none()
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
        let file_max_outbox_seq = if pending_indices.is_empty() && synthetic_events.is_empty() {
            0
        } else {
            self.max_outbox_seq_in_file()
        };

        // Count each action effect attempt before it runs and save it, so a tick cut during a
        // `use_check` still spends one attempt of the rule's budget (`R21`).
        let started = start_action_attempts(&mut state, &pending_indices);
        if !started.is_empty() {
            self.save_state_atomic(&state)?;
            state_dirty = true;
        }
        let store_dir = self.store_dir.clone();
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
                &mut act,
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
                &mut act,
            );
            if outcome.any_recorded || outcome.state_mutated {
                counters.events_processed += 1;
                state_dirty = true;
            }
        }
        // An attempt counted above that did not run this tick (cooldown, an unmatched condition,
        // a full outbox) gives its count back.
        for (event_id, rule_name) in started {
            if !counters
                .effects_ran
                .contains(&(event_id.clone(), rule_name.clone()))
            {
                return_action_attempt(&mut state, &event_id, &rule_name);
            }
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
            .map(|mut e| {
                e.text = truncate_utf8(&e.text, OUTBOX_RECENT_TEXT_MAX_BYTES);
                e
            })
            .collect();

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
        })
    }

    /// Return all ledger events currently persisted in `ledger.jsonl`.
    pub fn ledger(&self) -> Result<Vec<SessionEvent>, OrchestrateError> {
        self.load_ledger()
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
}

/// The action effect of one rule on one event, given the rule, the event and the request id
/// `<rule>-<event_id>` (`specs/ap/orchestrate.md` R21).
type ActionEffect<'a> =
    dyn FnMut(&mut DurableState, &AutomationRule, &InboxEvent, &str) -> EffectOutcome + 'a;

/// Whether `action` is an action effect, decided by `decide_action_effect` (R21, R22).
fn is_action_effect(action: &str) -> bool {
    action == UNIT_USED || action == DELIVER_RUN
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
    state.outbox_pending.push(OutboxEntry {
        id: format!("n{}", state.outbox_seq),
        at: ts.to_owned(),
        rule: rule_name.to_owned(),
        event: event_id.to_owned(),
        text,
    });
}

fn rule_will_stage_outbox_line(
    state: &DurableState,
    rule: &AutomationRule,
    event: &InboxEvent,
    syn_kind: Option<&SyntheticKind>,
    epoch: u64,
) -> bool {
    if !rule.enabled || rule.event_kind != event.event_kind {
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
    reason = "internal decide step of one event: the state, the event, the clock, the outbox floor, the counters and the action effect"
)]
fn evaluate_rules_for_event(
    state: &mut DurableState,
    event: &InboxEvent,
    syn_kind: Option<&SyntheticKind>,
    ts: &str,
    epoch: u64,
    file_max_outbox_seq: u64,
    counters: &mut TickCounters,
    act: &mut ActionEffect<'_>,
) -> EvalOutcome {
    let mut any_recorded = false;
    let mut all_resolved = true;
    let mut state_mutated = false;
    let rule_names: Vec<String> = state.rules.keys().cloned().collect();
    for rule_name in rule_names {
        let Some(rule) = state.rules.get(&rule_name).cloned() else {
            continue;
        };
        if rule.event_kind != event.event_kind || !rule.enabled {
            continue;
        }
        if let Some(SyntheticKind::FindingUrgent(key)) = syn_kind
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

        if is_action_effect(&rule.effect_action) {
            if syn_kind.is_some() {
                continue;
            }
            let decided = decide_action_effect(
                state,
                event,
                &rule,
                ts,
                epoch,
                file_max_outbox_seq,
                counters,
                act,
            );
            any_recorded |= decided.recorded;
            state_mutated |= decided.recorded;
            if !decided.resolved {
                all_resolved = false;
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

/// Whether a decided action effect recorded something and whether the rule is done with the event.
struct Decided {
    recorded: bool,
    resolved: bool,
}

/// Decides one `unit:used` rule on one persistent inbox event (`specs/ap/orchestrate.md` R21): runs
/// the effect at most once a tick within `1 + max_retries` attempts, records `fired`, `skipped` or
/// `effect_failed` with its reason, and on a final failure stages the `notify:local` fallback once.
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
) -> Decided {
    let wants_fallback = rule.fallback_action.as_deref() == Some("notify:local");
    if wants_fallback && state.outbox_pending.len() >= OUTBOX_PENDING_LIMIT {
        return Decided {
            recorded: false,
            resolved: false,
        };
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
                return Decided {
                    recorded: true,
                    resolved: false,
                };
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
    Decided {
        recorded: true,
        resolved: true,
    }
}

/// Counts one started attempt for each enabled action-effect rule of each pending inbox event the
/// rule is not done with, and names the pairs counted (`specs/ap/orchestrate.md` R21).
fn start_action_attempts(state: &mut DurableState, pending: &[usize]) -> Vec<(String, String)> {
    let mut started = Vec::new();
    for &idx in pending {
        let event = &state.inbox[idx];
        for rule in state.rules.values() {
            if !rule.enabled
                || !is_action_effect(&rule.effect_action)
                || rule.event_kind != event.event_kind
                || state
                    .event_rule_done
                    .get(&event.id)
                    .is_some_and(|done| done.contains(&rule.name))
            {
                continue;
            }
            started.push((event.id.clone(), rule.name.clone()));
        }
    }
    for (event_id, rule_name) in &started {
        let n = state
            .effect_attempts
            .entry(event_id.clone())
            .or_default()
            .entry(rule_name.clone())
            .or_insert(0);
        *n = n.saturating_add(1);
    }
    started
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

/// The evidence of a passed `use_check`: the command and its trimmed standard output, at most
/// 1,000 bytes (`record_use`'s bound).
fn use_check_evidence(command: &str, stdout: &str) -> String {
    let out = stdout.trim();
    let text = if out.is_empty() {
        format!("use_check: {command}; exit 0")
    } else {
        format!("use_check: {command}; exit 0; stdout: {out}")
    };
    truncate_utf8(&text, USE_EVIDENCE_MAX_BYTES)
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
/// object of exactly one of the two kinds `store` and `command`, with no other member. A `store`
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
        _ => return Err("kind".to_owned()),
    };
    if let Some(k) = o.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(format!("unknown_member_{k}"));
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

/// The words `systemd-run` is called with for a `command` use check's `argv`: a transient unit
/// outside the stage sandbox that waits, pipes its output, is collected, and keeps the file system
/// read-only (`ProtectSystem=strict`, `ReadOnlyPaths=/`, a private `/tmp`, no new privileges),
/// bound to `USE_CHECK_SECONDS` (`specs/ap/orchestrate.md` R21). No shell reads `argv`.
pub fn use_check_unit_args(argv: &[String]) -> Vec<String> {
    let runtime = format!("RuntimeMaxSec={USE_CHECK_SECONDS}");
    let mut words = args(&[
        "--wait",
        "--pipe",
        "--collect",
        "--quiet",
        "-p",
        "ProtectSystem=strict",
        "-p",
        "ReadOnlyPaths=/",
        "-p",
        "PrivateTmp=yes",
        "-p",
        "NoNewPrivileges=yes",
        "-p",
        &runtime,
        "--",
    ]);
    words.extend(argv.iter().cloned());
    words
}

/// The `unit:used` effect of `rule` on `event` (`specs/ap/orchestrate.md` R21): reads the unit of
/// the event's `unit`, skips a unit already used, not merged or done, or whose use names nothing,
/// runs its typed `use_check` (a store read matched at a JSON pointer, or a command in a transient
/// read-only systemd unit) or matches the event's closed `run` of that unit whose state is `ok`,
/// skips a free-text use, refuses a malformed `use_check` (`invalid_use_check`) without running it,
/// and applies `record_use` with request id `request_id` as role `lead`.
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
    let evidence =
        if let Some(text) = use_check_command(use_text).or_else(|| use_check_command(notes)) {
            let Ok(check) = parse_use_check(text) else {
                return EffectOutcome::Failed("invalid_use_check".to_owned(), false);
            };
            match check {
                UseCheck::Command { argv } => match run_use_check_unit(sys, &argv) {
                    Ok(stdout) => use_check_evidence(text, &stdout),
                    Err(reason) => return EffectOutcome::Failed(reason, false),
                },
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
        } else if let Some(run) = nonempty("run") {
            match store_get_fields(sys, store_dir, "run", &run) {
                Ok(Some(r))
                    if r["unit"]["native_key"] == unit.as_str()
                        && r["status"] == "closed"
                        && r["state"] == "ok" =>
                {
                    format!("run: {run}")
                }
                Ok(_) => return skipped("run_not_matching"),
                Err(failed) => return failed,
            }
        } else {
            return skipped("free_text_use");
        };
    let actor = crate::store::Actor {
        agent: "ap-orchestrate",
        session: &rule.name,
        role: UNIT_USED_ROLE,
    };
    let body = crate::store::body(
        &actor,
        "record_use",
        request_id.to_owned(),
        json!({"unit": crate::host::id("unit", &unit), "evidence": evidence}),
    );
    match store_effect_call(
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
    }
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
        "current" | "installed" => {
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

/// Asks the door for `deliver_run` as the rule engine (`specs/ap/door.md` R14) after reading the
/// record as it stands: the record's digest before the request, and whether the service was
/// already running (its run may predate the merge, so one more delivery follows it).
fn deliver_request(
    sys: &mut impl System,
) -> Result<(Option<String>, bool), crate::door::DeliverError> {
    let st = crate::door::deliver_state(sys).map_err(crate::door::DeliverError::Failed)?;
    crate::door::deliver_run(sys, &crate::door::Caller::RULE_ENGINE)?;
    Ok((st.record.as_deref().map(sha256_hex), st.running))
}

/// The `deliver:run` effect of `rule` on a `unit_merged` event (`specs/ap/orchestrate.md` R22):
/// with a delivery pending, the event is folded into it (`coalesced`); else the door is asked to
/// start the delivery service, which this tick does not wait for (`requested`).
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
        return EffectOutcome::Applied("coalesced".to_owned());
    }
    match deliver_request(sys) {
        Ok((before, running)) => {
            state.deliver_run = Some(DeliverPending {
                rule: rule.name.clone(),
                event: event.id.clone(),
                coalesced: Vec::new(),
                again: running,
                pass: 1,
                requested: true,
                requested_epoch: epoch,
                before,
                retries: 0,
                terminal: None,
                finding_tries: 0,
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

/// Follows the one pending delivery of `deliver:run` (`specs/ap/orchestrate.md` R22); true when the
/// state changed. While the service runs, or its start may still be queued, nothing changes. An
/// ended delivery is classified by `classify_deliver`: a success that installed the engine alone
/// asks for the second pass at once; another success concludes (`delivered`); a transient end is
/// asked again on the next tick, at most `max_retries` times, then left to `ap-deliver.timer`; a
/// terminal end opens (or sees again, or reopens) its finding, emits `deliver_terminal` into the
/// inbox and records `effect_failed` with the `notify:local` fallback. A concluded delivery into
/// which a later event was folded is followed by a new one.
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
                let fresh = st.record.as_deref().map(sha256_hex) != p.before;
                let class = if !fresh {
                    if epoch
                        < p.requested_epoch
                            .saturating_add(DELIVER_START_GRACE_SECONDS)
                    {
                        return false;
                    }
                    DeliverClass::Terminal(match st.exit {
                        Some(n) if n != 0 => format!("no_record:exit_{n}"),
                        _ => "no_record".to_owned(),
                    })
                } else {
                    classify_deliver(st.exit, st.record.as_deref().unwrap_or_default())
                };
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
                        if engine && p.pass == 1 && rule.enabled {
                            p.pass = 2;
                            p.retries = 0;
                            p.requested = false;
                            request_now = true;
                        } else {
                            return deliver_conclude(sys, state, &rule, p, epoch, ts, counters);
                        }
                    }
                    DeliverClass::Transient(code) => {
                        if rule.enabled && p.retries < rule.effective_max_retries() {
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
                        return deliver_conclude(sys, state, &rule, p, epoch, ts, counters);
                    }
                    DeliverClass::Terminal(reason) => {
                        // A record left unchanged is an earlier delivery's: none of its members.
                        let record = st.record.as_deref().filter(|_| fresh);
                        p.terminal = Some(deliver_terminal_of(&p, reason, record));
                    }
                }
            }
        }
    }
    if request_now {
        if !rule.enabled {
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
        match deliver_request(sys) {
            Ok((before, running)) => {
                p.requested = true;
                p.requested_epoch = epoch;
                p.before = before;
                p.again |= running;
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
    let Some(term) = p.terminal.clone() else {
        state.deliver_run = Some(p);
        return true;
    };
    let finding = match deliver_finding(sys, store_dir, &rule, &term) {
        Ok(key) => Ok(key),
        Err(EffectOutcome::Failed(_, true)) if p.finding_tries < rule.effective_max_retries() => {
            p.finding_tries = p.finding_tries.saturating_add(1);
            state.deliver_run = Some(p);
            return true;
        }
        Err(EffectOutcome::Failed(code, _)) => Err(code),
        Err(_) => Err("finding_not_opened".to_owned()),
    };
    let key = finding.as_ref().ok().cloned();
    let id = format!("deliver-terminal:{}", term.digest);
    if !state.inbox.iter().any(|e| e.id == id) {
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
    deliver_conclude(sys, state, &rule, p, epoch, ts, counters)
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

/// Concludes the pending delivery `p`: a later event folded into it starts a new one (asked at
/// once) while the rule is enabled, else nothing is pending.
fn deliver_conclude(
    sys: &mut impl System,
    state: &mut DurableState,
    rule: &AutomationRule,
    p: DeliverPending,
    epoch: u64,
    ts: &str,
    counters: &mut TickCounters,
) -> bool {
    state.deliver_run = None;
    if !(p.again && rule.enabled) {
        return true;
    }
    let event = p.coalesced.last().cloned().unwrap_or(p.event);
    let next = DeliverPending {
        rule: rule.name.clone(),
        event: event.clone(),
        coalesced: Vec::new(),
        again: false,
        pass: 1,
        requested: false,
        requested_epoch: epoch,
        before: None,
        retries: 0,
        terminal: None,
        finding_tries: 0,
    };
    match deliver_request(sys) {
        Ok((before, running)) => {
            state.deliver_run = Some(DeliverPending {
                requested: true,
                before,
                again: running,
                ..next
            });
            deliver_record(
                state,
                counters,
                &event,
                &rule.name,
                "deliver_requested",
                "again",
                ts,
            );
        }
        // Asked again on the next tick, within the rule's retries.
        Err(_) => state.deliver_run = Some(next),
    }
    true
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
        role: DELIVER_FINDING_ROLE,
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
    let store_str = store_dir.to_string_lossy();
    let mut cmd_args = args(command);
    cmd_args.extend(args(&["--sql-store", store_str.as_ref()]));
    let again = |code: &str| EffectOutcome::Failed(code.to_owned(), true);
    let mut tries = 0usize;
    loop {
        let reply = sys
            .call("ont", &cmd_args, body, 30_000)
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

/// The fields of the head of one object by `ont get`, each the value or null; `None` when the store
/// does not hold it (its refusal `unavailable`).
fn store_get_fields(
    sys: &mut impl System,
    store_dir: &Path,
    kind: &str,
    key: &str,
) -> Result<Option<Value>, EffectOutcome> {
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
    Ok(Some(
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
    ))
}

/// Runs one `command` use check (`specs/ap/orchestrate.md` R21, Design 11.7 K6) on the host,
/// outside the stage sandbox, as a transient systemd unit (`use_check_unit_args`): `argv` is
/// executed directly, never through a shell. Its standard output when it exits 0, else the reason:
/// `use_check_exit_<n>`, `use_check_killed`, `use_check_timeout` (the call's bound passed) or
/// `transient_unit_failed` (`systemd-run` could not be called).
fn run_use_check_unit(sys: &mut impl System, argv: &[String]) -> Result<String, String> {
    let words = use_check_unit_args(argv);
    let within = (USE_CHECK_SECONDS + 30) * 1_000;
    match sys.call("systemd-run", &words, &Value::Null, within) {
        Ok(r) if r.success && r.exit == Some(0) => {
            Ok(String::from_utf8_lossy(&r.stdout).into_owned())
        }
        Ok(r) => Err(match r.exit {
            Some(n) => format!("use_check_exit_{n}"),
            None => "use_check_killed".to_owned(),
        }),
        Err(f) if is_call_timeout(&f) => Err("use_check_timeout".to_owned()),
        Err(_) => Err("transient_unit_failed".to_owned()),
    }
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
    let store_str = store_dir.to_string_lossy();
    let (mut cmd_args, body) = match source {
        UseCheckSource::Function(name) => {
            (args(&["fn", name]), json!({ "parameters": check_args }))
        }
        UseCheckSource::View(name) => (
            args(&["render"]),
            json!({ "view": name, "args": check_args }),
        ),
    };
    cmd_args.extend(args(&["--sql-store", store_str.as_ref()]));
    let again = |code: &str| EffectOutcome::Failed(code.to_owned(), true);
    let within = (USE_CHECK_SECONDS + 30) * 1_000;
    let mut tries = 0usize;
    let v = loop {
        let reply = sys.call("ont", &cmd_args, &body, within).map_err(|f| {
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
    let active_urgent_rules: BTreeSet<String> = state
        .rules
        .values()
        .filter(|r| r.enabled && r.event_kind == "finding_urgent")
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
            state
                .rules
                .get(rule_name)
                .is_some_and(|r| r.enabled && r.event_kind == *kind)
        });
        if rules_set.len() != before {
            changed = true;
        }
        !rules_set.is_empty()
    });
    if retain_active_event_rule_markers(&mut state.cooldown_skipped_events, &state.rules, false) {
        changed = true;
    }
    if retain_active_event_rule_markers(&mut state.not_executed_events, &state.rules, true) {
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
    require_legacy: bool,
) -> bool {
    let mut changed = false;
    map.retain(|event_id, rules_set| {
        let before = rules_set.len();
        rules_set.retain(|rule_name| {
            let Some(rule) = rules.get(rule_name) else {
                return false;
            };
            if !rule.enabled {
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
        if rule.event_kind != event_kind || !rule.enabled || rule.effect_action != "notify:local" {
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
            let key = event
                .payload
                .get("finding")
                .and_then(Value::as_str)
                .unwrap_or(&event.id);
            let kind = event
                .payload
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("finding");
            let detector = event
                .payload
                .get("detector")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let summary = event
                .payload
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("");
            if summary.is_empty() {
                format!("[urgent] {key} ({kind}/{detector})")
            } else {
                format!("[urgent] {key} ({kind}/{detector}): {summary}")
            }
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
            let oldest: Vec<&str> = event
                .payload
                .get("oldest_act")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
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
            format!(
                "quota_weekly_low: {} {} {pct}% left, resets {}",
                text("runtime"),
                text("account"),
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
        _ => {
            if let Some(t) = event
                .payload
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                t.to_owned()
            } else if let Some(s) = event
                .payload
                .get("summary")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                format!("{}: {s}", event.event_kind)
            } else {
                format!("{}: {}", event.event_kind, event.id)
            }
        }
    }
}

fn ont_dispatch_call(
    sys: &mut impl System,
    store_dir: &Path,
    subcommand: &str,
    body: &Value,
) -> Result<Value, String> {
    let store_str = store_dir.to_string_lossy();
    let cmd_args = args(&[subcommand, "--sql-store", store_str.as_ref()]);
    let mut tries = 0usize;
    loop {
        let reply = sys
            .call_env("ont", &cmd_args, body, 30_000, &[("ONT_ROLE", "dispatch")])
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

fn field_str(fields: &Map<String, Value>, name: &str) -> Option<String> {
    let entry = fields.get(name)?;
    if let Some(s) = entry.as_str() {
        return Some(s.to_owned());
    }
    if entry.get("kind").and_then(Value::as_str) == Some("value") {
        return entry
            .get("value")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    if entry.get("kind").is_none() {
        return entry
            .get("value")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    None
}

fn search_findings(
    sys: &mut impl System,
    store_dir: &Path,
    where_clause: Value,
) -> Result<Vec<FindingSummary>, String> {
    let mut q = json!({"object_type": "finding", "where": where_clause, "limit": 100});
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
            found.push(FindingSummary {
                key: key.to_owned(),
                severity: field_str(fields, "severity").unwrap_or_default(),
                kind: field_str(fields, "kind").unwrap_or_default(),
                detector: field_str(fields, "detector").unwrap_or_default(),
                summary: field_str(fields, "summary").unwrap_or_default(),
                first_seen_at: field_str(fields, "first_seen_at").unwrap_or_default(),
            });
        }
        match &r["continuation"] {
            Value::Null => return Ok(found),
            c if c == &q["continuation"] => return Err("store_answer_unreadable".to_owned()),
            c => q["continuation"] = c.clone(),
        }
    }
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

/// CLI entrypoint for `ap orchestrate <start|step|signal|emit|rule|tick|status> [--state-dir <dir>] [--store <dir>]`.
pub fn cli(argv: &[OsString]) -> ExitCode {
    let Some(sub) = argv.first().and_then(|s| s.to_str()) else {
        return emit_err(&OrchestrateError::new(
            "usage",
            "args",
            "expected subcommand: start, step, signal, emit, rule, tick, status",
        ));
    };
    let opts = match parse_cli_options(&argv[1..]) {
        Ok(o) => o,
        Err(e) => return emit_err(&e),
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
        "status" => match orch.status() {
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
        _ => emit_err(&OrchestrateError::new(
            "usage",
            "args",
            "unknown orchestrate subcommand",
        )),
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
            &mut |_: &mut DurableState, _: &AutomationRule, _: &InboxEvent, _: &str| {
                EffectOutcome::Skipped("not_called".to_owned())
            },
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
}
