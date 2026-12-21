//! Online `CONCURRENTLY` reconciler and read-only health probe for
//! engine-internal PostgreSQL 17 indexes (`specs/ont/store-pg.md`).
//!
//! Deliberately excluded from `engine/crates/ont-pg/schema.sql` (`ddl::TABLES`)
//! so `ddl_digest` remains invariant and transactional `install_ddl_with_mode`
//! never acquires a table `SHARE` lock on live `action_log` tables.
//!
//! Every DDL statement runs strictly outside any transaction block, one
//! statement per `simple_query` call, on a dedicated short-lived direct
//! connection (`lock_timeout = 0`, bounded `statement_timeout`).
use crate::ddl::{checked, quoted};
use crate::ddl_ops::{DdlError, DdlTarget};
use crate::wire::{PgConn, PgConnectionScope, PgError, PgParam, PgRow};
use serde_json::{Value, json};

/// Two-key session advisory lock namespace (`'ont1'` = `0x6f6e7431`).
pub const ENGINE_INDEX_LOCK_NS: i32 = 1_869_509_681;

/// Default minimum age (seconds) for an active client snapshot in
/// `pg_stat_activity` to defer online index reconciliation as `busy`.
pub const DEFAULT_MIN_XACT_AGE_SECS: u64 = 10;

/// Statement timeout / total budget (seconds) applied on the dedicated
/// reconciler connection, well inside `ap-deliver`'s 330s subprocess cap.
pub const DEFAULT_RECONCILE_BUDGET_SECS: u64 = 240;

/// Minimum remaining budget (seconds) required to run optional
/// `VACUUM (ANALYZE)` after index creation.
const MIN_VACUUM_BUDGET_SECS: u64 = 15;

/// Environment variable that opts out of online engine index reconciliation
/// during rollback (`ONT_SKIP_ENGINE_INDEX_RECONCILE=1`).
pub const SKIP_RECONCILE_ENV: &str = "ONT_SKIP_ENGINE_INDEX_RECONCILE";

/// Normalize an index definition or partial-index predicate for comparison:
/// trim outer whitespace and collapse internal ASCII whitespace runs to one space.
fn normalize_sql_ws(sql: &str) -> String {
    sql.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Normalize a partial-index `WHERE` predicate string by stripping any optional
/// leading `WHERE` keyword and normalizing whitespace.
fn normalize_predicate(predicate: &str) -> String {
    let trimmed = predicate.trim();
    let without_where = if trimmed.len() >= 6
        && trimmed[..5].eq_ignore_ascii_case("WHERE")
        && trimmed.as_bytes()[5].is_ascii_whitespace()
    {
        &trimmed[6..]
    } else {
        trimmed
    };
    normalize_sql_ws(without_where)
}

/// Declarative specification for one engine-internal online PG17 index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineIndexSpec {
    pub name: &'static str,
    pub table: &'static str,
    pub columns: &'static str,
    /// Optional partial-index `WHERE` predicate (condition without leading `WHERE`).
    pub predicate: Option<&'static str>,
    /// Canonical PG17 `pg_get_indexdef(oid)` template where `{schema}` is
    /// replaced with the server-side `pg_catalog.format('%I', schema)` output.
    pub canonical_def_template: &'static str,
}

impl EngineIndexSpec {
    /// Normalized partial-index predicate (`None` for non-partial indexes).
    fn normalized_predicate(&self) -> Option<String> {
        self.predicate
            .map(normalize_predicate)
            .filter(|p| !p.is_empty())
    }

    /// Render the canonical `pg_get_indexdef` string for a server-formatted
    /// schema identifier (`pg_catalog.format('%I', schema)`).
    pub fn canonical_def(&self, pg_formatted_schema: &str) -> String {
        let base = self
            .canonical_def_template
            .replace("{schema}", pg_formatted_schema);
        if let Some(pred) = self.normalized_predicate()
            && !base.to_ascii_uppercase().contains(" WHERE ")
        {
            return format!("{base} WHERE ({pred})");
        }
        base
    }

    /// Render the canonical `pg_get_indexdef` string for a potentially
    /// differently-named duplicate index on the same table.
    pub fn equivalent_def_for(
        &self,
        pg_formatted_schema: &str,
        pg_formatted_index_name: &str,
    ) -> String {
        let canonical = self.canonical_def(pg_formatted_schema);
        for prefix in [
            format!("CREATE INDEX {} ON ", self.name),
            format!("CREATE INDEX {} ON ", quoted(self.name)),
        ] {
            if let Some(rest) = canonical.strip_prefix(&prefix) {
                return format!("CREATE INDEX {pg_formatted_index_name} ON {rest}");
            }
        }
        match self.normalized_predicate() {
            Some(pred) => format!(
                "CREATE INDEX {} ON {}.{} USING btree ({}) WHERE ({})",
                pg_formatted_index_name, pg_formatted_schema, self.table, self.columns, pred
            ),
            None => format!(
                "CREATE INDEX {} ON {}.{} USING btree ({})",
                pg_formatted_index_name, pg_formatted_schema, self.table, self.columns
            ),
        }
    }

    /// Single-statement `CREATE INDEX CONCURRENTLY` DDL.
    /// NEVER schema-qualifies the index name (PG rejects it).
    pub fn create_sql(&self, pg_formatted_schema: &str) -> String {
        match self.normalized_predicate() {
            Some(pred) => format!(
                "CREATE INDEX CONCURRENTLY IF NOT EXISTS {} ON {}.{} ({}) WHERE {}",
                quoted(self.name),
                pg_formatted_schema,
                quoted(self.table),
                self.columns,
                pred
            ),
            None => format!(
                "CREATE INDEX CONCURRENTLY IF NOT EXISTS {} ON {}.{} ({})",
                quoted(self.name),
                pg_formatted_schema,
                quoted(self.table),
                self.columns
            ),
        }
    }

    /// Single-statement `DROP INDEX CONCURRENTLY` DDL (schema-qualified).
    pub fn drop_sql(&self, pg_formatted_schema: &str) -> String {
        format!(
            "DROP INDEX CONCURRENTLY IF EXISTS {}.{}",
            pg_formatted_schema,
            quoted(self.name)
        )
    }
}

/// Single-source manifest of engine-internal `action_log` indexes.
pub const ENGINE_ACTION_LOG_INDEXES: &[EngineIndexSpec] = &[
    EngineIndexSpec {
        name: "action_log_by_outcome_seq",
        table: "action_log",
        columns: "outcome, seq DESC",
        predicate: None,
        canonical_def_template: "CREATE INDEX action_log_by_outcome_seq ON {schema}.action_log USING btree (outcome, seq DESC)",
    },
    EngineIndexSpec {
        name: "action_log_add_criterion_intent_seq",
        table: "action_log",
        columns: "((parameters::jsonb -> 'intent') ->> 'native_key'), seq DESC",
        predicate: Some("outcome = 'applied' AND action_type = 'add_criterion'"),
        canonical_def_template: "CREATE INDEX action_log_add_criterion_intent_seq ON {schema}.action_log USING btree (((((parameters)::jsonb -> 'intent'::text) ->> 'native_key'::text)), seq DESC) WHERE ((outcome = 'applied'::text) AND (action_type = 'add_criterion'::text))",
    },
];

/// Options controlling `reconcile_engine_indexes_on_conn`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconcileOptions {
    pub skip_env: bool,
    pub min_xact_age_secs: u64,
    pub total_budget_secs: u64,
}

impl Default for ReconcileOptions {
    fn default() -> Self {
        Self {
            skip_env: false,
            min_xact_age_secs: DEFAULT_MIN_XACT_AGE_SECS,
            total_budget_secs: DEFAULT_RECONCILE_BUDGET_SECS,
        }
    }
}

impl ReconcileOptions {
    /// Read `ONT_SKIP_ENGINE_INDEX_RECONCILE=1` from the process environment.
    pub fn from_env() -> Self {
        let skip_env = std::env::var(SKIP_RECONCILE_ENV).ok().as_deref() == Some("1");
        Self {
            skip_env,
            ..Self::default()
        }
    }
}

/// Assert that `sql` contains exactly one non-empty SQL statement (no
/// multi-statement concatenation that would trigger an implicit transaction
/// block and SQLSTATE `25001` on `CONCURRENTLY` DDL).
fn assert_single_statement(sql: &str) -> Result<&str, DdlError> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err(DdlError::new(
            "invalid_argument",
            "reconciler attempted to execute an empty SQL statement",
        ));
    }
    let body = trimmed.strip_suffix(';').unwrap_or(trimmed);
    if body.contains(';') {
        return Err(DdlError::new(
            "concurrent_ddl_multi_statement",
            "CONCURRENTLY DDL must execute strictly one statement per call",
        ));
    }
    Ok(trimmed)
}

fn exec_single_statement(conn: &mut PgConn, sql: &str) -> Result<(), DdlError> {
    let stmt = assert_single_statement(sql)?;
    conn.simple_query(stmt).map_err(pg_err)?;
    Ok(())
}

fn pg_err(e: PgError) -> DdlError {
    DdlError::new("store_failure", e.to_string())
}

/// Classify transient CIC/DCI failures (`57014` statement_timeout/cancel,
/// `40P01` deadlock, `55P03` lock_not_available, `08*` connection errors) as
/// retryable deferrals rather than hard `store_failure` halts (`R47`).
fn concurrent_ddl_err(e: PgError, is_create: bool) -> DdlError {
    let sqlstate = e.sqlstate.as_deref().unwrap_or_default();
    if matches!(sqlstate, "57014" | "40P01" | "55P03") || sqlstate.starts_with("08") {
        let code = if is_create {
            "engine_index_build_invalid"
        } else {
            "engine_index_reconcile_busy"
        };
        return DdlError::new(code, e.to_string());
    }
    pg_err(e)
}

fn remaining_secs(deadline: std::time::Instant) -> u64 {
    deadline
        .saturating_duration_since(std::time::Instant::now())
        .as_secs()
}

fn set_remaining_timeout(conn: &mut PgConn, deadline: std::time::Instant) -> Result<u64, DdlError> {
    let rem = remaining_secs(deadline);
    if rem == 0 {
        return Err(DdlError::new(
            "engine_index_reconcile_busy",
            "online index reconcile budget exhausted before completing DDL",
        ));
    }
    exec_single_statement(conn, &format!("SET statement_timeout = '{rem}s'"))?;
    Ok(rem)
}

fn col_text(row: &PgRow, i: usize) -> Option<&str> {
    row.get(i)
}

fn col_bool(row: &PgRow, i: usize) -> Option<bool> {
    match row.get(i)? {
        "t" | "true" => Some(true),
        "f" | "false" => Some(false),
        _ => None,
    }
}

fn pg_format_ident(conn: &mut PgConn, raw: &str) -> Result<String, DdlError> {
    let rows = conn
        .query(
            "SELECT pg_catalog.format('%I', $1)",
            &[PgParam::text(raw.to_string())],
        )
        .map_err(pg_err)?;
    rows.rows
        .first()
        .and_then(|r| col_text(r, 0))
        .map(str::to_string)
        .ok_or_else(|| DdlError::new("store_failure", "pg_catalog.format returned no rows"))
}

#[derive(Debug)]
struct IndexCatalogState {
    rel_oid: Option<String>,
    relkind: Option<String>,
    indrelid: Option<String>,
    target_table_oid: Option<String>,
    indisvalid: bool,
    indisready: bool,
    indislive: bool,
    indexdef: Option<String>,
}

fn inspect_index(
    conn: &mut PgConn,
    pg_schema: &str,
    spec: &EngineIndexSpec,
) -> Result<Option<IndexCatalogState>, DdlError> {
    let rows = conn
        .query(
            "SELECT \
               COALESCE(c.oid::text, ''), \
               COALESCE(c.relkind::text, ''), \
               COALESCE(i.indrelid::text, ''), \
               COALESCE(t.oid::text, ''), \
               COALESCE(i.indisvalid, false), \
               COALESCE(i.indisready, false), \
               COALESCE(i.indislive, false), \
               CASE WHEN c.relkind = 'i' THEN pg_catalog.pg_get_indexdef(c.oid) ELSE '' END \
             FROM pg_catalog.pg_namespace n \
             LEFT JOIN pg_catalog.pg_class t \
               ON t.relnamespace = n.oid AND t.relname = $3 AND t.relkind = 'r' \
             LEFT JOIN pg_catalog.pg_class c \
               ON c.relnamespace = n.oid AND c.relname = $2 \
             LEFT JOIN pg_catalog.pg_index i \
               ON i.indexrelid = c.oid \
             WHERE n.nspname = $1",
            &[
                PgParam::text(pg_schema.to_string()),
                PgParam::text(spec.name.to_string()),
                PgParam::text(spec.table.to_string()),
            ],
        )
        .map_err(pg_err)?;
    let Some(r) = rows.rows.first() else {
        return Ok(None);
    };
    let opt = |i: usize| col_text(r, i).filter(|s| !s.is_empty()).map(str::to_string);
    Ok(Some(IndexCatalogState {
        rel_oid: opt(0),
        relkind: opt(1),
        indrelid: opt(2),
        target_table_oid: opt(3),
        indisvalid: col_bool(r, 4).unwrap_or(false),
        indisready: col_bool(r, 5).unwrap_or(false),
        indislive: col_bool(r, 6).unwrap_or(false),
        indexdef: opt(7),
    }))
}

fn find_duplicate_indexes(
    conn: &mut PgConn,
    target_table_oid: &str,
    pg_formatted_schema: &str,
    spec: &EngineIndexSpec,
) -> Result<Vec<String>, DdlError> {
    let rows = conn
        .query(
            "SELECT ci.relname, pg_catalog.format('%I', ci.relname), pg_catalog.pg_get_indexdef(ci.oid) \
             FROM pg_catalog.pg_index ix \
             JOIN pg_catalog.pg_class ci ON ci.oid = ix.indexrelid \
             WHERE ix.indrelid = $1::oid \
               AND ci.relname <> $2 \
               AND ix.indisvalid \
             ORDER BY ci.relname",
            &[
                PgParam::text(target_table_oid.to_string()),
                PgParam::text(spec.name.to_string()),
            ],
        )
        .map_err(pg_err)?;
    let mut dups = Vec::new();
    for r in &rows.rows {
        let Some(name) = col_text(r, 0) else {
            continue;
        };
        let Some(formatted_name) = col_text(r, 1) else {
            continue;
        };
        let Some(def) = col_text(r, 2) else {
            continue;
        };
        if normalize_sql_ws(def)
            == normalize_sql_ws(&spec.equivalent_def_for(pg_formatted_schema, formatted_name))
        {
            dups.push(name.to_string());
        }
    }
    Ok(dups)
}

/// Read-only health probe for `ENGINE_ACTION_LOG_INDEXES` (`M-4`).
///
/// Surfaces missing or `INVALID` engine indexes without triggering `idx_ont_%`
/// catalog drift checks or `hot_fields` DDL refreshes.
#[cfg(feature = "test-wire")]
pub fn probe_engine_indexes(
    conn: &mut PgConn,
    pg_schema: &str,
) -> Result<(bool, Vec<Value>), DdlError> {
    probe_engine_indexes_inner(conn, pg_schema)
}

#[cfg(not(feature = "test-wire"))]
pub(crate) fn probe_engine_indexes(
    conn: &mut PgConn,
    pg_schema: &str,
) -> Result<(bool, Vec<Value>), DdlError> {
    probe_engine_indexes_inner(conn, pg_schema)
}

fn probe_engine_indexes_inner(
    conn: &mut PgConn,
    pg_schema: &str,
) -> Result<(bool, Vec<Value>), DdlError> {
    conn.assert_schema_allowed(pg_schema).map_err(pg_err)?;
    let formatted_schema = pg_format_ident(conn, pg_schema)?;
    let mut all_ok = true;
    let mut out = Vec::new();
    for spec in ENGINE_ACTION_LOG_INDEXES {
        let expected_def = spec.canonical_def(&formatted_schema);
        match inspect_index(conn, pg_schema, spec)? {
            None => {
                all_ok = false;
                out.push(json!({
                    "name": spec.name,
                    "table": spec.table,
                    "present": false,
                    "table_missing": true,
                    "valid": false,
                    "ready": false,
                    "live": false,
                    "canonical_match": false,
                    "duplicate_names": [],
                }));
            }
            Some(st) if st.target_table_oid.is_none() => {
                all_ok = false;
                out.push(json!({
                    "name": spec.name,
                    "table": spec.table,
                    "present": false,
                    "table_missing": true,
                    "valid": false,
                    "ready": false,
                    "live": false,
                    "canonical_match": false,
                    "duplicate_names": [],
                }));
            }
            Some(st) => {
                let target_oid = st.target_table_oid.as_deref().unwrap_or_default();
                let attached = st.rel_oid.is_some()
                    && st.relkind.as_deref() == Some("i")
                    && st.indrelid.as_deref() == Some(target_oid);
                let canonical_match =
                    attached && st.indexdef.as_deref() == Some(expected_def.as_str());
                let ok =
                    attached && st.indisvalid && st.indisready && st.indislive && canonical_match;
                if !ok {
                    all_ok = false;
                }
                let dup_names = find_duplicate_indexes(conn, target_oid, &formatted_schema, spec)?;
                out.push(json!({
                    "name": spec.name,
                    "table": spec.table,
                    "present": st.rel_oid.is_some(),
                    "attached_to_table": attached,
                    "table_missing": false,
                    "valid": attached && st.indisvalid,
                    "ready": attached && st.indisready,
                    "live": attached && st.indislive,
                    "canonical_match": canonical_match,
                    "duplicate_names": dup_names,
                }));
            }
        }
    }
    Ok((all_ok, out))
}

/// Reconcile `ENGINE_ACTION_LOG_INDEXES` online on a dedicated short-lived
/// direct connection (`ap-deliver`, `ont pg reconcile-indexes`,
/// `ont-pg-corpus reconcile-indexes`, and `ont schema install` post-commit
/// hook ONLY — never `PgStore::open` or `sync`).
pub fn reconcile_engine_indexes_online(
    target: &DdlTarget,
    opts: ReconcileOptions,
) -> Result<Value, DdlError> {
    if opts.skip_env {
        return Ok(json!({
            "status": "ok",
            "result": "skipped_by_env",
            "domain": target.domain,
            "database": target.config.database,
            "pg_schema": target.pg_schema,
            "warnings": [],
            "indexes": [],
        }));
    }
    let mut conn = PgConn::connect_checked(
        &target.config,
        PgConnectionScope::Domain {
            domain: &target.domain,
            pg_schema: &target.pg_schema,
            schema: None,
        },
    )
    .map_err(pg_err)?;
    let mut payload = reconcile_engine_indexes_on_conn(&mut conn, &target.pg_schema, opts)?;
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("domain".to_string(), json!(target.domain));
        obj.insert("database".to_string(), json!(target.config.database));
    }
    // `conn` drops here unconditionally, atomically releasing the session
    // advisory lock and resetting session SET GUCs.
    Ok(payload)
}

/// Reconcile `ENGINE_ACTION_LOG_INDEXES` using an already-open direct
/// connection outside any transaction block.
#[cfg(feature = "test-wire")]
pub fn reconcile_engine_indexes_on_conn(
    conn: &mut PgConn,
    pg_schema: &str,
    opts: ReconcileOptions,
) -> Result<Value, DdlError> {
    reconcile_engine_indexes_on_conn_inner(conn, pg_schema, opts)
}

/// Reconcile `ENGINE_ACTION_LOG_INDEXES` using an already-open direct
/// connection outside any transaction block.
#[cfg(not(feature = "test-wire"))]
pub(crate) fn reconcile_engine_indexes_on_conn(
    conn: &mut PgConn,
    pg_schema: &str,
    opts: ReconcileOptions,
) -> Result<Value, DdlError> {
    reconcile_engine_indexes_on_conn_inner(conn, pg_schema, opts)
}

fn reconcile_engine_indexes_on_conn_inner(
    conn: &mut PgConn,
    pg_schema: &str,
    opts: ReconcileOptions,
) -> Result<Value, DdlError> {
    if opts.skip_env {
        return Ok(json!({
            "status": "ok",
            "result": "skipped_by_env",
            "pg_schema": pg_schema,
            "warnings": [],
            "indexes": [],
        }));
    }
    checked(pg_schema).map_err(|r| DdlError::new(r.code, "invalid PostgreSQL schema name"))?;
    conn.assert_schema_allowed(pg_schema).map_err(pg_err)?;
    if conn.transaction_status() != b'I' {
        return Err(DdlError::new(
            "concurrent_ddl_in_transaction",
            "online index reconciler requires an idle connection outside any transaction block",
        ));
    }

    // Two-key session advisory lock scoped to `(ENGINE_INDEX_LOCK_NS, hashtext(schema))`.
    let lock_rows = conn
        .query(
            &format!(
                "SELECT pg_catalog.pg_try_advisory_lock({ENGINE_INDEX_LOCK_NS}, pg_catalog.hashtext($1))"
            ),
            &[PgParam::text(pg_schema.to_string())],
        )
        .map_err(pg_err)?;
    let locked = lock_rows
        .rows
        .first()
        .and_then(|r| col_bool(r, 0))
        .unwrap_or(false);
    if !locked {
        return Err(DdlError::new(
            "engine_index_reconcile_busy",
            format!("advisory lock busy for schema {pg_schema}"),
        ));
    }

    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(opts.total_budget_secs.max(1));

    // B1: Always release session advisory lock and reset session GUCs on every
    // exit path (production `_online` also drops the dedicated connection).
    let result = reconcile_locked_body(conn, pg_schema, opts, deadline);
    if !conn.is_broken() && conn.transaction_status() == b'I' {
        let _ = exec_single_statement(conn, "RESET statement_timeout");
        let _ = exec_single_statement(conn, "RESET lock_timeout");
        let _ = conn.query(
            &format!(
                "SELECT pg_catalog.pg_advisory_unlock({ENGINE_INDEX_LOCK_NS}, pg_catalog.hashtext($1))"
            ),
            &[PgParam::text(pg_schema.to_string())],
        );
    }
    result
}

fn reconcile_locked_body(
    conn: &mut PgConn,
    pg_schema: &str,
    opts: ReconcileOptions,
    deadline: std::time::Instant,
) -> Result<Value, DdlError> {
    let formatted_schema = pg_format_ident(conn, pg_schema)?;
    let mut warnings: Vec<String> = Vec::new();

    // S-1: Pre-check pg_stat_activity strictly for client backends holding a
    // snapshot (backend_xmin IS NOT NULL) older than min_xact_age_secs.
    // Warn only on snapshot-less idle-in-transaction sessions or rows whose
    // state is hidden due to insufficient stats privileges (N1).
    let min_age_i64 = i64::try_from(opts.min_xact_age_secs)
        .map_err(|_| DdlError::new("invalid_argument", "min_xact_age_secs out of range"))?;
    let act_rows = conn
        .query(
            "SELECT \
               pid::text, \
               COALESCE(state, ''), \
               (backend_xmin IS NOT NULL), \
               COALESCE(extract(epoch FROM (clock_timestamp() - xact_start))::bigint, 0)::text, \
               (backend_xmin IS NOT NULL AND xact_start <= now() - ($1::bigint * interval '1 second')), \
               (state IS NULL) \
             FROM pg_catalog.pg_stat_activity \
             WHERE datname = current_database() \
               AND pid <> pg_backend_pid() \
               AND backend_type = 'client backend' \
               AND ( \
                 (backend_xmin IS NOT NULL AND xact_start <= now() - ($1::bigint * interval '1 second')) \
                 OR (state IN ('idle in transaction', 'idle in transaction (aborted)') AND backend_xmin IS NULL) \
                 OR state IS NULL \
               ) \
             ORDER BY 5 DESC, xact_start ASC NULLS LAST",
            &[PgParam::int8(min_age_i64)],
        )
        .map_err(pg_err)?;
    for r in &act_rows.rows {
        let pid = col_text(r, 0).unwrap_or("?");
        let state = col_text(r, 1).unwrap_or("unknown");
        let age_s = col_text(r, 3).unwrap_or("0");
        let blocks = col_bool(r, 4).unwrap_or(false);
        let hidden = col_bool(r, 5).unwrap_or(false);
        if blocks {
            return Err(DdlError::new(
                "engine_index_reconcile_busy",
                format!(
                    "client backend pid={pid} state={state} holds snapshot (age={age_s}s) blocking CIC"
                ),
            ));
        }
        if hidden {
            warnings.push(format!("stats_visibility_restricted:pid={pid}"));
        } else {
            warnings.push(format!(
                "snapshotless_idle_in_transaction:pid={pid}:state={state}:age_s={age_s}"
            ));
        }
    }

    // Lock safety: never set a short lock_timeout during CIC/DCI; bound solely
    // via remaining overall deadline budget.
    exec_single_statement(conn, "SET lock_timeout = 0")?;
    let _ = set_remaining_timeout(conn, deadline)?;

    let mut index_results = Vec::new();
    let mut overall = "already_valid";

    for spec in ENGINE_ACTION_LOG_INDEXES {
        let expected_def = spec.canonical_def(&formatted_schema);
        let Some(initial) = inspect_index(conn, pg_schema, spec)? else {
            return Err(DdlError::new(
                "engine_index_table_missing",
                format!("schema {pg_schema} does not exist"),
            ));
        };
        let Some(target_oid) = initial.target_table_oid.clone() else {
            return Err(DdlError::new(
                "engine_index_table_missing",
                format!("table {pg_schema}.{} does not exist", spec.table),
            ));
        };

        if initial.rel_oid.is_some() {
            let wrong_kind = initial.relkind.as_deref() != Some("i");
            let wrong_table = initial.indrelid.as_deref() != Some(target_oid.as_str());
            if wrong_kind || wrong_table {
                return Err(DdlError::new(
                    "engine_index_definition_mismatch",
                    format!(
                        "relation {pg_schema}.{} conflicts with non-index or different table (relkind={:?}, indrelid={:?}, expected_table={target_oid})",
                        spec.name, initial.relkind, initial.indrelid
                    ),
                ));
            }
        }

        // S-8: warn if duplicate equivalent index exists under another name.
        for dup in find_duplicate_indexes(conn, &target_oid, &formatted_schema, spec)? {
            warnings.push(format!("duplicate_equivalent_index:{pg_schema}.{dup}"));
        }

        let mut recovered = false;
        if initial.rel_oid.is_some() {
            let healthy = initial.indisvalid && initial.indisready && initial.indislive;
            if healthy {
                if initial.indexdef.as_deref() != Some(expected_def.as_str()) {
                    return Err(DdlError::new(
                        "engine_index_definition_mismatch",
                        format!(
                            "index {pg_schema}.{} definition mismatch: got {:?}, expected {expected_def:?}",
                            spec.name, initial.indexdef
                        ),
                    ));
                }
                index_results.push(json!({
                    "name": spec.name,
                    "table": spec.table,
                    "result": "already_valid",
                    "valid": true,
                    "ready": true,
                    "live": true,
                }));
                continue;
            }

            // State 2: InvalidRecovery — verify zero active CREATE INDEX builds
            // on this relation before issuing DROP INDEX CONCURRENTLY.
            let idx_oid = initial.rel_oid.as_deref().unwrap_or("0");
            let prog = conn
                .query(
                    "SELECT pid::text, phase \
                     FROM pg_catalog.pg_stat_progress_create_index \
                     WHERE relid = $1::oid OR index_relid = $2::oid \
                     LIMIT 1",
                    &[
                        PgParam::text(target_oid.clone()),
                        PgParam::text(idx_oid.to_string()),
                    ],
                )
                .map_err(pg_err)?;
            if let Some(p) = prog.rows.first() {
                let pid = col_text(p, 0).unwrap_or("?");
                let phase = col_text(p, 1).unwrap_or("?");
                return Err(DdlError::new(
                    "engine_index_reconcile_busy",
                    format!(
                        "active CREATE INDEX build pid={pid} phase={phase} on {pg_schema}.{}",
                        spec.table
                    ),
                ));
            }
            warnings.push(format!(
                "recovering_invalid_index:{pg_schema}.{}:valid={}:ready={}:live={}",
                spec.name, initial.indisvalid, initial.indisready, initial.indislive
            ));
            let _ = set_remaining_timeout(conn, deadline)?;
            let drop_sql = spec.drop_sql(&formatted_schema);
            let drop_stmt = assert_single_statement(&drop_sql)?;
            conn.simple_query(drop_stmt)
                .map_err(|e| concurrent_ddl_err(e, false))?;
            recovered = true;
        }

        // State 3: Create (never schema-qualify index name in CREATE INDEX).
        let _ = set_remaining_timeout(conn, deadline)?;
        let create_sql = spec.create_sql(&formatted_schema);
        let create_stmt = assert_single_statement(&create_sql)?;
        conn.simple_query(create_stmt)
            .map_err(|e| concurrent_ddl_err(e, true))?;

        // Mandatory catalog readback verification.
        let after = inspect_index(conn, pg_schema, spec)?.ok_or_else(|| {
            DdlError::new(
                "engine_index_build_invalid",
                format!("schema {pg_schema} disappeared after CREATE INDEX CONCURRENTLY"),
            )
        })?;
        let attached = after.rel_oid.is_some()
            && after.relkind.as_deref() == Some("i")
            && after.indrelid.as_deref() == Some(target_oid.as_str());
        if !attached || !after.indisvalid || !after.indisready || !after.indislive {
            return Err(DdlError::new(
                "engine_index_build_invalid",
                format!(
                    "index {pg_schema}.{} failed post-build check (attached={attached}, valid={}, ready={}, live={})",
                    spec.name, after.indisvalid, after.indisready, after.indislive
                ),
            ));
        }
        if after.indexdef.as_deref() != Some(expected_def.as_str()) {
            return Err(DdlError::new(
                "engine_index_definition_mismatch",
                format!(
                    "index {pg_schema}.{} definition mismatch after build: got {:?}, expected {expected_def:?}",
                    spec.name, after.indexdef
                ),
            ));
        }

        // S-2: standalone VACUUM (ANALYZE) updates visibility map for
        // Index-Only Scans on action_count (SHARE UPDATE EXCLUSIVE only).
        // Skip cleanly if remaining budget is below MIN_VACUUM_BUDGET_SECS.
        let vac_rem = remaining_secs(deadline);
        if vac_rem < MIN_VACUUM_BUDGET_SECS {
            warnings.push(format!(
                "vacuum_analyze_skipped_budget:{pg_schema}.{}:rem_s={vac_rem}",
                spec.table
            ));
        } else if let Err(e) = set_remaining_timeout(conn, deadline).and_then(|_| {
            exec_single_statement(
                conn,
                &format!("VACUUM (ANALYZE) {formatted_schema}.{}", quoted(spec.table)),
            )
        }) {
            warnings.push(format!(
                "vacuum_analyze_failed:{pg_schema}.{}:{}",
                spec.table, e.message
            ));
        }

        let outcome = if recovered {
            "recovered_and_created"
        } else {
            "created"
        };
        if outcome == "recovered_and_created" || overall == "already_valid" {
            overall = outcome;
        }
        index_results.push(json!({
            "name": spec.name,
            "table": spec.table,
            "result": outcome,
            "valid": true,
            "ready": true,
            "live": true,
        }));
    }

    Ok(json!({
        "status": "ok",
        "result": overall,
        "pg_schema": pg_schema,
        "warnings": warnings,
        "indexes": index_results,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_contains_outcome_seq_and_partial_add_criterion_indexes() {
        assert_eq!(ENGINE_ACTION_LOG_INDEXES.len(), 2);
        let spec = &ENGINE_ACTION_LOG_INDEXES[0];
        assert_eq!(spec.name, "action_log_by_outcome_seq");
        assert_eq!(spec.table, "action_log");
        assert_eq!(spec.columns, "outcome, seq DESC");
        assert_eq!(spec.predicate, None);
        assert_eq!(
            spec.create_sql("work"),
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"action_log_by_outcome_seq\" ON work.\"action_log\" (outcome, seq DESC)"
        );
        assert_eq!(
            spec.drop_sql("work"),
            "DROP INDEX CONCURRENTLY IF EXISTS work.\"action_log_by_outcome_seq\""
        );
        assert_eq!(
            spec.create_sql("\"my-schema\""),
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"action_log_by_outcome_seq\" ON \"my-schema\".\"action_log\" (outcome, seq DESC)"
        );
        assert_eq!(
            spec.canonical_def("work"),
            "CREATE INDEX action_log_by_outcome_seq ON work.action_log USING btree (outcome, seq DESC)"
        );
        assert_eq!(
            spec.canonical_def("\"my-schema\""),
            "CREATE INDEX action_log_by_outcome_seq ON \"my-schema\".action_log USING btree (outcome, seq DESC)"
        );
        assert_eq!(
            spec.equivalent_def_for("work", "other_idx"),
            "CREATE INDEX other_idx ON work.action_log USING btree (outcome, seq DESC)"
        );

        let partial = &ENGINE_ACTION_LOG_INDEXES[1];
        assert_eq!(partial.name, "action_log_add_criterion_intent_seq");
        assert_eq!(partial.table, "action_log");
        assert_eq!(
            partial.predicate,
            Some("outcome = 'applied' AND action_type = 'add_criterion'")
        );
        assert_eq!(
            partial.create_sql("work"),
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"action_log_add_criterion_intent_seq\" ON work.\"action_log\" (((parameters::jsonb -> 'intent') ->> 'native_key'), seq DESC) WHERE outcome = 'applied' AND action_type = 'add_criterion'"
        );
        assert_eq!(
            partial.create_sql("\"my-schema\""),
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"action_log_add_criterion_intent_seq\" ON \"my-schema\".\"action_log\" (((parameters::jsonb -> 'intent') ->> 'native_key'), seq DESC) WHERE outcome = 'applied' AND action_type = 'add_criterion'"
        );
        assert_eq!(
            partial.canonical_def("work"),
            "CREATE INDEX action_log_add_criterion_intent_seq ON work.action_log USING btree (((((parameters)::jsonb -> 'intent'::text) ->> 'native_key'::text)), seq DESC) WHERE ((outcome = 'applied'::text) AND (action_type = 'add_criterion'::text))"
        );
        assert_eq!(
            partial.canonical_def("\"order\""),
            "CREATE INDEX action_log_add_criterion_intent_seq ON \"order\".action_log USING btree (((((parameters)::jsonb -> 'intent'::text) ->> 'native_key'::text)), seq DESC) WHERE ((outcome = 'applied'::text) AND (action_type = 'add_criterion'::text))"
        );
        assert_eq!(
            partial.equivalent_def_for("work", "dup_partial"),
            "CREATE INDEX dup_partial ON work.action_log USING btree (((((parameters)::jsonb -> 'intent'::text) ->> 'native_key'::text)), seq DESC) WHERE ((outcome = 'applied'::text) AND (action_type = 'add_criterion'::text))"
        );
        assert_ne!(
            partial.equivalent_def_for("work", "dup_partial"),
            "CREATE INDEX dup_partial ON work.action_log USING btree (((((parameters)::jsonb -> 'intent'::text) ->> 'native_key'::text)), seq DESC)"
        );
    }

    #[test]
    fn partial_predicate_normalization_and_fallback_formatting() {
        let custom = EngineIndexSpec {
            name: "idx_custom_partial",
            table: "action_log",
            columns: "seq DESC",
            predicate: Some("  WHERE  outcome = 'applied'   AND  action_type = 'add_criterion' "),
            canonical_def_template: "CREATE INDEX idx_custom_partial ON {schema}.action_log USING btree (seq DESC)",
        };
        assert_eq!(
            custom.create_sql("work"),
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"idx_custom_partial\" ON work.\"action_log\" (seq DESC) WHERE outcome = 'applied' AND action_type = 'add_criterion'"
        );
        assert_eq!(
            custom.canonical_def("work"),
            "CREATE INDEX idx_custom_partial ON work.action_log USING btree (seq DESC) WHERE (outcome = 'applied' AND action_type = 'add_criterion')"
        );
        assert_eq!(
            custom.equivalent_def_for("work", "idx_dup"),
            "CREATE INDEX idx_dup ON work.action_log USING btree (seq DESC) WHERE (outcome = 'applied' AND action_type = 'add_criterion')"
        );
        assert_eq!(
            normalize_sql_ws(
                "CREATE INDEX  idx_dup  ON work.action_log  USING btree (seq DESC)  WHERE (outcome = 'applied' AND action_type = 'add_criterion')"
            ),
            normalize_sql_ws(&custom.equivalent_def_for("work", "idx_dup"))
        );
    }

    #[test]
    fn single_statement_guard_rejects_empty_and_multi_statements() {
        assert!(assert_single_statement("   ").is_err());
        assert!(assert_single_statement("SET lock_timeout = 0; DROP INDEX x").is_err());
        assert!(assert_single_statement("SET lock_timeout = 0;").is_ok());
        assert!(assert_single_statement("SET lock_timeout = 0").is_ok());
    }

    #[test]
    fn transient_concurrent_ddl_sqlstates_defer_instead_of_halting() {
        for state in ["57014", "40P01", "55P03", "08006"] {
            assert_eq!(
                concurrent_ddl_err(PgError::server(state, "transient"), true).code,
                "engine_index_build_invalid"
            );
            assert_eq!(
                concurrent_ddl_err(PgError::server(state, "transient"), false).code,
                "engine_index_reconcile_busy"
            );
        }
        let perm = PgError::server("42501", "permission denied");
        assert_eq!(concurrent_ddl_err(perm, true).code, "store_failure");
    }
}
