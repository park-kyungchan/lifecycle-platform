//! Reads of `heads` and `history`, and the fold of history rows into whole
//! observations.
use crate::{Refusal, Store, db, to_i64, to_u64};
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
        read_history(self.connection(domain)?, domain, object_type, key)
    }
}

/// The columns of a history row, with its install's sha256.
const ROW_SQL: &str = "SELECT h.sequence,h.type,h.key,h.revision,h.source_revision,h.observed_at,h.fresh_until,h.change,h.supersedes,h.coverage,h.fields,h.lineage,h.ingested_at,h.schema_version,s.sha256 FROM history h JOIN schema_installs s ON s.version=h.schema_version";

/// The history rows a `WHERE` clause over `h` selects, decoded, in `sequence` order.
fn rows_where(
    connection: &Connection,
    domain: &str,
    condition: &str,
    values: impl rusqlite::Params,
) -> Result<Vec<HistoryRow>, Refusal> {
    let mut stmt =
        db(connection.prepare(&format!("{ROW_SQL} WHERE {condition} ORDER BY h.sequence")))?;
    type Raw = (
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
        ): Raw = db(r)?;
        rows.push(HistoryRow {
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
        });
    }
    Ok(rows)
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
        let seq: Option<i64> = db(self.connection.query_row(
            "SELECT MAX(seq) FROM action_log WHERE outcome='applied'",
            [],
            |r| r.get(0),
        ))?;
        seq.map(to_u64).transpose()
    }
}

/// The reads of one domain's file that a snapshot and a write transaction
/// both answer (`specs/ont/store-sql.md` R28).
pub trait DomainRead {
    /// An object's head, a retracted one too (`retracted: true`).
    fn head(&self, object_type: &str, key: &str) -> Result<Option<Head>, Refusal>;
    /// An object's history rows in `sequence` order; empty for an unknown object.
    fn history(&self, object_type: &str, key: &str) -> Result<Vec<HistoryRow>, Refusal>;
    /// The history row of a head: the row with its `sequence`, of its object
    /// and revision; none is `store_failure`.
    fn head_row(&self, head: &Head) -> Result<HistoryRow, Refusal>;
    /// The connection the reads run on.
    fn connection(&self) -> &Connection;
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
    fn connection(&self) -> &Connection {
        Snapshot::connection(self)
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
        Some(row)
            if rows.is_empty()
                && row.object_type == head.object_type
                && row.key == head.key
                && row.revision == head.revision =>
        {
            Ok(row)
        }
        _ => Err(Refusal::store_failure()),
    }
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
