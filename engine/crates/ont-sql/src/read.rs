//! Reads of `heads` and `history`, and the fold of history rows into whole
//! observations.
use crate::select::{
    SelectRefusal, SelectRows, run_select as select_run, types_read as select_types,
};
use crate::{Refusal, Store, db, to_i64, to_u64};
use ont_core::schema::{FunctionDef, JsonType, Schema, SchemaPin, valid_name};
use ont_core::{Change, Coverage, Knowledge, Lineage, Observation, Scope};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// One row of `history`: the change of one edit against the state before it.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryRow {
    pub sequence: i64,
    pub object_type: String,
    pub key: String,
    pub revision: String,
    pub source_revision: String,
    pub observed_at: u64,
    pub fresh_until: u64,
    pub change: Change,
    pub supersedes: Option<String>,
    pub coverage: Coverage,
    /// `Some` sets a property, `None` removes it.
    pub changes: BTreeMap<String, Option<Knowledge>>,
    pub lineage: Lineage,
    pub ingested_at: u64,
    pub schema: SchemaPin,
}

/// One row of `heads`: the whole field map of an object's latest edit.
#[derive(Debug, Clone, PartialEq)]
pub struct Head {
    pub object_type: String,
    pub key: String,
    pub fields: BTreeMap<String, Knowledge>,
    pub revision: String,
    pub sequence: i64,
    pub scope: Scope,
    pub retracted: bool,
}

/// Admission metadata of one `heads` row without decoding its `fields`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadAccess {
    pub key: String,
    pub scope: Scope,
    pub retracted: bool,
}

/// One row of the `object_<type>` view joined with `heads`, `history`, and
/// `schema_installs`.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectViewRow {
    pub key: String,
    pub scope: Scope,
    pub fields: BTreeMap<String, Knowledge>,
    pub coverage: Coverage,
    pub fresh_until: u64,
    pub schema: SchemaPin,
}

/// Which indexed expression of a property a [`CandidatePushdown`] compares,
/// and how its values are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushdownForm {
    /// The `native_key` of a reference (the `_nk` index).
    Ref,
    /// A string, decimal or date.
    Text,
    /// An integer or timestamp, in decimal digits.
    Integer,
    /// A boolean, `0` or `1`.
    Boolean,
}

/// One necessary `eq` or `in` leaf pushed to PostgreSQL (`specs/ont/read-sql.md` R46).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushdownTerm {
    /// Declared equality / `in` property name (validated schema identifier).
    pub property: String,
    /// The JSON type the declaration gives a value of `property`.
    pub json_type: JsonType,
    /// The indexed expression of `property` compared with `values`.
    pub form: PushdownForm,
    /// The values one of which `property` holds, written as `form` says.
    pub values: Vec<String>,
}

/// Optional R6-preserving predicate pushdown hint for
/// [`DomainRead::object_view_projected_page`]: narrows scanned live heads to a
/// sound superset of the narrowed `search` and `render` candidates for
/// necessary `eq` / `in` leaves on indexed reference or scalar properties while
/// Rust post-verification keeps exact parity (`specs/ont/read-sql.md` R46).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidatePushdown {
    /// Current query timestamp (`ctx.now`).
    pub now_unix: u64,
    /// Necessary equality / `in` terms in filter order (nonempty, at most 4 terms).
    pub terms: Vec<PushdownTerm>,
}

/// Source provenance of the latest `schema_installs` row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallProvenance {
    pub source_repository: Option<String>,
    pub source_commit: Option<String>,
    pub source_path: Option<String>,
}

/// Filter for [`DomainRead::action_log_page`]: rows newest first
/// (`ORDER BY seq DESC`), defaulting to `outcome='applied'` when `outcome` is
/// `None`, optionally bounded by `before_seq` (`<` unless `inclusive` is true),
/// `action_id`, `(object_type, key)`, `action_type`, `outcome`,
/// `param_intent_key` (`parameters->'intent'->>'native_key'`, JSON string only),
/// `since` (`submitted_at >= since`), and `until` (`submitted_at < until`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActionLogQuery {
    pub before_seq: Option<i64>,
    pub inclusive: bool,
    pub action_id: Option<String>,
    pub object: Option<(String, String)>,
    pub action_type: Option<String>,
    pub outcome: Option<String>,
    pub param_intent_key: Option<String>,
    pub since: Option<u64>,
    pub until: Option<u64>,
}

/// One applied row of `action_log` returned by [`DomainRead::action_log_page`].
#[derive(Debug, Clone, PartialEq)]
pub struct AppliedAction {
    pub seq: i64,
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
    pub functions: Value,
}

/// Filter for [`DomainRead::refused_actions_page`]: refused rows newest first
/// (`ORDER BY seq DESC`), optionally bounded by `before_seq` (`<` unless
/// `inclusive` is true), requiring a non-null `request_id`, and filtered by
/// `action_type`, `param_intent_key` (JSON string equality on
/// `parameters->'intent'->>'native_key'`), `since` (`submitted_at >= since`),
/// and `until` (`submitted_at < until`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefusedActionsQuery {
    pub before_seq: Option<i64>,
    pub inclusive: bool,
    pub require_request_id: bool,
    pub action_type: Option<String>,
    pub param_intent_key: Option<String>,
    pub since: Option<u64>,
    pub until: Option<u64>,
}

/// One refused row of `action_log` returned by [`DomainRead::refused_actions_page`].
#[derive(Debug, Clone, PartialEq)]
pub struct RefusedAction {
    pub seq: i64,
    pub action_type: String,
    pub domain: String,
    pub schema_version: u64,
    pub actor: Value,
    pub submitted_at: u64,
    pub parameters: Value,
    pub basis: Value,
    pub code: Option<String>,
    pub failed: Option<Value>,
    pub request_id: Option<String>,
}

/// Fold history rows into whole observations: from an empty map, apply each
/// row's changes and push its observation with the whole map.
pub fn fold(rows: &[HistoryRow]) -> Vec<Observation> {
    let mut state: BTreeMap<String, Knowledge> = BTreeMap::new();
    rows.iter()
        .map(|row| {
            for (name, change) in &row.changes {
                match change {
                    Some(k) => {
                        state.insert(name.clone(), k.clone());
                    }
                    None => {
                        state.remove(name);
                    }
                }
            }
            Observation {
                revision: row.revision.clone(),
                source_revision: row.source_revision.clone(),
                observed_at: row.observed_at,
                fresh_until: row.fresh_until,
                change: row.change.clone(),
                supersedes: row.supersedes.clone(),
                coverage: row.coverage.clone(),
                fields: state.clone(),
                lineage: row.lineage.clone(),
            }
        })
        .collect()
}

pub(crate) fn decode<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T, Refusal> {
    serde_json::from_str(raw).map_err(|_| Refusal::store_failure())
}
pub(crate) fn decode_word<T: serde::de::DeserializeOwned>(word: String) -> Result<T, Refusal> {
    serde_json::from_value(Value::String(word)).map_err(|_| Refusal::store_failure())
}
pub(crate) fn word<T: serde::Serialize>(value: &T) -> Result<String, Refusal> {
    match serde_json::to_value(value) {
        Ok(Value::String(s)) => Ok(s),
        _ => Err(Refusal::store_failure()),
    }
}

/// A stored scope must be a valid `Scope::Domain` of this file's domain.
fn decode_scope(raw: &str, domain: &str) -> Result<Scope, Refusal> {
    let scope: Scope = decode(raw)?;
    match &scope {
        Scope::Domain { domain: d, .. } if d == domain && scope.validate().is_ok() => Ok(scope),
        _ => Err(Refusal::store_failure()),
    }
}

fn decode_retracted(value: i64) -> Result<bool, Refusal> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Refusal::store_failure()),
    }
}

fn limit_i64(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

/// The head row of an object, decoded; a row that does not decode is `store_failure`.
pub(crate) fn read_head(
    connection: &Connection,
    domain: &str,
    object_type: &str,
    key: &str,
) -> Result<Option<Head>, Refusal> {
    let row: Option<(String, String, i64, String, i64)> = db(connection
        .query_row(
            "SELECT fields,revision,sequence,scope,retracted FROM heads WHERE type=?1 AND key=?2",
            params![object_type, key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional())?;
    let Some((fields, revision, sequence, scope, retracted)) = row else {
        return Ok(None);
    };
    head_of(
        domain,
        object_type,
        key,
        (fields, revision, sequence, scope, retracted),
    )
    .map(Some)
}

/// The columns `fields`, `revision`, `sequence`, `scope` and `retracted` of a
/// `heads` row, as read.
type HeadRaw = (String, String, i64, String, i64);

/// One head decoded from its row: fields with an empty name, a retracted head
/// with fields, or a scope not of `domain` is `store_failure`.
fn head_of(domain: &str, object_type: &str, key: &str, raw: HeadRaw) -> Result<Head, Refusal> {
    let (fields, revision, sequence, scope, retracted) = raw;
    let retracted = decode_retracted(retracted)?;
    let fields: BTreeMap<String, Knowledge> = decode(&fields)?;
    if fields.keys().any(String::is_empty) || (retracted && !fields.is_empty()) {
        return Err(Refusal::store_failure());
    }
    Ok(Head {
        object_type: object_type.to_string(),
        key: key.to_string(),
        fields,
        revision,
        sequence,
        scope: decode_scope(&scope, domain)?,
        retracted,
    })
}

/// Admission metadata of an object's head without reading or decoding `fields`.
pub(crate) fn read_head_access(
    connection: &Connection,
    domain: &str,
    object_type: &str,
    key: &str,
) -> Result<Option<HeadAccess>, Refusal> {
    let row: Option<(String, i64)> = db(connection
        .query_row(
            "SELECT scope,retracted FROM heads WHERE type=?1 AND key=?2",
            params![object_type, key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional())?;
    let Some((scope, retracted)) = row else {
        return Ok(None);
    };
    Ok(Some(HeadAccess {
        key: key.to_string(),
        scope: decode_scope(&scope, domain)?,
        retracted: decode_retracted(retracted)?,
    }))
}

/// Heads of `object_type` in key order (retracted included), without reading `fields`.
pub(crate) fn read_scan_heads(
    connection: &Connection,
    domain: &str,
    object_type: &str,
    after_key: Option<&str>,
    limit: usize,
) -> Result<Vec<HeadAccess>, Refusal> {
    let limit = limit_i64(limit);
    let (sql, args): (&str, Vec<SqlValue>) = match after_key {
        Some(after) => (
            "SELECT key,scope,retracted FROM heads WHERE type=?1 AND key>?2 ORDER BY key LIMIT ?3",
            vec![
                SqlValue::Text(object_type.to_string()),
                SqlValue::Text(after.to_string()),
                SqlValue::Integer(limit),
            ],
        ),
        None => (
            "SELECT key,scope,retracted FROM heads WHERE type=?1 ORDER BY key LIMIT ?2",
            vec![
                SqlValue::Text(object_type.to_string()),
                SqlValue::Integer(limit),
            ],
        ),
    };
    let mut stmt = db(connection.prepare(sql))?;
    let raw = db(stmt.query_map(params_from_iter(args), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    }))?;
    let mut out = Vec::new();
    for row in raw {
        let (key, scope, retracted) = db(row)?;
        out.push(HeadAccess {
            key,
            scope: decode_scope(&scope, domain)?,
            retracted: decode_retracted(retracted)?,
        });
    }
    Ok(out)
}

/// Non-retracted keys of `object_type` in key order, up to `limit`.
pub(crate) fn read_live_keys(
    connection: &Connection,
    object_type: &str,
    limit: usize,
) -> Result<Vec<String>, Refusal> {
    let mut stmt = db(connection
        .prepare("SELECT key FROM heads WHERE type=?1 AND retracted=0 ORDER BY key LIMIT ?2"))?;
    let raw = db(stmt.query_map(params![object_type, limit_i64(limit)], |r| {
        r.get::<_, String>(0)
    }))?;
    let mut out = Vec::new();
    for row in raw {
        out.push(db(row)?);
    }
    Ok(out)
}

/// One page of `object_<object_type>` joined with `heads`, `history`, and
/// `schema_installs`, in key order.
pub(crate) fn read_object_view_page(
    connection: &Connection,
    domain: &str,
    object_type: &str,
    after_key: Option<&str>,
    limit: usize,
) -> Result<Vec<ObjectViewRow>, Refusal> {
    if !valid_name(object_type) {
        return Err(Refusal::store_failure());
    }
    let limit = limit_i64(limit);
    let (sql, args) = match after_key {
        Some(after) => (
            format!(
                "SELECT o._key, o._scope, hd.fields, hi.coverage, hi.fresh_until, hi.schema_version, s.sha256 \
                 FROM \"object_{object_type}\" o JOIN heads hd ON hd.sequence=o._sequence \
                 JOIN history hi ON hi.sequence=o._sequence \
                 JOIN schema_installs s ON s.version=hi.schema_version \
                 WHERE o._key > ?1 ORDER BY o._key LIMIT ?2"
            ),
            vec![SqlValue::Text(after.to_string()), SqlValue::Integer(limit)],
        ),
        None => (
            format!(
                "SELECT o._key, o._scope, hd.fields, hi.coverage, hi.fresh_until, hi.schema_version, s.sha256 \
                 FROM \"object_{object_type}\" o JOIN heads hd ON hd.sequence=o._sequence \
                 JOIN history hi ON hi.sequence=o._sequence \
                 JOIN schema_installs s ON s.version=hi.schema_version \
                 ORDER BY o._key LIMIT ?1"
            ),
            vec![SqlValue::Integer(limit)],
        ),
    };
    let mut stmt = db(connection.prepare(&sql))?;
    let raw = db(stmt.query_map(params_from_iter(args), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, String>(6)?,
        ))
    }))?;
    let mut out = Vec::new();
    for row in raw {
        let (key, scope, fields, coverage, fresh_until, version, sha256) = db(row)?;
        out.push(ObjectViewRow {
            key,
            scope: decode_scope(&scope, domain)?,
            fields: decode(&fields)?,
            coverage: decode_word(coverage)?,
            fresh_until: to_u64(fresh_until)?,
            schema: SchemaPin {
                domain: domain.to_string(),
                version: to_u64(version)?,
                sha256,
            },
        });
    }
    Ok(out)
}

/// Provenance of the latest `schema_installs` row.
pub(crate) fn read_latest_install_provenance(
    connection: &Connection,
) -> Result<InstallProvenance, Refusal> {
    db(connection.query_row(
        "SELECT source_repository,source_commit,source_path FROM schema_installs ORDER BY version DESC LIMIT 1",
        [],
        |r| {
            Ok(InstallProvenance {
                source_repository: r.get(0)?,
                source_commit: r.get(1)?,
                source_path: r.get(2)?,
            })
        },
    ))
}

/// Filtered page of `action_log` rows, newest first (defaults to `outcome='applied'`).
pub(crate) fn read_action_log_page(
    connection: &Connection,
    query: &ActionLogQuery,
    limit: usize,
) -> Result<Vec<AppliedAction>, Refusal> {
    let mut sql = String::from(
        "SELECT seq,action_id,action_type,domain,schema_domain,schema_version,actor,submitted_at,parameters,basis,edits,outcome,functions \
         FROM action_log WHERE ",
    );
    let mut args = Vec::new();
    match query.outcome.as_deref() {
        None | Some("applied") => sql.push_str("outcome='applied'"),
        Some(outcome) => {
            args.push(SqlValue::Text(outcome.to_string()));
            sql.push_str(&format!("outcome = ?{}", args.len()));
        }
    }
    if let Some(bound) = query.before_seq {
        args.push(SqlValue::Integer(bound));
        let op = if query.inclusive { "<=" } else { "<" };
        sql.push_str(&format!(" AND seq {op} ?{}", args.len()));
    }
    if let Some(action_id) = &query.action_id {
        args.push(SqlValue::Text(action_id.clone()));
        sql.push_str(&format!(" AND action_id = ?{}", args.len()));
    }
    if let Some(action_type) = &query.action_type {
        args.push(SqlValue::Text(action_type.clone()));
        sql.push_str(&format!(" AND action_type = ?{}", args.len()));
    }
    if let Some(since) = query.since {
        let Ok(since_i64) = i64::try_from(since) else {
            return Ok(Vec::new());
        };
        args.push(SqlValue::Integer(since_i64));
        sql.push_str(&format!(" AND submitted_at >= ?{}", args.len()));
    }
    if let Some(until) = query.until
        && let Ok(until_i64) = i64::try_from(until)
    {
        args.push(SqlValue::Integer(until_i64));
        sql.push_str(&format!(" AND submitted_at < ?{}", args.len()));
    }
    if let Some(intent_key) = &query.param_intent_key {
        args.push(SqlValue::Text(intent_key.clone()));
        sql.push_str(&format!(
            " AND json_type(parameters, '$.intent.native_key') = 'text' AND json_extract(parameters, '$.intent.native_key') = ?{}",
            args.len()
        ));
    }
    if let Some((object_type, key)) = &query.object {
        args.push(SqlValue::Text(object_type.clone()));
        args.push(SqlValue::Text(key.clone()));
        sql.push_str(&format!(
            " AND seq IN (SELECT e.action_seq FROM action_edits e JOIN history h ON h.sequence = e.history_sequence WHERE h.type = ?{} AND h.key = ?{})",
            args.len() - 1,
            args.len()
        ));
    }
    args.push(SqlValue::Integer(limit_i64(limit)));
    sql.push_str(&format!(" ORDER BY seq DESC LIMIT ?{}", args.len()));
    let mut stmt = db(connection.prepare(&sql))?;
    let raw = db(stmt.query_map(params_from_iter(args), |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, i64>(7)?,
            r.get::<_, String>(8)?,
            r.get::<_, String>(9)?,
            r.get::<_, String>(10)?,
            r.get::<_, String>(11)?,
            r.get::<_, String>(12)?,
        ))
    }))?;
    let mut out = Vec::new();
    for row in raw {
        let (
            seq,
            action_id,
            action_type,
            domain,
            schema_domain,
            schema_version,
            actor,
            submitted_at,
            parameters,
            basis,
            edits,
            outcome,
            functions,
        ) = db(row)?;
        out.push(AppliedAction {
            seq,
            action_id: action_id.unwrap_or_default(),
            action_type,
            domain,
            schema_domain,
            schema_version: to_u64(schema_version)?,
            actor: decode(&actor)?,
            submitted_at: to_u64(submitted_at)?,
            parameters: decode(&parameters)?,
            basis: decode(&basis)?,
            edits: decode(&edits)?,
            outcome,
            functions: decode(&functions)?,
        });
    }
    Ok(out)
}

/// Filtered page of refused `action_log` rows, newest first.
pub(crate) fn read_refused_actions_page(
    connection: &Connection,
    query: &RefusedActionsQuery,
    limit: usize,
) -> Result<Vec<RefusedAction>, Refusal> {
    let mut sql = String::from(
        "SELECT seq,action_type,domain,schema_version,actor,submitted_at,parameters,basis,code,failed,request_id \
         FROM action_log WHERE outcome='refused'",
    );
    let mut args = Vec::new();
    if let Some(bound) = query.before_seq {
        args.push(SqlValue::Integer(bound));
        let op = if query.inclusive { "<=" } else { "<" };
        sql.push_str(&format!(" AND seq {op} ?{}", args.len()));
    }
    if query.require_request_id {
        sql.push_str(" AND request_id IS NOT NULL");
    }
    if let Some(action_type) = &query.action_type {
        args.push(SqlValue::Text(action_type.clone()));
        sql.push_str(&format!(" AND action_type = ?{}", args.len()));
    }
    if let Some(since) = query.since {
        let Ok(since_i64) = i64::try_from(since) else {
            return Ok(Vec::new());
        };
        args.push(SqlValue::Integer(since_i64));
        sql.push_str(&format!(" AND submitted_at >= ?{}", args.len()));
    }
    if let Some(until) = query.until
        && let Ok(until_i64) = i64::try_from(until)
    {
        args.push(SqlValue::Integer(until_i64));
        sql.push_str(&format!(" AND submitted_at < ?{}", args.len()));
    }
    if let Some(intent_key) = &query.param_intent_key {
        args.push(SqlValue::Text(intent_key.clone()));
        sql.push_str(&format!(
            " AND json_type(parameters, '$.intent.native_key') = 'text' AND json_extract(parameters, '$.intent.native_key') = ?{}",
            args.len()
        ));
    }
    args.push(SqlValue::Integer(limit_i64(limit)));
    sql.push_str(&format!(" ORDER BY seq DESC LIMIT ?{}", args.len()));
    let mut stmt = db(connection.prepare(&sql))?;
    let raw = db(stmt.query_map(params_from_iter(args), |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, Option<String>>(8)?,
            r.get::<_, Option<String>>(9)?,
            r.get::<_, Option<String>>(10)?,
        ))
    }))?;
    let mut out = Vec::new();
    for row in raw {
        let (
            seq,
            action_type,
            domain,
            schema_version,
            actor,
            submitted_at,
            parameters,
            basis,
            code,
            failed,
            request_id,
        ) = db(row)?;
        let failed = failed.as_deref().map(decode).transpose()?;
        out.push(RefusedAction {
            seq,
            action_type,
            domain,
            schema_version: to_u64(schema_version)?,
            actor: decode(&actor)?,
            submitted_at: to_u64(submitted_at)?,
            parameters: decode(&parameters)?,
            basis: decode(&basis)?,
            code,
            failed,
            request_id,
        });
    }
    Ok(out)
}

/// The highest `seq` of an applied `action_log` row, none when no action applied.
pub(crate) fn read_last_applied_seq(connection: &Connection) -> Result<Option<u64>, Refusal> {
    let seq: Option<i64> = db(connection.query_row(
        "SELECT MAX(seq) FROM action_log WHERE outcome='applied'",
        [],
        |r| r.get(0),
    ))?;
    seq.map(to_u64).transpose()
}

impl Store {
    /// An object's head, a retracted one too (`retracted: true`).
    pub fn head(
        &self,
        domain: &str,
        object_type: &str,
        key: &str,
    ) -> Result<Option<Head>, Refusal> {
        read_head(self.connection(domain)?, domain, object_type, key)
    }

    /// An object's history rows in `sequence` order; empty for an unknown object.
    pub fn history(
        &self,
        domain: &str,
        object_type: &str,
        key: &str,
    ) -> Result<Vec<HistoryRow>, Refusal> {
        read_history(self.connection(domain)?, domain, object_type, key)
    }
}

/// The columns of a history row, with its install's sha256.
const ROW_SQL: &str = "SELECT h.sequence,h.type,h.key,h.revision,h.source_revision,h.observed_at,h.fresh_until,h.change,h.supersedes,h.coverage,h.fields,h.lineage,h.ingested_at,h.schema_version,s.sha256 FROM history h JOIN schema_installs s ON s.version=h.schema_version";

/// Run a `ROW_SQL` query and decode each row.
fn query_history_rows(
    connection: &Connection,
    domain: &str,
    sql: &str,
    values: impl rusqlite::Params,
) -> Result<Vec<HistoryRow>, Refusal> {
    let mut stmt = db(connection.prepare(sql))?;
    let raw = db(stmt.query_map(values, |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
            r.get(8)?,
            r.get(9)?,
            r.get(10)?,
            r.get(11)?,
            r.get(12)?,
            r.get(13)?,
            r.get(14)?,
        ))
    }))?;
    let mut rows = Vec::new();
    for r in raw {
        rows.push(history_row(domain, db(r)?)?);
    }
    Ok(rows)
}

/// The columns of `ROW_SQL`, as read.
type HistoryRaw = (
    i64,
    String,
    String,
    String,
    String,
    i64,
    i64,
    String,
    Option<String>,
    String,
    String,
    String,
    i64,
    i64,
    String,
);

/// One history row decoded from the columns of `ROW_SQL`.
fn history_row(domain: &str, raw: HistoryRaw) -> Result<HistoryRow, Refusal> {
    let (
        sequence,
        object_type,
        key,
        revision,
        source_revision,
        observed_at,
        fresh_until,
        change,
        supersedes,
        coverage,
        changes,
        lineage,
        ingested_at,
        schema_version,
        sha256,
    ) = raw;
    Ok(HistoryRow {
        sequence,
        object_type,
        key,
        revision,
        source_revision,
        observed_at: to_u64(observed_at)?,
        fresh_until: to_u64(fresh_until)?,
        change: decode_word(change)?,
        supersedes,
        coverage: decode_word(coverage)?,
        changes: decode(&changes)?,
        lineage: decode(&lineage)?,
        ingested_at: to_u64(ingested_at)?,
        schema: SchemaPin {
            domain: domain.to_string(),
            version: to_u64(schema_version)?,
            sha256,
        },
    })
}

/// The history rows a `WHERE` clause over `h` selects, decoded, in `sequence` order.
fn rows_where(
    connection: &Connection,
    domain: &str,
    condition: &str,
    values: impl rusqlite::Params,
) -> Result<Vec<HistoryRow>, Refusal> {
    query_history_rows(
        connection,
        domain,
        &format!("{ROW_SQL} WHERE {condition} ORDER BY h.sequence"),
        values,
    )
}

/// One page of `history` rows in descending `sequence` order, optionally
/// strictly below `before_seq`.
pub(crate) fn read_history_page(
    connection: &Connection,
    domain: &str,
    before_seq: Option<i64>,
    limit: usize,
) -> Result<Vec<HistoryRow>, Refusal> {
    let limit = limit_i64(limit);
    match before_seq {
        Some(seq) => query_history_rows(
            connection,
            domain,
            &format!("{ROW_SQL} WHERE h.sequence < ?1 ORDER BY h.sequence DESC LIMIT ?2"),
            params![seq, limit],
        ),
        None => query_history_rows(
            connection,
            domain,
            &format!("{ROW_SQL} ORDER BY h.sequence DESC LIMIT ?1"),
            params![limit],
        ),
    }
}

/// An object's history rows in `sequence` order, every folded observation
/// validated; empty for an unknown object.
pub(crate) fn read_history(
    connection: &Connection,
    domain: &str,
    object_type: &str,
    key: &str,
) -> Result<Vec<HistoryRow>, Refusal> {
    let rows = rows_where(
        connection,
        domain,
        "h.type=?1 AND h.key=?2",
        params![object_type, key],
    )?;
    // Every folded observation must validate.
    if fold(&rows).iter().any(|o| o.validate().is_err()) {
        return Err(Refusal::store_failure());
    }
    Ok(rows)
}

/// A read snapshot of one domain's file (`specs/ont/read-sql.md` R4): a
/// read-only connection inside one DEFERRED transaction, rolled back on drop.
pub struct Snapshot {
    connection: Connection,
    domain: String,
    immutable: bool,
}
impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = self.connection.execute_batch("ROLLBACK");
    }
}
impl Snapshot {
    /// Begin the transaction; its first read is the file's latest install,
    /// which must be `pin`, else `store_busy` (another install came between).
    pub(crate) fn begin(
        connection: Connection,
        domain: &str,
        pin: Option<&SchemaPin>,
        immutable: bool,
    ) -> Result<Self, Refusal> {
        db(connection.execute_batch("BEGIN DEFERRED"))?;
        let snapshot = Snapshot {
            connection,
            domain: domain.to_string(),
            immutable,
        };
        let latest: Option<(i64, String)> = db(snapshot
            .connection
            .query_row(
                "SELECT version,sha256 FROM schema_installs ORDER BY version DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional())?;
        let same = match (latest, pin) {
            (Some((version, sha256)), Some(pin)) => {
                to_i64(pin.version)? == version && pin.sha256 == sha256
            }
            _ => false,
        };
        if !same {
            return Err(Refusal::new("store_busy"));
        }
        Ok(snapshot)
    }

    /// Whether this snapshot's connection was opened with `immutable=1`
    /// (`specs/ont/store-sql.md` R41).
    pub fn is_immutable(&self) -> bool {
        self.immutable
    }

    /// An object's head, a retracted one too (`retracted: true`).
    pub fn head(&self, object_type: &str, key: &str) -> Result<Option<Head>, Refusal> {
        read_head(&self.connection, &self.domain, object_type, key)
    }

    /// An object's history rows in `sequence` order; empty for an unknown object.
    pub fn history(&self, object_type: &str, key: &str) -> Result<Vec<HistoryRow>, Refusal> {
        read_history(&self.connection, &self.domain, object_type, key)
    }

    /// The history row of a head: the row with its `sequence`, of its object
    /// and revision; none is `store_failure`.
    pub fn head_row(&self, head: &Head) -> Result<HistoryRow, Refusal> {
        read_head_row(&self.connection, &self.domain, head)
    }

    /// The connection, for SQL over the domain's views inside this snapshot.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// The applied rows of the file's `action_log` (`specs/ont/store-sql.md`
    /// R29); refused rows are not counted.
    pub fn action_count(&self) -> Result<usize, Refusal> {
        count_applied(&self.connection)
    }

    /// The `action_log` row of `action_id` (`specs/ont/store-sql.md` R30).
    pub fn find_action(&self, action_id: &str) -> Result<Option<LoggedAction>, Refusal> {
        read_logged(&self.connection, action_id)
    }

    /// The highest `seq` of an applied `action_log` row in this snapshot,
    /// none when no action applied (`specs/ont/store-sql.md` R36).
    pub fn last_applied_seq(&self) -> Result<Option<u64>, Refusal> {
        read_last_applied_seq(&self.connection)
    }
}

/// Backend-agnostic reads of one domain that both a snapshot and a write
/// transaction answer (`specs/ont/store-sql.md` R28).
pub trait DomainRead {
    /// An object's head, a retracted one too (`retracted: true`).
    fn head(&self, object_type: &str, key: &str) -> Result<Option<Head>, Refusal>;
    /// An object's history rows in `sequence` order; empty for an unknown object.
    fn history(&self, object_type: &str, key: &str) -> Result<Vec<HistoryRow>, Refusal>;
    /// The history row of a head: the row with its `sequence`, of its object
    /// and revision; none is `store_failure`.
    fn head_row(&self, head: &Head) -> Result<HistoryRow, Refusal>;
    /// The heads of `keys` (`(object_type, key)` pairs, at most
    /// [`HEADS_BY_KEYS_MAX`], more refused before any read) in their order,
    /// each with its history row as `head_row` answers it, none for an
    /// unknown object, a pair's own refusal in its slot; one statement a
    /// call (`specs/ont/store-sql.md` R43).
    fn heads_by_keys(&self, keys: &[(&str, &str)]) -> Result<Vec<HeadWithRow>, Refusal>;
    /// Admission metadata (`scope`, `retracted`) of one head without decoding `fields`.
    fn head_access(&self, object_type: &str, key: &str) -> Result<Option<HeadAccess>, Refusal>;
    /// Heads of `object_type` in key order (retracted included), after `after_key`, up to `limit`.
    fn scan_heads(
        &self,
        object_type: &str,
        after_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<HeadAccess>, Refusal>;
    /// Non-retracted keys of `object_type` in key order, up to `limit`.
    fn live_keys(&self, object_type: &str, limit: usize) -> Result<Vec<String>, Refusal>;
    /// One page of `object_<object_type>` joined with `heads`, `history`, and
    /// `schema_installs`, after `after_key`, in key order, up to `limit`.
    fn object_view_page(
        &self,
        object_type: &str,
        after_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ObjectViewRow>, Refusal>;
    /// One page of live heads of `object_type` after `after_key`, projecting
    /// only `props` into `ObjectViewRow::fields` when the backend supports it.
    /// When `pushdown` is `Some`, a backend may narrow scanned rows to a sound
    /// R6-preserving superset; callers still retain full Rust post-verification.
    /// Returns `Ok(None)` when no projected fast path is implemented.
    fn object_view_projected_page(
        &self,
        _object_type: &str,
        _after_key: Option<&str>,
        _limit: usize,
        _props: &[&str],
        _pushdown: Option<&CandidatePushdown>,
    ) -> Result<Option<Vec<ObjectViewRow>>, Refusal> {
        Ok(None)
    }
    /// Source provenance of the latest `schema_installs` row.
    fn latest_install_provenance(&self) -> Result<InstallProvenance, Refusal>;
    /// One page of `history` rows in descending `sequence` order, optionally below `before_seq`.
    fn history_page(
        &self,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<HistoryRow>, Refusal>;
    /// Filtered page of applied `action_log` rows, newest first, up to `limit`.
    fn action_log_page(
        &self,
        query: &ActionLogQuery,
        limit: usize,
    ) -> Result<Vec<AppliedAction>, Refusal>;
    /// Filtered page of refused `action_log` rows, newest first, up to `limit`.
    fn refused_actions_page(
        &self,
        query: &RefusedActionsQuery,
        limit: usize,
    ) -> Result<Vec<RefusedAction>, Refusal>;
    /// The object types whose views a SQL function reads (`specs/ont/fn.md` R41).
    fn types_read(
        &self,
        schema: &Schema,
        def: &FunctionDef,
    ) -> Result<BTreeSet<String>, SelectRefusal>;
    /// Run a SQL function SELECT over the domain's views (`specs/ont/store-sql.md` R33-R35).
    fn run_select(
        &self,
        schema: &Schema,
        def: &FunctionDef,
        args: &BTreeMap<String, Value>,
        now: u64,
    ) -> Result<SelectRows, SelectRefusal>;
    /// The applied rows of `action_log` (R29); refused rows are not counted.
    fn action_count(&self) -> Result<usize, Refusal>;
    /// The `action_log` row of `action_id` (R30).
    fn find_action(&self, action_id: &str) -> Result<Option<LoggedAction>, Refusal>;
    /// The highest `seq` of an applied `action_log` row, none when no action applied (R36, R37).
    fn last_applied_seq(&self) -> Result<Option<u64>, Refusal>;
}

impl DomainRead for Snapshot {
    fn head(&self, object_type: &str, key: &str) -> Result<Option<Head>, Refusal> {
        Snapshot::head(self, object_type, key)
    }
    fn history(&self, object_type: &str, key: &str) -> Result<Vec<HistoryRow>, Refusal> {
        Snapshot::history(self, object_type, key)
    }
    fn head_row(&self, head: &Head) -> Result<HistoryRow, Refusal> {
        Snapshot::head_row(self, head)
    }
    fn heads_by_keys(&self, keys: &[(&str, &str)]) -> Result<Vec<HeadWithRow>, Refusal> {
        read_heads_by_keys(&self.connection, &self.domain, keys)
    }
    fn head_access(&self, object_type: &str, key: &str) -> Result<Option<HeadAccess>, Refusal> {
        read_head_access(&self.connection, &self.domain, object_type, key)
    }
    fn scan_heads(
        &self,
        object_type: &str,
        after_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<HeadAccess>, Refusal> {
        read_scan_heads(
            &self.connection,
            &self.domain,
            object_type,
            after_key,
            limit,
        )
    }
    fn live_keys(&self, object_type: &str, limit: usize) -> Result<Vec<String>, Refusal> {
        read_live_keys(&self.connection, object_type, limit)
    }
    fn object_view_page(
        &self,
        object_type: &str,
        after_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ObjectViewRow>, Refusal> {
        read_object_view_page(
            &self.connection,
            &self.domain,
            object_type,
            after_key,
            limit,
        )
    }
    fn latest_install_provenance(&self) -> Result<InstallProvenance, Refusal> {
        read_latest_install_provenance(&self.connection)
    }
    fn history_page(
        &self,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<HistoryRow>, Refusal> {
        read_history_page(&self.connection, &self.domain, before_seq, limit)
    }
    fn action_log_page(
        &self,
        query: &ActionLogQuery,
        limit: usize,
    ) -> Result<Vec<AppliedAction>, Refusal> {
        read_action_log_page(&self.connection, query, limit)
    }
    fn refused_actions_page(
        &self,
        query: &RefusedActionsQuery,
        limit: usize,
    ) -> Result<Vec<RefusedAction>, Refusal> {
        read_refused_actions_page(&self.connection, query, limit)
    }
    fn types_read(
        &self,
        schema: &Schema,
        def: &FunctionDef,
    ) -> Result<BTreeSet<String>, SelectRefusal> {
        select_types(&self.connection, schema, def)
    }
    fn run_select(
        &self,
        schema: &Schema,
        def: &FunctionDef,
        args: &BTreeMap<String, Value>,
        now: u64,
    ) -> Result<SelectRows, SelectRefusal> {
        select_run(&self.connection, schema, def, args, now)
    }
    fn action_count(&self) -> Result<usize, Refusal> {
        Snapshot::action_count(self)
    }
    fn find_action(&self, action_id: &str) -> Result<Option<LoggedAction>, Refusal> {
        Snapshot::find_action(self, action_id)
    }
    fn last_applied_seq(&self) -> Result<Option<u64>, Refusal> {
        Snapshot::last_applied_seq(self)
    }
}

/// The history row of a head, by its `sequence`; it must be of the head's
/// object and revision, else `store_failure`.
pub(crate) fn read_head_row(
    connection: &Connection,
    domain: &str,
    head: &Head,
) -> Result<HistoryRow, Refusal> {
    let mut rows = rows_where(connection, domain, "h.sequence=?1", params![head.sequence])?;
    match rows.pop() {
        Some(row) if rows.is_empty() && row_of(head, &row) => Ok(row),
        _ => Err(Refusal::store_failure()),
    }
}

/// Whether `row` is the history row of `head`: of its object and revision.
fn row_of(head: &Head, row: &HistoryRow) -> bool {
    row.object_type == head.object_type && row.key == head.key && row.revision == head.revision
}

/// At most this many `(object_type, key)` pairs a `heads_by_keys` call reads
/// (`specs/ont/store-sql.md` R43); more is refused before any read.
pub const HEADS_BY_KEYS_MAX: usize = 1000;

/// The answer of one pair of `heads_by_keys`: the head (a retracted one too)
/// with its history row as `head_row` answers it, none for an unknown
/// object, or the refusal that pair alone would get.
pub type HeadWithRow = Result<Option<(Head, HistoryRow)>, Refusal>;

/// The heads of `keys` with their history rows, in the order of `keys`, by
/// one statement (`specs/ont/store-sql.md` R43): the pairs bound as a
/// `VALUES` list joined to `heads`, `history` and `schema_installs`.
pub(crate) fn read_heads_by_keys(
    connection: &Connection,
    domain: &str,
    keys: &[(&str, &str)],
) -> Result<Vec<HeadWithRow>, Refusal> {
    if keys.len() > HEADS_BY_KEYS_MAX {
        return Err(Refusal::new("limit_too_large"));
    }
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let values = (0..keys.len())
        .map(|i| format!("({i},?{},?{})", 2 * i + 1, 2 * i + 2))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "WITH k(i,t,ky) AS (VALUES {values}) \
         SELECT k.i,hd.fields,hd.revision,hd.sequence,hd.scope,hd.retracted,\
         h.sequence,h.type,h.key,h.revision,h.source_revision,h.observed_at,h.fresh_until,\
         h.change,h.supersedes,h.coverage,h.fields,h.lineage,h.ingested_at,h.schema_version,\
         s.sha256 \
         FROM k CROSS JOIN heads hd ON hd.type=k.t AND hd.key=k.ky \
         LEFT JOIN history h ON h.sequence=hd.sequence \
         LEFT JOIN schema_installs s ON s.version=h.schema_version"
    );
    let mut stmt = db(connection.prepare(&sql))?;
    let bound = keys.iter().flat_map(|(t, k)| [*t, *k]);
    let raw = db(stmt.query_map(params_from_iter(bound), |r| {
        (0..21)
            .map(|c| r.get::<_, SqlValue>(c))
            .collect::<rusqlite::Result<Vec<SqlValue>>>()
    }))?;
    let mut slots: Vec<Option<HeadWithRow>> = (0..keys.len()).map(|_| None).collect();
    for r in raw {
        let cells = db(r)?;
        let slot = match cells.first() {
            Some(SqlValue::Integer(i)) => usize::try_from(*i).ok(),
            _ => None,
        };
        let Some((slot, (object_type, key))) =
            slot.and_then(|i| Some((slots.get_mut(i)?, keys.get(i)?)))
        else {
            return Err(Refusal::store_failure());
        };
        // A second row for one pair cannot be (`heads` and `history` keys).
        *slot = Some(match slot {
            Some(_) => Err(Refusal::store_failure()),
            None => head_with_row(domain, object_type, key, &cells),
        });
    }
    Ok(slots
        .into_iter()
        .map(|slot| slot.unwrap_or(Ok(None)))
        .collect())
}

/// One row of `read_heads_by_keys` decoded as `head` then `head_row` would.
fn head_with_row(domain: &str, object_type: &str, key: &str, cells: &[SqlValue]) -> HeadWithRow {
    let text = |c: usize| match cells.get(c) {
        Some(SqlValue::Text(s)) => Ok(s.clone()),
        _ => Err(Refusal::store_failure()),
    };
    let int = |c: usize| match cells.get(c) {
        Some(SqlValue::Integer(i)) => Ok(*i),
        _ => Err(Refusal::store_failure()),
    };
    let head = head_of(
        domain,
        object_type,
        key,
        (text(1)?, text(2)?, int(3)?, text(4)?, int(5)?),
    )?;
    let supersedes = match cells.get(14) {
        Some(SqlValue::Null) => None,
        Some(SqlValue::Text(s)) => Some(s.clone()),
        _ => return Err(Refusal::store_failure()),
    };
    let row = history_row(
        domain,
        (
            int(6)?,
            text(7)?,
            text(8)?,
            text(9)?,
            text(10)?,
            int(11)?,
            int(12)?,
            text(13)?,
            supersedes,
            text(15)?,
            text(16)?,
            text(17)?,
            int(18)?,
            int(19)?,
            text(20)?,
        ),
    )?;
    if !row_of(&head, &row) {
        return Err(Refusal::store_failure());
    }
    Ok(Some((head, row)))
}

/// One row of `action_log` found by its action id (`specs/ont/store-sql.md` R30).
#[derive(Debug, Clone, PartialEq)]
pub struct LoggedAction {
    pub seq: i64,
    pub domain: String,
    pub action_id: String,
    pub action_type: String,
    pub schema_version: u64,
    pub actor: Value,
    pub submitted_at: u64,
    pub parameters: Value,
    pub basis: Value,
    pub edits: Value,
    pub request_id: Option<String>,
}

/// `SELECT COUNT(*)` of the applied rows of `action_log`.
pub(crate) fn count_applied(connection: &Connection) -> Result<usize, Refusal> {
    let n: i64 = db(connection.query_row(
        "SELECT COUNT(*) FROM action_log WHERE outcome='applied'",
        [],
        |r| r.get(0),
    ))?;
    usize::try_from(n).map_err(|_| Refusal::store_failure())
}

/// The row of `action_id`, decoded; a column that does not decode is
/// `store_failure`.
pub(crate) fn read_logged(
    connection: &Connection,
    action_id: &str,
) -> Result<Option<LoggedAction>, Refusal> {
    type Raw = (
        i64,
        String,
        String,
        String,
        i64,
        String,
        i64,
        String,
        String,
        String,
        Option<String>,
    );
    let raw: Option<Raw> = db(connection
        .query_row(
            "SELECT seq,domain,action_id,action_type,schema_version,actor,submitted_at,parameters,basis,edits,request_id FROM action_log WHERE action_id=?1",
            params![action_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                ))
            },
        )
        .optional())?;
    let Some((
        seq,
        row_domain,
        id,
        action_type,
        schema_version,
        actor,
        submitted_at,
        parameters,
        basis,
        edits,
        request_id,
    )) = raw
    else {
        return Ok(None);
    };
    Ok(Some(LoggedAction {
        seq,
        domain: row_domain,
        action_id: id,
        action_type,
        schema_version: to_u64(schema_version)?,
        actor: decode(&actor)?,
        submitted_at: to_u64(submitted_at)?,
        parameters: decode(&parameters)?,
        basis: decode(&basis)?,
        edits: decode(&edits)?,
        request_id,
    }))
}
