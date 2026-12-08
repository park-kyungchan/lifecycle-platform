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

use crate::host::LIMIT;
use crate::run::stamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};

/// Default persistent directory for orchestrator WAL and state snapshot.
pub const DEFAULT_STATE_DIR: &str = "/var/lib/agent-platform/orchestrator";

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
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/'))
}

/// Durable orchestrator handle rooted at `state_dir`.
pub struct Orchestrator {
    state_dir: PathBuf,
}

impl Orchestrator {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
        }
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    fn state_path(&self) -> PathBuf {
        self.state_dir.join("state.json")
    }

    fn ledger_path(&self) -> PathBuf {
        self.state_dir.join("ledger.jsonl")
    }

    fn lock_path(&self) -> PathBuf {
        self.state_dir.join("orchestrate.lock")
    }

    fn ensure_dir(&self) -> Result<(), OrchestrateError> {
        fs::create_dir_all(&self.state_dir).map_err(|_| {
            OrchestrateError::new("io_error", "state_dir", "cannot create state directory")
        })
    }

    fn acquire_lock(&self) -> Result<File, OrchestrateError> {
        self.ensure_dir()?;
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.lock_path())
            .map_err(|_| OrchestrateError::new("io_error", "lock", "cannot open lock file"))?;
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
        self.ensure_dir()?;
        let mut line = serde_json::to_vec(event).map_err(|_| {
            OrchestrateError::new("io_error", "ledger", "cannot serialize ledger event")
        })?;
        line.push(b'\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.ledger_path())
            .map_err(|_| OrchestrateError::new("io_error", "ledger", "cannot open ledger.jsonl"))?;
        file.write_all(&line).map_err(|_| {
            OrchestrateError::new("io_error", "ledger", "cannot append to ledger.jsonl")
        })?;
        file.sync_all()
            .map_err(|_| OrchestrateError::new("io_error", "ledger", "cannot sync ledger.jsonl"))?;
        Ok(())
    }

    fn save_state_atomic(&self, state: &DurableState) -> Result<(), OrchestrateError> {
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
                .open(&tmp)
                .map_err(|_| {
                    OrchestrateError::new("io_error", "state", "cannot create temporary state file")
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
        if rule.effect_action.trim().is_empty() || rule.effect_action.len() > 128 {
            return Err(OrchestrateError::new(
                "invalid_input",
                "effect_action",
                "effect_action must be 1..=128 bytes",
            ));
        }
        let _lock = self.acquire_lock()?;
        let mut state = self.load_state()?;
        state.rules.insert(rule.name.clone(), rule.clone());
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

    /// Drain inbox events, deliver matching signals, evaluate Palantir Automate rules with
    /// cooldown & fallback, and preserve L3 session affinity (`specs/ap/orchestrate.md` R2, R6, R7, R8).
    ///
    /// When the inbox has no unprocessed events, performs zero mutations and zero disk writes!
    pub fn tick(&self, now: SystemTime) -> Result<TickReport, OrchestrateError> {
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
        let has_unprocessed = state.inbox.iter().any(|e| !e.processed);
        if !has_unprocessed {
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
        let mut events_processed = 0usize;
        let mut rules_fired = 0usize;
        let mut fallback_fired = 0usize;
        let mut cooldown_skipped = 0usize;
        let mut signals_delivered = 0usize;
        let mut executions = Vec::new();
        let mut new_ledger_events: Vec<SessionEvent> = Vec::new();

        let pending_indices: Vec<usize> = state
            .inbox
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.processed)
            .map(|(i, _)| i)
            .collect();

        for idx in pending_indices {
            let event = state.inbox[idx].clone();
            events_processed += 1;

            // 1. Direct signal delivery from inbox event if matching a WaitingSignal session.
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
                new_ledger_events.push(ev);
                signals_delivered += 1;
            }

            // 2. Evaluate matching Palantir Automate rules in deterministic name order.
            let rule_names: Vec<String> = state.rules.keys().cloned().collect();
            for rule_name in rule_names {
                let Some(rule) = state.rules.get(&rule_name).cloned() else {
                    continue;
                };
                if rule.event_kind != event.event_kind {
                    continue;
                }
                if !rule.enabled {
                    continue;
                }
                if !rule.condition.matches(&event.payload) {
                    continue;
                }
                // Check cooldown window.
                if let Some(last) = rule.last_fired_at
                    && rule.cooldown_seconds > 0
                    && epoch < last.saturating_add(rule.cooldown_seconds)
                {
                    let exec = RuleExecution {
                        event_id: event.id.clone(),
                        rule: rule.name.clone(),
                        status: "cooldown_skipped".to_owned(),
                        action: rule.effect_action.clone(),
                        at: ts.clone(),
                    };
                    cooldown_skipped += 1;
                    state.rule_runs.push(exec.clone());
                    executions.push(exec);
                    continue;
                }

                // Attempt primary effect action; on failure, invoke fallback_action if declared.
                let effect_failed = event
                    .payload
                    .get("simulate_effect_failure")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || rule.effect_action.starts_with("fail:");

                if effect_failed {
                    if let Some(fallback) = &rule.fallback_action {
                        let exec = RuleExecution {
                            event_id: event.id.clone(),
                            rule: rule.name.clone(),
                            status: "fallback_fired".to_owned(),
                            action: fallback.clone(),
                            at: ts.clone(),
                        };
                        fallback_fired += 1;
                        if let Some(r_mut) = state.rules.get_mut(&rule_name) {
                            r_mut.last_fired_at = Some(epoch);
                        }
                        if let Some(sess_id) = &event.session
                            && let Some(sess) = state.sessions.get_mut(sess_id)
                        {
                            let seq = state.next_seq;
                            state.next_seq += 1;
                            let idem = format!("rule_fallback:{}:{}", event.id, rule.name);
                            let p = json!({
                                "rule": rule.name,
                                "failed_effect": rule.effect_action,
                                "fallback_action": fallback,
                            });
                            let ev = SessionEvent {
                                seq,
                                session: sess_id.clone(),
                                kind: EventKind::Error,
                                idempotency_key: idem.clone(),
                                step_name: fallback.clone(),
                                outcome: "fallback_fired".to_owned(),
                                payload_digest: payload_digest(&p),
                                payload: p,
                                at: ts.clone(),
                            };
                            sess.ledger_seq = seq;
                            sess.updated_at = ts.clone();
                            state
                                .idempotency_index
                                .insert(idempotency_slot(sess_id, &idem), seq);
                            new_ledger_events.push(ev);
                        }
                        state.rule_runs.push(exec.clone());
                        executions.push(exec);
                    } else {
                        let exec = RuleExecution {
                            event_id: event.id.clone(),
                            rule: rule.name.clone(),
                            status: "effect_failed".to_owned(),
                            action: rule.effect_action.clone(),
                            at: ts.clone(),
                        };
                        state.rule_runs.push(exec.clone());
                        executions.push(exec);
                    }
                } else {
                    let exec = RuleExecution {
                        event_id: event.id.clone(),
                        rule: rule.name.clone(),
                        status: "fired".to_owned(),
                        action: rule.effect_action.clone(),
                        at: ts.clone(),
                    };
                    rules_fired += 1;
                    if let Some(r_mut) = state.rules.get_mut(&rule_name) {
                        r_mut.last_fired_at = Some(epoch);
                    }
                    if let Some(sess_id) = &event.session
                        && let Some(sess) = state.sessions.get_mut(sess_id)
                    {
                        let seq = state.next_seq;
                        state.next_seq += 1;
                        let idem = format!("rule_effect:{}:{}", event.id, rule.name);
                        let p = json!({
                            "rule": rule.name,
                            "action": rule.effect_action,
                            "event_id": event.id,
                        });
                        let ev = SessionEvent {
                            seq,
                            session: sess_id.clone(),
                            kind: EventKind::Checkpoint,
                            idempotency_key: idem.clone(),
                            step_name: rule.effect_action.clone(),
                            outcome: "rule_fired".to_owned(),
                            payload_digest: payload_digest(&p),
                            payload: p,
                            at: ts.clone(),
                        };
                        // L3 affinity stays untouched across all rule effects.
                        sess.ledger_seq = seq;
                        sess.updated_at = ts.clone();
                        state
                            .idempotency_index
                            .insert(idempotency_slot(sess_id, &idem), seq);
                        new_ledger_events.push(ev);
                    }
                    state.rule_runs.push(exec.clone());
                    executions.push(exec);
                }
            }

            state.inbox[idx].processed = true;
        }

        for ev in &new_ledger_events {
            self.append_ledger(ev)?;
        }
        self.save_state_atomic(&state)?;

        let (ready, running, waiting) = classify_sessions(&state.sessions);
        Ok(TickReport {
            status: "ok".to_owned(),
            idle: false,
            events_processed,
            rules_fired,
            fallback_fired,
            cooldown_skipped,
            signals_delivered,
            ready_sessions: ready,
            running_sessions: running,
            waiting_sessions: waiting,
            executions,
        })
    }

    /// Read-only status summary (`specs/ap/orchestrate.md` R8).
    pub fn status(&self) -> Result<StatusReport, OrchestrateError> {
        let state = self.load_state()?;
        let ledger = self.load_ledger()?;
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
        })
    }

    /// Return all ledger events currently persisted in `ledger.jsonl`.
    pub fn ledger(&self) -> Result<Vec<SessionEvent>, OrchestrateError> {
        self.load_ledger()
    }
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

fn parse_state_dir(rest: &[OsString]) -> Result<PathBuf, OrchestrateError> {
    match rest {
        [] => Ok(PathBuf::from(DEFAULT_STATE_DIR)),
        [flag, dir] if flag == "--state-dir" => {
            let s = dir.to_str().ok_or_else(|| {
                OrchestrateError::new("invalid_input", "state_dir", "state_dir must be UTF-8")
            })?;
            if s.is_empty() {
                return Err(OrchestrateError::new(
                    "invalid_input",
                    "state_dir",
                    "state_dir must not be empty",
                ));
            }
            Ok(PathBuf::from(s))
        }
        _ => Err(OrchestrateError::new(
            "usage",
            "args",
            "expected optional --state-dir <dir>",
        )),
    }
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
        "usage" | "invalid_input" | "input_too_large" => 2,
        "io_error" | "state_corrupt" | "ledger_corrupt" => 4,
        _ => 3,
    };
    ExitCode::from(code)
}

/// CLI entrypoint for `ap orchestrate <start|step|signal|emit|rule|tick|status> [--state-dir <dir>]`.
pub fn cli(argv: &[OsString]) -> ExitCode {
    let Some(sub) = argv.first().and_then(|s| s.to_str()) else {
        return emit_err(&OrchestrateError::new(
            "usage",
            "args",
            "expected subcommand: start, step, signal, emit, rule, tick, status",
        ));
    };
    let state_dir = match parse_state_dir(&argv[1..]) {
        Ok(d) => d,
        Err(e) => return emit_err(&e),
    };
    let orch = Orchestrator::new(state_dir);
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
