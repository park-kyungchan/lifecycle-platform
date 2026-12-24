//! The copy of a domain's SQLite file into its PostgreSQL schema and the
//! reconciliation of both (`specs/ont/store-pg.md` R30): the six tables of
//! `store-sql.md` R8 row for row, in one transaction over the DDL of
//! `ddl`, then counts and SHA-256 digests read from each side; and the
//! export back (R41): the six tables of a PostgreSQL schema read in one
//! `REPEATABLE READ READ ONLY` transaction into a new SQLite file.
use crate::ddl::{BASE_TABLES, derived_names, install_ddl, pg_ident, quoted};
use crate::store::{LOCK_TIMEOUT_MS, canonical_json, sha256_hex};
use crate::wire::{
    OID_BOOL, OID_BYTEA, OID_INT8, OID_JSONB, OID_TEXT, PgConfig, PgConn, PgConnectionScope,
    PgParam, PgRow, bytea_bytes, check_pg_connection_policy,
};
use ont_core::schema::{Schema, valid_name};
use ont_sql::Refusal;
use ont_sql::rusqlite::types::{Value as LiteValue, ValueRef};
use ont_sql::rusqlite::{self, Connection};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

/// How a column is sent: `int8`, `text`, `bytea`, `jsonb` or `bool`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Int,
    Text,
    Bytes,
    Json,
    Bool,
}
impl Kind {
    fn oid(self) -> u32 {
        match self {
            Kind::Int => OID_INT8,
            Kind::Text => OID_TEXT,
            Kind::Bytes => OID_BYTEA,
            Kind::Json => OID_JSONB,
            Kind::Bool => OID_BOOL,
        }
    }
}

use Kind::{Bool, Bytes, Int, Json, Text};

/// One table of the copy: its name, its order and its columns.
pub struct Table {
    pub name: &'static str,
    pub order: &'static str,
    pub columns: &'static [(&'static str, Kind)],
}

/// The six tables in the order their references need.
pub const TABLES: [Table; 6] = [
    Table {
        name: "schema_installs",
        order: "version",
        columns: &[
            ("version", Int),
            ("sha256", Text),
            ("bytes", Bytes),
            ("installed_at", Int),
            ("source_repository", Text),
            ("source_commit", Text),
            ("source_path", Text),
            ("principal", Text),
            ("host", Text),
            ("role", Text),
            ("client", Text),
            ("plan_sha256", Text),
            ("request", Text),
        ],
    },
    Table {
        name: "history",
        order: "sequence",
        columns: &[
            ("sequence", Int),
            ("type", Text),
            ("key", Text),
            ("revision", Text),
            ("source_revision", Text),
            ("observed_at", Int),
            ("fresh_until", Int),
            ("change", Text),
            ("supersedes", Text),
            ("coverage", Text),
            ("fields", Json),
            ("lineage", Text),
            ("ingested_at", Int),
            ("schema_version", Int),
        ],
    },
    Table {
        name: "heads",
        order: "type, key",
        columns: &[
            ("type", Text),
            ("key", Text),
            ("fields", Json),
            ("revision", Text),
            ("sequence", Int),
            ("scope", Text),
            ("retracted", Bool),
        ],
    },
    Table {
        name: "action_log",
        order: "seq",
        columns: &[
            ("seq", Int),
            ("action_id", Text),
            ("action_type", Text),
            ("domain", Text),
            ("schema_domain", Text),
            ("schema_version", Int),
            ("actor", Text),
            ("submitted_at", Int),
            ("parameters", Text),
            ("basis", Text),
            ("edits", Text),
            ("outcome", Text),
            ("code", Text),
            ("failed", Text),
            ("request_id", Text),
            ("elapsed_ms", Int),
            ("functions", Text),
        ],
    },
    Table {
        name: "action_edits",
        order: "action_seq, ordinal",
        columns: &[
            ("action_seq", Int),
            ("ordinal", Int),
            ("history_sequence", Int),
        ],
    },
    Table {
        name: "fn_calls",
        order: "seq",
        columns: &[
            ("seq", Int),
            ("function", Text),
            ("kind", Text),
            ("schema_version", Int),
            ("schema_sha256", Text),
            ("text_sha256", Text),
            ("actor", Text),
            ("called_at", Int),
            ("parameters_sha256", Text),
            ("outcome", Text),
            ("code", Text),
            ("answer", Text),
            ("answer_sha256", Text),
            ("elapsed_ms", Int),
            ("action_seq", Int),
        ],
    },
];

/// The identity columns whose sequences continue after the copy.
const IDENTITIES: [(&str, &str); 3] = [
    ("history", "sequence"),
    ("action_log", "seq"),
    ("fn_calls", "seq"),
];
/// The most parameters one INSERT carries.
const MAX_BATCH_PARAMS: usize = 30_000;
/// The most rows one INSERT carries.
const MAX_BATCH_ROWS: usize = 500;

fn failure() -> Refusal {
    Refusal {
        code: "store_failure",
        violations: Vec::new(),
    }
}
fn lite<T>(r: rusqlite::Result<T>) -> Result<T, Refusal> {
    r.map_err(|_| failure())
}

/// The parameter of one SQLite value sent as `kind`; a value of another
/// storage class is `store_failure`.
pub fn param(kind: Kind, value: ValueRef<'_>) -> Result<PgParam, Refusal> {
    let text = |b: &[u8]| String::from_utf8(b.to_vec()).map_err(|_| failure());
    Ok(match (kind, value) {
        (_, ValueRef::Null) => PgParam::null(kind.oid()),
        (Int, ValueRef::Integer(i)) => PgParam::int8(i),
        (Bool, ValueRef::Integer(0)) => PgParam::bool(false),
        (Bool, ValueRef::Integer(1)) => PgParam::bool(true),
        (Text, ValueRef::Text(b)) => PgParam::text(text(b)?),
        (Json, ValueRef::Text(b)) => PgParam::jsonb(text(b)?),
        (Bytes, ValueRef::Blob(b) | ValueRef::Text(b)) => PgParam::bytea(b),
        _ => return Err(failure()),
    })
}

/// Copy the six tables of the domain file `sqlite` (read inside its own
/// transaction by the caller) into the PostgreSQL schema `pg_schema` of
/// `schema` (R30): in one transaction the DDL of `install_ddl`, `TRUNCATE`
/// of the six tables of that schema only (on partitioned `heads`, PG17
/// truncates `heads_default` and every `heads_t_*` partition), every row
/// with its own keys via batched parameterized `INSERT` (PG17 routes
/// `heads` rows to partitions automatically, ordered by `type, key`), and
/// the identity sequences set past the largest key; then `ANALYZE` of the
/// six tables (PG17 recurses into leaf partitions and updates per-partition
/// `stat_ont_*` statistics). The answer is the rows copied by table. With no
/// `reader_role` the DDL grants no reader anything (R14).
#[cfg(feature = "test-wire")]
pub fn copy_domain(
    pg: &mut PgConn,
    sqlite: &Connection,
    schema: &Schema,
    pg_schema: &str,
    reader_role: Option<&str>,
) -> Result<BTreeMap<String, u64>, Refusal> {
    copy_domain_inner(pg, sqlite, schema, pg_schema, reader_role)
}

#[cfg(not(feature = "test-wire"))]
pub(crate) fn copy_domain(
    pg: &mut PgConn,
    sqlite: &Connection,
    schema: &Schema,
    pg_schema: &str,
    reader_role: Option<&str>,
) -> Result<BTreeMap<String, u64>, Refusal> {
    copy_domain_inner(pg, sqlite, schema, pg_schema, reader_role)
}

fn copy_domain_inner(
    pg: &mut PgConn,
    sqlite: &Connection,
    schema: &Schema,
    pg_schema: &str,
    reader_role: Option<&str>,
) -> Result<BTreeMap<String, u64>, Refusal> {
    if !valid_name(pg_schema) {
        return Err(failure());
    }
    pg.assert_schema_allowed(pg_schema)
        .map_err(|e| e.refusal())?;
    check_pg_connection_policy(pg.database(), &schema.domain, pg_schema, Some(schema))
        .map_err(|e| e.refusal())?;
    let ddl = install_ddl(schema, pg.database(), pg_schema, reader_role)?;
    let s = quoted(pg_schema);
    let copied = (|| {
        pg.batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")
            .map_err(|e| e.refusal())?;
        pg.batch_execute(&format!("SET LOCAL lock_timeout = {LOCK_TIMEOUT_MS}"))
            .map_err(|e| e.refusal())?;
        for statement in &ddl {
            pg.batch_execute(statement).map_err(|e| e.refusal())?;
        }
        let all: Vec<String> = BASE_TABLES.iter().map(|t| format!("{s}.{t}")).collect();
        pg.batch_execute(&format!("TRUNCATE {}", all.join(", ")))
            .map_err(|e| e.refusal())?;
        let mut copied = BTreeMap::new();
        for table in &TABLES {
            copied.insert(table.name.to_string(), copy_table(pg, sqlite, &s, table)?);
        }
        for (table, column) in IDENTITIES {
            pg.query(
                &format!("SELECT setval(pg_get_serial_sequence($1, $2), (SELECT coalesce(max({column}), 0) + 1 FROM {s}.{table}), false)"),
                &[PgParam::text(format!("{s}.{table}")), PgParam::text(column)],
            )
            .map_err(|e| e.refusal())?;
        }
        pg.commit().map_err(|e| e.refusal())?;
        Ok(copied)
    })();
    if copied.is_err() && !pg.is_broken() {
        let _ = pg.rollback();
    }
    let copied = copied?;
    let all: Vec<String> = BASE_TABLES.iter().map(|t| format!("{s}.{t}")).collect();
    pg.batch_execute(&format!("ANALYZE {}", all.join(", ")))
        .map_err(|e| e.refusal())?;
    Ok(copied)
}

fn copy_table(
    pg: &mut PgConn,
    sqlite: &Connection,
    s: &str,
    table: &Table,
) -> Result<u64, Refusal> {
    let names: Vec<&str> = table.columns.iter().map(|(n, _)| *n).collect();
    let width = names.len();
    let batch_rows = (MAX_BATCH_PARAMS / width).clamp(1, MAX_BATCH_ROWS);
    let mut stmt = lite(sqlite.prepare(&format!(
        "SELECT {} FROM {} ORDER BY {}",
        names.join(","),
        table.name,
        table.order
    )))?;
    let mut rows = lite(stmt.query([]))?;
    let mut params: Vec<PgParam> = Vec::new();
    let mut count = 0u64;
    let flush = |pg: &mut PgConn, params: &mut Vec<PgParam>| -> Result<(), Refusal> {
        if params.is_empty() {
            return Ok(());
        }
        let values: Vec<String> = params
            .chunks(width)
            .enumerate()
            .map(|(r, _)| {
                let cells: Vec<String> =
                    (1..=width).map(|c| format!("${}", r * width + c)).collect();
                format!("({})", cells.join(","))
            })
            .collect();
        pg.execute(
            &format!(
                "INSERT INTO {s}.{}({}) VALUES {}",
                table.name,
                names.join(","),
                values.join(",")
            ),
            params,
        )
        .map_err(|e| e.refusal())?;
        params.clear();
        Ok(())
    };
    while let Some(row) = lite(rows.next())? {
        for (i, (_, kind)) in table.columns.iter().enumerate() {
            params.push(param(*kind, lite(row.get_ref(i))?)?);
        }
        count += 1;
        if params.len() >= batch_rows * width {
            flush(pg, &mut params)?;
        }
    }
    flush(pg, &mut params)?;
    Ok(count)
}

/// What one side holds: rows by table, the highest key of each identity
/// column (`history.sequence`, `action_log.seq`, `fn_calls.seq`; 0 when
/// the table is empty), the count and digest of the heads of each object
/// type, and the digest of `history` in sequence order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reconciled {
    pub tables: BTreeMap<String, u64>,
    pub sequences: BTreeMap<String, i64>,
    pub heads: BTreeMap<String, (u64, String)>,
    pub history_sha256: String,
}

/// A JSON text parsed, else `store_failure`.
fn parsed(text: &str) -> Result<Value, Refusal> {
    serde_json::from_str(text).map_err(|_| failure())
}

/// The line of one head: `[key, revision, sequence, retracted, fields,
/// scope]` as canonical JSON (members in byte order, compact).
pub fn head_line(
    key: &str,
    revision: &str,
    sequence: i64,
    retracted: bool,
    fields: &str,
    scope: &str,
) -> Result<String, Refusal> {
    Ok(canonical_json(&json!([
        key,
        revision,
        sequence,
        retracted,
        parsed(fields)?,
        parsed(scope)?
    ])))
}

/// The line of one history row: its columns in the order of [`TABLES`],
/// `fields` and `lineage` parsed, as canonical JSON.
pub fn history_line(cells: Vec<Value>) -> String {
    canonical_json(&Value::Array(cells))
}

struct Digests {
    heads: BTreeMap<String, (u64, Vec<u8>)>,
}
impl Digests {
    fn add(&mut self, object_type: &str, line: &str) {
        let entry = self
            .heads
            .entry(object_type.to_string())
            .or_insert((0, Vec::new()));
        entry.0 += 1;
        entry.1.extend_from_slice(line.as_bytes());
        entry.1.push(b'\n');
    }
    fn finish(self) -> BTreeMap<String, (u64, String)> {
        self.heads
            .into_iter()
            .map(|(t, (n, bytes))| (t, (n, sha256_hex(&bytes))))
            .collect()
    }
}

/// The reconciliation of the SQLite side.
pub fn reconcile_sqlite(sqlite: &Connection) -> Result<Reconciled, Refusal> {
    let mut tables = BTreeMap::new();
    for t in BASE_TABLES {
        let n: i64 =
            lite(sqlite.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0)))?;
        tables.insert(t.to_string(), u64::try_from(n).map_err(|_| failure())?);
    }
    let mut sequences = BTreeMap::new();
    for (t, c) in IDENTITIES {
        let n: i64 = lite(sqlite.query_row(
            &format!("SELECT coalesce(max({c}), 0) FROM {t}"),
            [],
            |r| r.get(0),
        ))?;
        sequences.insert(format!("{t}.{c}"), n);
    }
    let mut digests = Digests {
        heads: BTreeMap::new(),
    };
    let mut stmt = lite(sqlite.prepare(
        "SELECT type,key,fields,revision,sequence,scope,retracted FROM heads ORDER BY type,key",
    ))?;
    let mut rows = lite(stmt.query([]))?;
    while let Some(r) = lite(rows.next())? {
        let object_type: String = lite(r.get(0))?;
        let line = head_line(
            &lite(r.get::<_, String>(1))?,
            &lite(r.get::<_, String>(3))?,
            lite(r.get(4))?,
            lite(r.get::<_, i64>(6))? == 1,
            &lite(r.get::<_, String>(2))?,
            &lite(r.get::<_, String>(5))?,
        )?;
        digests.add(&object_type, &line);
    }
    let mut history = Vec::new();
    let mut stmt = lite(sqlite.prepare(
        "SELECT sequence,type,key,revision,source_revision,observed_at,fresh_until,change,supersedes,coverage,fields,lineage,ingested_at,schema_version FROM history ORDER BY sequence",
    ))?;
    let mut rows = lite(stmt.query([]))?;
    while let Some(r) = lite(rows.next())? {
        let mut cells = Vec::with_capacity(14);
        for i in 0..14 {
            cells.push(match lite(r.get_ref(i))? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => json!(n),
                ValueRef::Text(b) => {
                    let t = String::from_utf8(b.to_vec()).map_err(|_| failure())?;
                    if i == 10 || i == 11 {
                        parsed(&t)?
                    } else {
                        Value::String(t)
                    }
                }
                _ => return Err(failure()),
            });
        }
        history.extend_from_slice(history_line(cells).as_bytes());
        history.push(b'\n');
    }
    Ok(Reconciled {
        tables,
        sequences,
        heads: digests.finish(),
        history_sha256: sha256_hex(&history),
    })
}

fn cell(r: &PgRow, i: usize) -> Result<String, Refusal> {
    r.get(i).map(str::to_string).ok_or_else(failure)
}
fn int(r: &PgRow, i: usize) -> Result<i64, Refusal> {
    r.get(i).and_then(|v| v.parse().ok()).ok_or_else(failure)
}

/// The reconciliation of the PostgreSQL side, schema `pg_schema`.
#[cfg(feature = "test-wire")]
pub fn reconcile_pg(pg: &mut PgConn, pg_schema: &str) -> Result<Reconciled, Refusal> {
    reconcile_pg_inner(pg, pg_schema)
}

/// The reconciliation of the PostgreSQL side, schema `pg_schema`.
#[cfg(not(feature = "test-wire"))]
pub(crate) fn reconcile_pg(pg: &mut PgConn, pg_schema: &str) -> Result<Reconciled, Refusal> {
    reconcile_pg_inner(pg, pg_schema)
}

fn reconcile_pg_inner(pg: &mut PgConn, pg_schema: &str) -> Result<Reconciled, Refusal> {
    if !valid_name(pg_schema) {
        return Err(failure());
    }
    pg.assert_schema_allowed(pg_schema)
        .map_err(|e| e.refusal())?;
    let s = quoted(pg_schema);
    let q = |pg: &mut PgConn, sql: &str| pg.query(sql, &[]).map_err(|e| e.refusal());
    let mut tables = BTreeMap::new();
    for t in BASE_TABLES {
        let rows = q(pg, &format!("SELECT count(*) FROM {s}.{t}"))?;
        let n = int(rows.rows.first().ok_or_else(failure)?, 0)?;
        tables.insert(t.to_string(), u64::try_from(n).map_err(|_| failure())?);
    }
    let mut sequences = BTreeMap::new();
    for (t, c) in IDENTITIES {
        let rows = q(pg, &format!("SELECT coalesce(max({c}), 0) FROM {s}.{t}"))?;
        let n = int(rows.rows.first().ok_or_else(failure)?, 0)?;
        sequences.insert(format!("{t}.{c}"), n);
    }
    let mut digests = Digests {
        heads: BTreeMap::new(),
    };
    let rows = q(
        pg,
        &format!(
            "SELECT type,key,fields::text,revision,sequence,scope,retracted FROM {s}.heads ORDER BY type,key"
        ),
    )?;
    for r in &rows.rows {
        let line = head_line(
            &cell(r, 1)?,
            &cell(r, 3)?,
            int(r, 4)?,
            cell(r, 6)? == "t",
            &cell(r, 2)?,
            &cell(r, 5)?,
        )?;
        digests.add(&cell(r, 0)?, &line);
    }
    let rows = q(
        pg,
        &format!(
            "SELECT sequence,type,key,revision,source_revision,observed_at,fresh_until,change,supersedes,coverage,fields::text,lineage,ingested_at,schema_version FROM {s}.history ORDER BY sequence"
        ),
    )?;
    let ints = [0usize, 5, 6, 12, 13];
    let mut history = Vec::new();
    for r in &rows.rows {
        let mut cells = Vec::with_capacity(14);
        for i in 0..14 {
            cells.push(match r.get(i) {
                None => Value::Null,
                Some(_) if ints.contains(&i) => json!(int(r, i)?),
                Some(t) if i == 10 || i == 11 => parsed(t)?,
                Some(t) => Value::String(t.to_string()),
            });
        }
        history.extend_from_slice(history_line(cells).as_bytes());
        history.push(b'\n');
    }
    Ok(Reconciled {
        tables,
        sequences,
        heads: digests.finish(),
        history_sha256: sha256_hex(&history),
    })
}

/// The rows one `FETCH` of the export asks for.
const EXPORT_FETCH: usize = 5000;

/// The SQLite value of one PostgreSQL text cell of `kind`: `int8` as an
/// integer, `bool` as 0 or 1, `bytea` (hex) as a blob, `jsonb` as the
/// compact JSON text of its value, `text` as itself; a cell that does not
/// decode is `store_failure`.
pub fn lite_value(kind: Kind, cell: Option<&str>) -> Result<LiteValue, Refusal> {
    let Some(text) = cell else {
        return Ok(LiteValue::Null);
    };
    Ok(match kind {
        Int => LiteValue::Integer(text.parse().map_err(|_| failure())?),
        Bool => match text {
            "t" => LiteValue::Integer(1),
            "f" => LiteValue::Integer(0),
            _ => return Err(failure()),
        },
        Bytes => LiteValue::Blob(bytea_bytes(text).ok_or_else(failure)?),
        Json => LiteValue::Text(serde_json::to_string(&parsed(text)?).map_err(|_| failure())?),
        Text => LiteValue::Text(text.to_string()),
    })
}

/// The export back (R41): in one `BEGIN ISOLATION LEVEL REPEATABLE READ
/// READ ONLY` transaction of `pg`, every row of the six tables of
/// `pg_schema` (in the order of [`TABLES`], each table in its key order,
/// through a cursor) goes into the SQLite connection `sqlite` inside one
/// transaction of its own over [`ont_sql::SCHEMA`], and the
/// reconciliation of the PostgreSQL side is read in the same snapshot;
/// then both commit. The answer is the rows written by table and that
/// reconciliation. It sends no DDL, `TRUNCATE`, `INSERT` or `COPY` to
/// PostgreSQL. On a failure neither side commits.
#[cfg(feature = "test-wire")]
pub fn export_domain(
    pg: &mut PgConn,
    pg_schema: &str,
    sqlite: &mut Connection,
) -> Result<(BTreeMap<String, u64>, Reconciled), Refusal> {
    export_domain_inner(pg, pg_schema, sqlite)
}

#[cfg(not(feature = "test-wire"))]
pub(crate) fn export_domain(
    pg: &mut PgConn,
    pg_schema: &str,
    sqlite: &mut Connection,
) -> Result<(BTreeMap<String, u64>, Reconciled), Refusal> {
    export_domain_inner(pg, pg_schema, sqlite)
}

fn export_domain_inner(
    pg: &mut PgConn,
    pg_schema: &str,
    sqlite: &mut Connection,
) -> Result<(BTreeMap<String, u64>, Reconciled), Refusal> {
    if !valid_name(pg_schema) {
        return Err(failure());
    }
    pg.assert_schema_allowed(pg_schema)
        .map_err(|e| e.refusal())?;
    let s = quoted(pg_schema);
    let tx = lite(sqlite.transaction())?;
    let read = (|| {
        pg.batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .map_err(|e| e.refusal())?;
        lite(tx.execute_batch(ont_sql::SCHEMA))?;
        let mut written = BTreeMap::new();
        for table in &TABLES {
            written.insert(table.name.to_string(), export_table(pg, &tx, &s, table)?);
        }
        let sums = reconcile_pg(pg, pg_schema)?;
        pg.commit().map_err(|e| e.refusal())?;
        Ok((written, sums))
    })();
    if read.is_err() && !pg.is_broken() {
        let _ = pg.rollback();
    }
    let read = read?;
    ont_sql::restore_views(&tx)?;
    lite(tx.commit())?;
    Ok(read)
}

fn export_table(pg: &mut PgConn, tx: &Connection, s: &str, table: &Table) -> Result<u64, Refusal> {
    let names: Vec<&str> = table.columns.iter().map(|(n, _)| *n).collect();
    let selected: Vec<String> = table
        .columns
        .iter()
        .map(|(n, k)| match k {
            Json => format!("{n}::text"),
            _ => (*n).to_string(),
        })
        .collect();
    pg.batch_execute(&format!(
        "DECLARE ont_export NO SCROLL CURSOR FOR SELECT {} FROM {s}.{} ORDER BY {}",
        selected.join(","),
        table.name,
        table.order
    ))
    .map_err(|e| e.refusal())?;
    let marks: Vec<&str> = names.iter().map(|_| "?").collect();
    let mut insert = lite(tx.prepare(&format!(
        "INSERT INTO {}({}) VALUES ({})",
        table.name,
        names.join(","),
        marks.join(",")
    )))?;
    let mut count = 0u64;
    loop {
        let rows = pg
            .query(&format!("FETCH {EXPORT_FETCH} FROM ont_export"), &[])
            .map_err(|e| e.refusal())?;
        for r in &rows.rows {
            let mut values = Vec::with_capacity(names.len());
            for (i, (_, kind)) in table.columns.iter().enumerate() {
                values.push(lite_value(*kind, r.get(i))?);
            }
            lite(insert.execute(rusqlite::params_from_iter(values)))?;
            count += 1;
        }
        if rows.rows.len() < EXPORT_FETCH {
            break;
        }
    }
    pg.batch_execute("CLOSE ont_export")
        .map_err(|e| e.refusal())?;
    Ok(count)
}

fn elapsed_ms(start: Instant) -> f64 {
    (start.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0
}

/// Two-tier reader verification (R14, R30):
/// - Tier 1: connects via `PgConn::connect_checked` with
///   `PgConnectionScope::Domain { domain, pg_schema, schema }`, enforcing
///   zero-PII policy, `SET search_path = ''`, `SELECT current_database()`,
///   and `allowed_schemas` WITHOUT querying `schema_installs` as the reader
///   role (preserving R14 SQLSTATE `42501` for restricted readers such as
///   `corpus_reader` and `kcpalantir_ro`).
/// - Tier 2: verifies `SELECT count(*)` on `view` succeeds and `SELECT 1`
///   on every table in `denied_tables` returns SQLSTATE `42501`.
pub fn reader_check_schema(
    config: &PgConfig,
    domain: &str,
    pg_schema: &str,
    schema: Option<&Schema>,
    view: &str,
    denied_tables: &[&str],
) -> (Value, bool) {
    let role = config.user.as_str();
    if !valid_name(pg_schema) || !valid_name(view) || denied_tables.iter().any(|t| !valid_name(t)) {
        return (
            json!({"role": role, "connect": "store_failure: invalid identifier"}),
            false,
        );
    }
    let mut conn = match PgConn::connect_checked(
        config,
        PgConnectionScope::Domain {
            domain,
            pg_schema,
            schema,
        },
    ) {
        Ok(c) => c,
        Err(e) => {
            return (json!({"role": role, "connect": e.to_string()}), false);
        }
    };
    if let Err(e) = conn.assert_schema_allowed(pg_schema) {
        return (json!({"role": role, "connect": e.to_string()}), false);
    }
    let s = quoted(pg_schema);
    let view_q = quoted(&pg_ident(view));
    let mut out = Map::new();
    out.insert("role".into(), json!(role));
    let read = conn.query(&format!("SELECT count(*) FROM {s}.{view_q}"), &[]);
    let mut ok = read.is_ok();
    out.insert(
        view.into(),
        match read {
            Ok(_) => json!("ok"),
            Err(e) => json!(e.sqlstate.unwrap_or_else(|| e.code.to_string())),
        },
    );
    for table in denied_tables {
        let table_q = quoted(table);
        let answer = match conn.query(&format!("SELECT 1 FROM {s}.{table_q} LIMIT 1"), &[]) {
            Ok(_) => "readable".to_string(),
            Err(e) => e.sqlstate.unwrap_or_else(|| e.code.to_string()),
        };
        ok &= answer == "42501";
        out.insert((*table).into(), json!(answer));
    }
    (Value::Object(out), ok)
}

/// Install `schema`'s DDL into a fresh PostgreSQL schema `pg_schema` that must
/// not yet exist (R42), returning `(statement_count, elapsed_ms)`.
pub fn install_fresh_schema(
    config: &PgConfig,
    schema: &Schema,
    pg_schema: &str,
    reader_role: Option<&str>,
) -> Result<(usize, f64), String> {
    let _ = install_ddl(schema, &config.database, pg_schema, reader_role)
        .map_err(|e| format!("the DDL: {e}"))?;
    let mut conn = PgConn::connect_checked(
        config,
        PgConnectionScope::Domain {
            domain: &schema.domain,
            pg_schema,
            schema: Some(schema),
        },
    )
    .map_err(|e| format!("cannot connect to PostgreSQL: {e}"))?;
    conn.assert_schema_allowed(pg_schema)
        .map_err(|e| format!("install: {e}"))?;
    let ddl = install_ddl(schema, conn.database(), pg_schema, reader_role)
        .map_err(|e| format!("the DDL: {e}"))?;
    let start = Instant::now();
    let installed = (|| {
        conn.batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")
            .map_err(|e| format!("install: {e}"))?;
        conn.batch_execute(&format!("SET LOCAL lock_timeout = {LOCK_TIMEOUT_MS}"))
            .map_err(|e| format!("install: {e}"))?;
        let rows = conn
            .query(
                "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = $1",
                &[PgParam::text(pg_schema)],
            )
            .map_err(|e| format!("install: {e}"))?;
        if rows.rows.first().and_then(|r| r.get(0)) != Some("0") {
            return Err(format!("the schema {pg_schema} exists"));
        }
        for statement in &ddl {
            conn.batch_execute(statement)
                .map_err(|e| format!("install: {e}"))?;
        }
        conn.commit().map_err(|e| format!("install: {e}"))
    })();
    if installed.is_err() && !conn.is_broken() {
        let _ = conn.rollback();
    }
    installed?;
    Ok((ddl.len(), elapsed_ms(start)))
}

/// Connect via `PgConn::connect_checked` and export `pg_schema` into `sqlite`
/// in one `REPEATABLE READ READ ONLY` transaction (R41).
pub fn export_schema_to_sqlite(
    config: &PgConfig,
    domain: &str,
    pg_schema: &str,
    sqlite: &mut Connection,
) -> Result<(BTreeMap<String, u64>, Reconciled), String> {
    let mut conn = PgConn::connect_checked(
        config,
        PgConnectionScope::Domain {
            domain,
            pg_schema,
            schema: None,
        },
    )
    .map_err(|e| format!("cannot connect to PostgreSQL: {e}"))?;
    export_domain(&mut conn, pg_schema, sqlite).map_err(|e| format!("export: {e}"))
}

/// The derived indexes, statistics objects, and `heads` partitions in catalog.
fn derived_check(
    conn: &mut PgConn,
    schema: &Schema,
    pg_schema: &str,
) -> Result<(Value, bool), String> {
    conn.assert_schema_allowed(pg_schema)
        .map_err(|e| format!("catalog: {e}"))?;
    let (indexes, stats) = derived_names(schema).map_err(|e| format!("derived names: {e}"))?;
    let names = |conn: &mut PgConn, sql: &str| -> Result<BTreeSet<String>, String> {
        let rows = conn
            .query(sql, &[PgParam::text(pg_schema)])
            .map_err(|e| format!("catalog: {e}"))?;
        Ok(rows
            .rows
            .iter()
            .filter_map(|r| r.get(0).map(str::to_string))
            .collect())
    };
    let have_indexes = names(
        conn,
        "SELECT c.relname FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = $1 AND c.relkind = 'i' AND c.relname LIKE 'idx\\_ont\\_%'",
    )?;
    let have_stats = names(
        conn,
        "SELECT x.stxname FROM pg_catalog.pg_statistic_ext x JOIN pg_catalog.pg_namespace n ON n.oid = x.stxnamespace WHERE n.nspname = $1 AND x.stxname LIKE 'stat\\_ont\\_%'",
    )?;
    let heads_rows = conn
        .query(
            "SELECT c.relkind::text FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = $1 AND c.relname = 'heads'",
            &[PgParam::text(pg_schema)],
        )
        .map_err(|e| format!("catalog: {e}"))?;
    let heads_partitioned = heads_rows.rows.first().and_then(|r| r.get(0)) == Some("p");
    let have_parts = names(
        conn,
        "SELECT c.relname FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = $1 AND c.relkind = 'r' AND c.relispartition",
    )?;
    let mut expected_parts = Vec::with_capacity(schema.object_types.len() + 1);
    expected_parts.push("heads_default".to_string());
    for name in schema.object_types.keys() {
        expected_parts.push(pg_ident(&format!("heads_t_{name}")));
    }
    let missing = |want: &[String], have: &BTreeSet<String>| -> Vec<String> {
        want.iter()
            .filter(|n| !have.contains(*n))
            .cloned()
            .collect()
    };
    let (mi, mst, mp) = (
        missing(&indexes, &have_indexes),
        missing(&stats, &have_stats),
        missing(&expected_parts, &have_parts),
    );
    let ok = mi.is_empty() && mst.is_empty() && heads_partitioned && mp.is_empty();
    Ok((
        json!({
            "idx_ont": {"expected": indexes.len(), "present": have_indexes.len(), "missing": mi},
            "stat_ont": {"expected": stats.len(), "present": have_stats.len(), "missing": mst},
            "partitions": {
                "heads_partitioned": heads_partitioned,
                "expected": expected_parts.len(),
                "present": have_parts.len(),
                "missing": mp,
            },
        }),
        ok,
    ))
}

/// Result of [`copy_and_reconcile_domain`].
pub struct CopyAndReconcile {
    pub copied: BTreeMap<String, u64>,
    pub copy_ms: f64,
    pub lite_sums: Reconciled,
    pub pg_sums: Reconciled,
    pub reconcile_ms: f64,
    pub derived: Value,
    pub derived_ok: bool,
}

/// Connect via `PgConn::connect_checked`, copy `sqlite` into `pg_schema`
/// (`copy_domain`), reconcile both sides (`reconcile_sqlite`, `reconcile_pg`),
/// and verify derived indexes, statistics, and `heads` partitions (R30).
pub fn copy_and_reconcile_domain(
    config: &PgConfig,
    sqlite: &Connection,
    schema: &Schema,
    pg_schema: &str,
    reader_role: Option<&str>,
) -> Result<CopyAndReconcile, String> {
    let mut conn = PgConn::connect_checked(
        config,
        PgConnectionScope::Domain {
            domain: &schema.domain,
            pg_schema,
            schema: Some(schema),
        },
    )
    .map_err(|e| format!("cannot connect to PostgreSQL: {e}"))?;
    let start = Instant::now();
    let copied = copy_domain(&mut conn, sqlite, schema, pg_schema, reader_role)
        .map_err(|e| format!("copy: {e}"))?;
    let copy_ms = elapsed_ms(start);
    let start = Instant::now();
    let lite_sums = reconcile_sqlite(sqlite).map_err(|e| format!("SQLite sums: {e}"))?;
    let pg_sums =
        reconcile_pg(&mut conn, pg_schema).map_err(|e| format!("PostgreSQL sums: {e}"))?;
    let reconcile_ms = elapsed_ms(start);
    let (derived, derived_ok) = derived_check(&mut conn, schema, pg_schema)?;
    Ok(CopyAndReconcile {
        copied,
        copy_ms,
        lite_sums,
        pg_sums,
        reconcile_ms,
        derived,
        derived_ok,
    })
}
