//! Reads of `heads` and `history`, and the fold of history rows into whole
//! observations.
use crate::{Refusal, Store, db, to_u64};
use ont_core::schema::SchemaPin;
use ont_core::{Change, Coverage, Knowledge, Lineage, Observation, Scope};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::collections::BTreeMap;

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
    let retracted = match retracted {
        0 => false,
        1 => true,
        _ => return Err(Refusal::store_failure()),
    };
    let fields: BTreeMap<String, Knowledge> = decode(&fields)?;
    if fields.keys().any(String::is_empty) || (retracted && !fields.is_empty()) {
        return Err(Refusal::store_failure());
    }
    Ok(Some(Head {
        object_type: object_type.to_string(),
        key: key.to_string(),
        fields,
        revision,
        sequence,
        scope: decode_scope(&scope, domain)?,
        retracted,
    }))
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
        let connection = self.connection(domain)?;
        let mut stmt = db(connection.prepare(
            "SELECT h.sequence,h.revision,h.source_revision,h.observed_at,h.fresh_until,h.change,h.supersedes,h.coverage,h.fields,h.lineage,h.ingested_at,h.schema_version,s.sha256 FROM history h JOIN schema_installs s ON s.version=h.schema_version WHERE h.type=?1 AND h.key=?2 ORDER BY h.sequence",
        ))?;
        type Raw = (
            i64,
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
        let raw = db(stmt.query_map(params![object_type, key], |r| {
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
            ))
        }))?;
        let mut rows = Vec::new();
        for r in raw {
            let (
                sequence,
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
            ): Raw = db(r)?;
            rows.push(HistoryRow {
                sequence,
                object_type: object_type.to_string(),
                key: key.to_string(),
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
            });
        }
        // Every folded observation must validate.
        if fold(&rows).iter().any(|o| o.validate().is_err()) {
            return Err(Refusal::store_failure());
        }
        Ok(rows)
    }
}
