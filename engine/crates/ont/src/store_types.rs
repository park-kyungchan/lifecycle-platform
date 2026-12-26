//! Shared store record types used by `ont`'s readers, indexers and actions
//! over `ont-sql`.
use ont_core::schema::{SchemaPin, Violation};
use ont_core::{Error, Id, Observation, Scope};
use serde_json::Value;
use std::collections::BTreeSet;

/// Largest supported candidate clock; action-created heads never become stale.
pub const NEVER_STALE: u64 = 253_402_300_799;

/// Maximum recent history window copied by get/history, including the head.
pub const MAX_HISTORY_OBSERVATIONS: usize = 100;

/// One observation append targeting an object identity and scope.
#[derive(Debug, Clone, PartialEq)]
pub struct Append {
    pub id: Id,
    pub scope: Scope,
    pub observation: Observation,
}

/// One necessary equality condition, plus properties whose unresolved states
/// must remain visible in the basis.
pub struct CandidateCondition {
    pub property: String,
    pub values: Vec<Value>,
    pub used: BTreeSet<String>,
    pub absent: bool,
    pub has_unresolved: bool,
    /// Whether a used value that no longer fits its whole declaration (an enum
    /// member, a pattern, a bound), and not only its JSON type, keeps the head
    /// a candidate: aggregate excludes and counts such a head whatever the
    /// condition says (`specs/ont/read.md` R89).
    pub fit: bool,
    /// Whether a fresh head of complete coverage on which any necessary
    /// `eq` or `in` leaf is definitely false is no candidate (`search` and
    /// `render`; `specs/ont/read-sql.md` R6).
    pub narrow: bool,
    /// Necessary `eq` / `in` leaves on declared properties reachable from the
    /// root through `all` nodes only, in filter order (excluding `$key`).
    pub necessary: Vec<(String, Vec<Value>)>,
}

/// A store refusal: a stable code, and for `schema_violation` the first
/// violation that caused it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreRefusal {
    pub code: &'static str,
    pub violation: Option<Violation>,
}
impl StoreRefusal {
    pub fn new(code: &'static str) -> Self {
        Self {
            code,
            violation: None,
        }
    }
    pub fn schema(violation: Violation) -> Self {
        Self {
            code: Error::SchemaViolation.code(),
            violation: Some(violation),
        }
    }
    pub fn busy() -> Self {
        Self::new("store_busy")
    }
}
impl From<Error> for StoreRefusal {
    fn from(e: Error) -> Self {
        Self::new(e.code())
    }
}
impl std::fmt::Display for StoreRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.violation {
            Some(v) => write!(f, "{}: {}@{}", self.code, v.code, v.pointer),
            None => f.write_str(self.code),
        }
    }
}
impl std::error::Error for StoreRefusal {}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaObservation {
    pub observation: Observation,
    pub ingested_at: u64,
    pub schema_pin: SchemaPin,
}

/// Admission metadata only: no observation payload or reference values.
#[derive(Debug, Clone, PartialEq)]
pub struct HeadAccess {
    pub id: Id,
    pub scope: Scope,
    pub retracted: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaHead {
    pub id: Id,
    pub scope: Scope,
    pub head: SchemaObservation,
    pub retracted: bool,
    pub schema_pin: SchemaPin,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaHistory {
    /// Rows older than the recent window; counted without loading payloads.
    pub older_omitted: u64,
    /// Over-bound nonhead rows excluded from that window (always 0 on `ont-sql`).
    pub oversized_excluded: u64,
    pub id: Id,
    pub scope: Scope,
    pub head: String,
    pub observations: Vec<SchemaObservation>,
    pub retracted: bool,
    pub schema_pin: SchemaPin,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActionLogEntry {
    pub action_id: String,
    pub action_type: String,
    pub domain: String,
    pub schema_domain: String,
    pub schema_version: u64,
    pub actor: Value,
    pub submitted_at: u64,
    pub parameters: Value,
    pub basis: Value,
    pub edits: Value,
    pub outcome: String,
}

/// The provenance recorded for the latest install of one domain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallProvenance {
    pub repository: Option<String>,
    pub commit: Option<String>,
    pub path: Option<String>,
}
