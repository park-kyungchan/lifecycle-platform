//! Same-version PostgreSQL 17 DDL activation, verification, and rollback
//! controller (`hot_fields` `STORAGE PLAIN` projection, Wave 10 Track A).
//!
//! Spawns zero processes (`specs/ont/store-pg.md` R1) and contains zero
//! `unsafe` code. Backup file trust (`openat`/`O_NOFOLLOW`/`fstat`) lives in
//! the `ont` CLI crate; this module enforces all database-side invariants:
//! ownership (`pg_proc.proowner` included), advisory locking, persisted
//! intermediate-phase guards, post-lock schema-pin re-verification, batched
//! trigger-maintained backfill, concurrent leaf index swap, R14 ACL audit
//! (using lowercase `'public'`), and same-version rollback with
//! `hold_auto_reactivate = true`.
use crate::ddl::{
    BASE_TABLES, DDL_STATE_FORMAT, DdlMode, DdlState, EXTENDED_HEADS_COLUMNS, HOT_PACK_FN_NAME,
    HOT_PACK_VERSION, HOT_TRIGGER_FN_NAME, HOT_TRIGGER_NAME, IDX_TAG_PREFIX, LEGACY_IDX_TAG_PREFIX,
    LeafIndexSpec, NOT_NULL_CHECK_NAME, create_trigger_sql, ddl_digest, leaf_index_specs,
    pack_function_sql, pack_function_tag, plain_hot_fields_stmt, quoted, revoke_packer_sql,
    stat_specs, trigger_function_sql, view_sqls,
};
use crate::wire::{
    PgConfig, PgConn, PgConnectionScope, PgError, PgParam, PgRow, bytea_bytes,
    check_pg_connection_policy,
};
use ont_core::schema::{Schema, valid_name};
use ont_sql::Refusal;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Freshness window for verified backup manifests (`N4-3`): allow up to 60 s
/// future clock skew and at most 6 hours (`21_600` s) age.
pub const BACKUP_MAX_FUTURE_SKEW_SECS: i64 = 60;
pub const BACKUP_MAX_AGE_SECS: i64 = 21_600;
/// Checkpoint `backfill_cursor` every this many updated rows in `full` mode.
const CURSOR_CHECKPOINT_ROWS: usize = 2_000;
/// Default advisory lock namespace key prefix.
pub const DDL_LOCK_PREFIX: &str = "ont_pg_ddl:";

/// Exact scratch DB naming pattern matching `scripts/ap-pg` `SCRATCH_NAME` (`N4-5`).
pub fn is_scratch_db_name(db: &str) -> bool {
    let Some(rest) = db.strip_prefix("rehearse_") else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= 54
        && rest
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Structured error returned by `ddl_ops`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DdlError {
    pub code: &'static str,
    pub message: String,
}

impl DdlError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn into_refusal(self) -> Refusal {
        Refusal {
            code: self.code,
            violations: Vec::new(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "status": "refused",
            "code": self.code,
            "message": self.message,
        })
    }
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
fn col_i64(row: &PgRow, i: usize) -> Option<i64> {
    row.get(i)?.parse::<i64>().ok()
}
fn col_bytea(row: &PgRow, i: usize) -> Option<Vec<u8>> {
    bytea_bytes(row.get(i)?)
}

fn pg_err(e: PgError) -> DdlError {
    DdlError::new("store_failure", e.to_string())
}

fn ref_err(r: Refusal) -> DdlError {
    DdlError::new(r.code, r.code)
}

/// Target domain parameters for `ont pg` commands.
#[derive(Clone, Debug)]
pub struct DdlTarget {
    pub config: PgConfig,
    pub domain: String,
    pub pg_schema: String,
    pub reader_role: Option<String>,
}

/// Parsed, FD-verified backup manifest passed from `ont` CLI into `refresh_ddl`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedBackup {
    pub format: String,
    pub database: String,
    pub pg_schema: String,
    pub dump_path: String,
    pub dump_sha256: String,
    pub dump_bytes: u64,
    pub schema_version: u64,
    pub schema_sha256: String,
    pub toc_verified: bool,
    pub toc_tables: Vec<String>,
    pub toc_partitions: Vec<String>,
    pub staging_restore_verified: bool,
    pub created_at: i64,
}

/// Options for `ont pg check-ddl`.
#[derive(Clone, Debug, Default)]
pub struct CheckOptions {
    pub expect_legacy: bool,
}

/// Options for `ont pg refresh-ddl`.
#[derive(Clone, Debug)]
pub struct RefreshOptions {
    pub mode: String,
    pub batch_size: usize,
    pub batch_sleep_ms: u64,
    pub lock_timeout_ms: u64,
    pub allow_unverified_restore: bool,
    pub clear_rollback_hold: bool,
    pub dry_run: bool,
    /// Test-only clock override (no public `--now` CLI flag, `SF3-2`).
    pub now_epoch_secs: Option<i64>,
}

impl Default for RefreshOptions {
    fn default() -> Self {
        Self {
            mode: "phased".to_string(),
            batch_size: 200,
            batch_sleep_ms: 0,
            lock_timeout_ms: 5_000,
            allow_unverified_restore: false,
            clear_rollback_hold: false,
            dry_run: false,
            now_epoch_secs: None,
        }
    }
}

/// Reason for a `rollback-ddl` transition (`W10C-F5`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RollbackReason {
    /// Manual operator emergency rollback: sets `hold_auto_reactivate = true`.
    #[default]
    Operator,
    /// Automated pack-version upgrade rollback: preserves `hold_auto_reactivate = false`
    /// and refuses if an operator hold is already active (`pg_rollback_held`).
    PackUpgrade,
}

impl RollbackReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::PackUpgrade => "pack_upgrade",
        }
    }

    pub fn parse_cli(s: &str) -> Option<Self> {
        match s {
            "operator" => Some(Self::Operator),
            "pack-upgrade" => Some(Self::PackUpgrade),
            _ => None,
        }
    }
}

/// Options for `ont pg rollback-ddl`.
#[derive(Clone, Debug)]
pub struct RollbackOptions {
    pub target: String,
    pub reason: RollbackReason,
    pub drop_column: bool,
    pub lock_timeout_ms: u64,
    pub dry_run: bool,
    pub now_epoch_secs: Option<i64>,
}

impl Default for RollbackOptions {
    fn default() -> Self {
        Self {
            target: "legacy-fields-v0".to_string(),
            reason: RollbackReason::Operator,
            drop_column: false,
            lock_timeout_ms: 5_000,
            dry_run: false,
            now_epoch_secs: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaPinRow {
    pub version: u64,
    pub sha256: String,
    pub bytes: Vec<u8>,
}

/// Snapshotted non-owner grants on relations so `DROP VIEW` / recreation never
/// breaks authorized read consumers (e.g., `ont_engine` on `corpus`).
#[derive(Clone, Debug, Default)]
pub struct PreservedGrants {
    pub schema_usage_roles: BTreeSet<String>,
    pub relation_select: BTreeMap<String, BTreeSet<String>>,
}

fn now_secs(override_now: Option<i64>) -> i64 {
    override_now.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    })
}

fn escape_lit(s: &str) -> String {
    s.replace('\'', "''")
}

/// Shared helper for `store.rs`: acquire transaction-scoped advisory lock
/// sharing the exact lock space with `refresh-ddl` / `rollback-ddl` (`MF3-2`).
pub(crate) fn try_advisory_xact_lock(conn: &mut PgConn, pg_schema: &str) -> Result<bool, PgError> {
    conn.assert_schema_allowed(pg_schema)?;
    let key = format!("{DDL_LOCK_PREFIX}{pg_schema}");
    let rows = conn.query(
        "SELECT pg_catalog.pg_try_advisory_xact_lock(pg_catalog.hashtextextended($1, 0))",
        &[PgParam::text(key)],
    )?;
    Ok(rows
        .rows
        .first()
        .and_then(|r| col_bool(r, 0))
        .unwrap_or(false))
}

fn try_advisory_session_lock(conn: &mut PgConn, pg_schema: &str) -> Result<bool, PgError> {
    let key = format!("{DDL_LOCK_PREFIX}{pg_schema}");
    let rows = conn.query(
        "SELECT pg_catalog.pg_try_advisory_lock(pg_catalog.hashtextextended($1, 0))",
        &[PgParam::text(key)],
    )?;
    Ok(rows
        .rows
        .first()
        .and_then(|r| col_bool(r, 0))
        .unwrap_or(false))
}

fn unlock_advisory_session(conn: &mut PgConn, pg_schema: &str) {
    let key = format!("{DDL_LOCK_PREFIX}{pg_schema}");
    let _ = conn.query(
        "SELECT pg_catalog.pg_advisory_unlock(pg_catalog.hashtextextended($1, 0))",
        &[PgParam::text(key)],
    );
}

/// Shared helper for `store.rs`: read persisted `ont_ddl_state_v1` from
/// `COMMENT ON SCHEMA`. Fails closed on malformed or unsupported comments.
pub(crate) fn read_ddl_state(
    conn: &mut PgConn,
    pg_schema: &str,
) -> Result<Option<DdlState>, PgError> {
    conn.assert_schema_allowed(pg_schema)?;
    let rows = conn.query(
        "SELECT pg_catalog.obj_description(n.oid, 'pg_namespace') \
         FROM pg_catalog.pg_namespace n WHERE n.nspname = $1",
        &[PgParam::text(pg_schema.to_string())],
    )?;
    let Some(comment) = rows.rows.first().and_then(|r| col_text(r, 0)) else {
        return Ok(None);
    };
    let trimmed = comment.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if let Some(state) = DdlState::parse_comment(trimmed) {
        if !matches!(
            state.phase.as_str(),
            "backfilling"
                | "validating_not_null"
                | "swapping"
                | "active"
                | "rolling_back"
                | "rolled_back"
        ) {
            return Err(PgError::client(&format!(
                "unsupported ont_ddl_state_v1 phase: {}",
                state.phase
            )));
        }
        return Ok(Some(state));
    }
    Err(PgError::client(
        "malformed or unsupported schema DDL state comment",
    ))
}

/// Shared helper for `store.rs`: snapshot non-owner `SELECT` / `USAGE` grants
/// (excluding `public`, owner, and `reader_role`) so view recreation keeps
/// `ont_engine` read access on `corpus`.
pub(crate) fn snapshot_preserved_grants(
    conn: &mut PgConn,
    pg_schema: &str,
    reader_role: Option<&str>,
) -> Result<PreservedGrants, PgError> {
    conn.assert_schema_allowed(pg_schema)?;
    let mut out = PreservedGrants::default();
    let owner_rows = conn.query(
        "SELECT pg_catalog.pg_get_userbyid(n.nspowner) FROM pg_catalog.pg_namespace n WHERE n.nspname = $1",
        &[PgParam::text(pg_schema.to_string())],
    )?;
    let owner = owner_rows
        .rows
        .first()
        .and_then(|r| col_text(r, 0))
        .unwrap_or_default()
        .to_string();
    let excluded = |grantee: &str| -> bool {
        grantee.is_empty()
            || grantee == "public"
            || grantee == owner
            || reader_role == Some(grantee)
    };
    let ns_rows = conn.query(
        "SELECT COALESCE(pg_catalog.pg_get_userbyid(a.grantee), '') \
         FROM pg_catalog.pg_namespace n, \
         LATERAL pg_catalog.aclexplode(COALESCE(n.nspacl, pg_catalog.acldefault('n', n.nspowner))) a \
         WHERE n.nspname = $1 AND a.privilege_type = 'USAGE' AND a.grantee <> 0",
        &[PgParam::text(pg_schema.to_string())],
    )?;
    for row in &ns_rows.rows {
        if let Some(g) = col_text(row, 0)
            && !excluded(g)
        {
            out.schema_usage_roles.insert(g.to_string());
        }
    }
    let rel_rows = conn.query(
        "SELECT c.relname, COALESCE(pg_catalog.pg_get_userbyid(a.grantee), '') \
         FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace, \
         LATERAL pg_catalog.aclexplode(COALESCE(c.relacl, pg_catalog.acldefault('r', c.relowner))) a \
         WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v') \
         AND a.privilege_type = 'SELECT' AND a.grantee <> 0",
        &[PgParam::text(pg_schema.to_string())],
    )?;
    for row in &rel_rows.rows {
        if let (Some(rel), Some(g)) = (col_text(row, 0), col_text(row, 1))
            && !excluded(g)
        {
            out.relation_select
                .entry(rel.to_string())
                .or_default()
                .insert(g.to_string());
        }
    }
    Ok(out)
}

/// Shared helper for `store.rs`: re-apply preserved non-owner `USAGE`/`SELECT`
/// grants onto recreated views (never granting base tables beyond what existed).
pub fn restore_preserved_grants_sql(
    pg_schema: &str,
    grants: &PreservedGrants,
    existing_rels: &BTreeSet<String>,
) -> Vec<String> {
    let s = quoted(pg_schema);
    let mut out = Vec::new();
    for role in &grants.schema_usage_roles {
        if valid_name(role) {
            out.push(format!("GRANT USAGE ON SCHEMA {s} TO {}", quoted(role)));
        }
    }
    for (rel, roles) in &grants.relation_select {
        if !existing_rels.contains(rel) {
            continue;
        }
        for role in roles {
            if valid_name(role) {
                out.push(format!(
                    "GRANT SELECT ON TABLE {s}.{} TO {}",
                    quoted(rel),
                    quoted(role)
                ));
            }
        }
    }
    out
}

fn read_latest_schema(conn: &mut PgConn, pg_schema: &str) -> Result<SchemaPinRow, DdlError> {
    let s = quoted(pg_schema);
    let rows = conn
        .query(
            &format!(
                "SELECT version, sha256, bytes FROM {s}.schema_installs ORDER BY version DESC LIMIT 1"
            ),
            &[],
        )
        .map_err(pg_err)?;
    let Some(row) = rows.rows.first() else {
        return Err(DdlError::new(
            "store_failure",
            format!("{pg_schema}.schema_installs is empty"),
        ));
    };
    let version = u64::try_from(col_i64(row, 0).unwrap_or(0))
        .map_err(|_| DdlError::new("store_failure", "invalid schema version"))?;
    let sha256 = col_text(row, 1).unwrap_or_default().to_ascii_lowercase();
    let bytes =
        col_bytea(row, 2).ok_or_else(|| DdlError::new("store_failure", "schema bytes missing"))?;
    Ok(SchemaPinRow {
        version,
        sha256,
        bytes,
    })
}

fn parse_schema(bytes: &[u8]) -> Result<Schema, DdlError> {
    Schema::parse(bytes).map_err(|e| DdlError::new("store_failure", format!("schema parse: {e}")))
}

fn list_leaf_partitions(conn: &mut PgConn, pg_schema: &str) -> Result<Vec<String>, DdlError> {
    let rows = conn
        .query(
            "SELECT c.relname \
             FROM pg_catalog.pg_inherits i \
             JOIN pg_catalog.pg_class p ON p.oid = i.inhparent \
             JOIN pg_catalog.pg_class c ON c.oid = i.inhrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 AND p.relnamespace = n.oid AND p.relname = 'heads' AND c.relispartition \
             ORDER BY c.relname",
            &[PgParam::text(pg_schema.to_string())],
        )
        .map_err(pg_err)?;
    Ok(rows
        .rows
        .iter()
        .filter_map(|r| col_text(r, 0).map(str::to_string))
        .collect())
}

fn list_existing_relations(
    conn: &mut PgConn,
    pg_schema: &str,
) -> Result<BTreeSet<String>, DdlError> {
    let rows = conn
        .query(
            "SELECT c.relname FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v')",
            &[PgParam::text(pg_schema.to_string())],
        )
        .map_err(pg_err)?;
    Ok(rows
        .rows
        .iter()
        .filter_map(|r| col_text(r, 0).map(str::to_string))
        .collect())
}

fn has_hot_fields_column(conn: &mut PgConn, pg_schema: &str) -> Result<bool, DdlError> {
    let rows = conn
        .query(
            "SELECT 1 FROM pg_catalog.pg_attribute a \
             JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 AND c.relname = 'heads' AND a.attname = 'hot_fields' AND NOT a.attisdropped",
            &[PgParam::text(pg_schema.to_string())],
        )
        .map_err(pg_err)?;
    Ok(!rows.rows.is_empty())
}

fn has_check_constraint(conn: &mut PgConn, pg_schema: &str) -> Result<Option<bool>, DdlError> {
    let rows = conn
        .query(
            "SELECT con.convalidated FROM pg_catalog.pg_constraint con \
             JOIN pg_catalog.pg_class c ON c.oid = con.conrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 AND c.relname = 'heads' AND con.conname = $2",
            &[
                PgParam::text(pg_schema.to_string()),
                PgParam::text(NOT_NULL_CHECK_NAME.to_string()),
            ],
        )
        .map_err(pg_err)?;
    Ok(rows.rows.first().and_then(|r| col_bool(r, 0)))
}

fn has_function(conn: &mut PgConn, pg_schema: &str, name: &str) -> Result<bool, DdlError> {
    let rows = conn
        .query(
            "SELECT 1 FROM pg_catalog.pg_proc p \
             JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
             WHERE n.nspname = $1 AND p.proname = $2",
            &[
                PgParam::text(pg_schema.to_string()),
                PgParam::text(name.to_string()),
            ],
        )
        .map_err(pg_err)?;
    Ok(!rows.rows.is_empty())
}

/// Complete pre-flight ownership check across schema, all managed relations,
/// partitions, views, indexes, and existing managed functions (`MF3-5`).
pub(crate) fn check_ownership(conn: &mut PgConn, pg_schema: &str) -> Result<(), DdlError> {
    conn.assert_schema_allowed(pg_schema).map_err(pg_err)?;
    let me_rows = conn
        .query(
            "SELECT current_user, rolsuper FROM pg_catalog.pg_roles WHERE rolname = current_user",
            &[],
        )
        .map_err(pg_err)?;
    let me = me_rows
        .rows
        .first()
        .and_then(|r| col_text(r, 0))
        .unwrap_or_default()
        .to_string();
    let is_super = me_rows
        .rows
        .first()
        .and_then(|r| col_bool(r, 1))
        .unwrap_or(false);
    if is_super {
        return Ok(());
    }
    let ns_rows = conn
        .query(
            "SELECT pg_catalog.pg_get_userbyid(n.nspowner) FROM pg_catalog.pg_namespace n WHERE n.nspname = $1",
            &[PgParam::text(pg_schema.to_string())],
        )
        .map_err(pg_err)?;
    let Some(ns_owner) = ns_rows.rows.first().and_then(|r| col_text(r, 0)) else {
        return Err(DdlError::new(
            "pg_owner_mismatch",
            format!("schema {pg_schema} does not exist"),
        ));
    };
    if ns_owner != me {
        return Err(DdlError::new(
            "pg_owner_mismatch",
            format!("schema {pg_schema} owned by {ns_owner}, current_user is {me}"),
        ));
    }
    let rel_rows = conn
        .query(
            "SELECT c.relname, pg_catalog.pg_get_userbyid(c.relowner) \
             FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v', 'i', 'I')",
            &[PgParam::text(pg_schema.to_string())],
        )
        .map_err(pg_err)?;
    for row in &rel_rows.rows {
        let rel = col_text(row, 0).unwrap_or_default();
        let owner = col_text(row, 1).unwrap_or_default();
        if owner != me {
            return Err(DdlError::new(
                "pg_owner_mismatch",
                format!("relation {pg_schema}.{rel} owned by {owner}, current_user is {me}"),
            ));
        }
    }
    let fn_rows = conn
        .query(
            "SELECT p.proname, pg_catalog.pg_get_userbyid(p.proowner) \
             FROM pg_catalog.pg_proc p \
             JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
             WHERE n.nspname = $1 \
             AND p.proname IN ('ont_day', 'ont_minutes', 'ont_pack_hot_fields', 'ont_heads_hot_fields_fn')",
            &[PgParam::text(pg_schema.to_string())],
        )
        .map_err(pg_err)?;
    for row in &fn_rows.rows {
        let fname = col_text(row, 0).unwrap_or_default();
        let owner = col_text(row, 1).unwrap_or_default();
        if owner != me {
            return Err(DdlError::new(
                "pg_owner_mismatch",
                format!("function {pg_schema}.{fname} owned by {owner}, current_user is {me}"),
            ));
        }
    }
    Ok(())
}

/// Audit packer & trigger function ownership (`proowner == nspowner`, even when
/// running as superuser) and zero non-owner `EXECUTE` grants (`W10C-F11`).
fn audit_packer_functions(
    conn: &mut PgConn,
    pg_schema: &str,
    reader_role: Option<&str>,
) -> Result<Vec<String>, DdlError> {
    let mut issues = Vec::new();
    let s = quoted(pg_schema);
    for (fname, sig) in [
        (HOT_PACK_FN_NAME, format!("{s}.{HOT_PACK_FN_NAME}(jsonb)")),
        (HOT_TRIGGER_FN_NAME, format!("{s}.{HOT_TRIGGER_FN_NAME}()")),
    ] {
        let oid_r = conn
            .query(
                "SELECT pg_catalog.to_regprocedure($1)::oid::text",
                &[PgParam::text(sig.clone())],
            )
            .map_err(pg_err)?;
        let Some(_oid) = oid_r.rows.first().and_then(|x| col_text(x, 0)) else {
            if has_function(conn, pg_schema, fname)? {
                issues.push(format!("missing exact function signature {sig}"));
            }
            continue;
        };
        let own_r = conn
            .query(
                "SELECT pg_catalog.pg_get_userbyid(p.proowner), pg_catalog.pg_get_userbyid(n.nspowner) \
                 FROM pg_catalog.pg_proc p \
                 JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
                 WHERE p.oid = pg_catalog.to_regprocedure($1)",
                &[PgParam::text(sig.clone())],
            )
            .map_err(pg_err)?;
        for row in &own_r.rows {
            let powner = col_text(row, 0).unwrap_or_default();
            let nowner = col_text(row, 1).unwrap_or_default();
            if powner != nowner {
                issues.push(format!(
                    "function {sig} proowner={powner} != schema owner {nowner}"
                ));
            }
        }
        let r = conn
            .query(
                "SELECT pg_catalog.has_function_privilege('public', $1, 'EXECUTE')",
                &[PgParam::text(sig.clone())],
            )
            .map_err(pg_err)?;
        if r.rows.first().and_then(|x| col_bool(x, 0)).unwrap_or(false) {
            issues.push(format!("public holds EXECUTE on {sig}"));
        }
        if let Some(reader) = reader_role {
            let r = conn
                .query(
                    "SELECT pg_catalog.has_function_privilege($1, $2, 'EXECUTE')",
                    &[
                        PgParam::text(reader.to_string()),
                        PgParam::text(sig.clone()),
                    ],
                )
                .map_err(pg_err)?;
            if r.rows.first().and_then(|x| col_bool(x, 0)).unwrap_or(false) {
                issues.push(format!("{reader} holds EXECUTE on {sig}"));
            }
        }
        let non_owner_exec = conn
            .query(
                "SELECT COALESCE(pg_catalog.pg_get_userbyid(a.grantee), 'public'), a.privilege_type \
                 FROM pg_catalog.pg_proc p, \
                 LATERAL pg_catalog.aclexplode(COALESCE(p.proacl, pg_catalog.acldefault('f', p.proowner))) a \
                 WHERE p.oid = pg_catalog.to_regprocedure($1) AND a.grantee <> p.proowner",
                &[PgParam::text(sig.clone())],
            )
            .map_err(pg_err)?;
        for row in &non_owner_exec.rows {
            issues.push(format!(
                "unexpected function grant on {sig}: {} {}",
                col_text(row, 0).unwrap_or_default(),
                col_text(row, 1).unwrap_or_default()
            ));
        }
    }
    Ok(issues)
}

/// Audit ACL invariants inside a TX or during `check-ddl`. Always uses
/// lowercase `'public'` (`N4-1`).
pub(crate) fn audit_acls(
    conn: &mut PgConn,
    pg_schema: &str,
    reader_role: Option<&str>,
    expect_views: &[String],
) -> Result<Vec<String>, DdlError> {
    conn.assert_schema_allowed(pg_schema).map_err(pg_err)?;
    let mut issues = Vec::new();
    let s = quoted(pg_schema);
    // 0. W10C-F11: forbid kcpalantir_ro as reader_role on work (R14 would grant view SELECT).
    if pg_schema == "work" && reader_role == Some("kcpalantir_ro") {
        issues.push("kcpalantir_ro must never be configured as reader_role on work".to_string());
    }
    // 1. Schema CREATE / USAGE for lowercase 'public' (N4-1), and reader_role USAGE / no CREATE.
    for priv_name in ["CREATE", "USAGE"] {
        let r = conn
            .query(
                "SELECT pg_catalog.has_schema_privilege('public', $1, $2)",
                &[
                    PgParam::text(pg_schema.to_string()),
                    PgParam::text(priv_name.to_string()),
                ],
            )
            .map_err(pg_err)?;
        if r.rows.first().and_then(|x| col_bool(x, 0)).unwrap_or(false) {
            issues.push(format!("public holds {priv_name} on schema {pg_schema}"));
        }
    }
    if let Some(reader) = reader_role {
        let r_create = conn
            .query(
                "SELECT pg_catalog.has_schema_privilege($1, $2, 'CREATE')",
                &[
                    PgParam::text(reader.to_string()),
                    PgParam::text(pg_schema.to_string()),
                ],
            )
            .map_err(pg_err)?;
        if r_create
            .rows
            .first()
            .and_then(|x| col_bool(x, 0))
            .unwrap_or(false)
        {
            issues.push(format!("{reader} holds CREATE on schema {pg_schema}"));
        }
        let r_usage = conn
            .query(
                "SELECT pg_catalog.has_schema_privilege($1, $2, 'USAGE')",
                &[
                    PgParam::text(reader.to_string()),
                    PgParam::text(pg_schema.to_string()),
                ],
            )
            .map_err(pg_err)?;
        if !r_usage
            .rows
            .first()
            .and_then(|x| col_bool(x, 0))
            .unwrap_or(false)
        {
            issues.push(format!("{reader} lacks USAGE on schema {pg_schema}"));
        }
    }
    // 2. Packer & trigger functions: proowner must match schema owner (even when
    // audited as superuser, W10C-F11), and neither 'public', reader_role, nor
    // any non-owner role may hold EXECUTE.
    issues.extend(audit_packer_functions(conn, pg_schema, reader_role)?);
    // 3. Base functions must not be executable by 'public'; reader_role must hold EXECUTE.
    for sig in [
        format!("{s}.ont_day(bigint)"),
        format!("{s}.ont_minutes(bigint, bigint)"),
    ] {
        let r = conn
            .query(
                "SELECT pg_catalog.has_function_privilege('public', $1, 'EXECUTE')",
                &[PgParam::text(sig.clone())],
            )
            .map_err(pg_err)?;
        if r.rows.first().and_then(|x| col_bool(x, 0)).unwrap_or(false) {
            issues.push(format!("public holds EXECUTE on {sig}"));
        }
        if let Some(reader) = reader_role {
            let r2 = conn
                .query(
                    "SELECT pg_catalog.has_function_privilege($1, $2, 'EXECUTE')",
                    &[
                        PgParam::text(reader.to_string()),
                        PgParam::text(sig.clone()),
                    ],
                )
                .map_err(pg_err)?;
            if !r2
                .rows
                .first()
                .and_then(|x| col_bool(x, 0))
                .unwrap_or(false)
            {
                issues.push(format!("{reader} lacks EXECUTE on {sig}"));
            }
        }
    }
    // 4. Base tables & partitions: neither 'public' nor reader_role may hold SELECT/INSERT/UPDATE/DELETE/TRUNCATE.
    let mut base_and_parts: Vec<String> = BASE_TABLES.iter().map(|t| t.to_string()).collect();
    base_and_parts.extend(list_leaf_partitions(conn, pg_schema)?);
    for t in &base_and_parts {
        let fq = format!("{s}.{}", quoted(t));
        for priv_name in ["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE"] {
            let r = conn
                .query(
                    "SELECT pg_catalog.has_table_privilege('public', $1, $2)",
                    &[
                        PgParam::text(fq.clone()),
                        PgParam::text(priv_name.to_string()),
                    ],
                )
                .map_err(pg_err)?;
            if r.rows.first().and_then(|x| col_bool(x, 0)).unwrap_or(false) {
                issues.push(format!("public holds {priv_name} on {fq}"));
            }
            if let Some(reader) = reader_role {
                let r = conn
                    .query(
                        "SELECT pg_catalog.has_table_privilege($1, $2, $3)",
                        &[
                            PgParam::text(reader.to_string()),
                            PgParam::text(fq.clone()),
                            PgParam::text(priv_name.to_string()),
                        ],
                    )
                    .map_err(pg_err)?;
                if r.rows.first().and_then(|x| col_bool(x, 0)).unwrap_or(false) {
                    issues.push(format!("{reader} holds {priv_name} on {fq}"));
                }
            }
        }
    }
    // Check zero unexpected column-level grants on base tables, partitions, and views.
    let col_acl = conn
        .query(
            "SELECT c.relname, a.attname, COALESCE(pg_catalog.pg_get_userbyid(x.grantee), 'public'), x.privilege_type \
             FROM pg_catalog.pg_attribute a \
             JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace, \
             LATERAL pg_catalog.aclexplode(a.attacl) x \
             WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v') AND a.attacl IS NOT NULL AND x.grantee <> c.relowner",
            &[PgParam::text(pg_schema.to_string())],
        )
        .map_err(pg_err)?;
    for row in &col_acl.rows {
        issues.push(format!(
            "unexpected column grant on {pg_schema}.{}.{}: {} {}",
            col_text(row, 0).unwrap_or_default(),
            col_text(row, 1).unwrap_or_default(),
            col_text(row, 2).unwrap_or_default(),
            col_text(row, 3).unwrap_or_default()
        ));
    }
    // 5. Public must hold no SELECT on views; reader_role must hold SELECT on every view.
    for v in expect_views {
        let fq = format!("{s}.{}", quoted(v));
        let r = conn
            .query(
                "SELECT pg_catalog.has_table_privilege('public', $1, 'SELECT')",
                &[PgParam::text(fq.clone())],
            )
            .map_err(pg_err)?;
        if r.rows.first().and_then(|x| col_bool(x, 0)).unwrap_or(false) {
            issues.push(format!("public holds SELECT on view {fq}"));
        }
        if let Some(reader) = reader_role {
            let r = conn
                .query(
                    "SELECT pg_catalog.has_table_privilege($1, $2, 'SELECT')",
                    &[PgParam::text(reader.to_string()), PgParam::text(fq.clone())],
                )
                .map_err(pg_err)?;
            if !r.rows.first().and_then(|x| col_bool(x, 0)).unwrap_or(false) {
                issues.push(format!("{reader} lacks SELECT on view {fq}"));
            }
        }
    }
    // 6. On reader-less schemas (`work`), verify zero non-owner grants exist.
    if reader_role.is_none() {
        let owner_rows = conn
            .query(
                "SELECT pg_catalog.pg_get_userbyid(n.nspowner) FROM pg_catalog.pg_namespace n WHERE n.nspname = $1",
                &[PgParam::text(pg_schema.to_string())],
            )
            .map_err(pg_err)?;
        let owner = owner_rows
            .rows
            .first()
            .and_then(|r| col_text(r, 0))
            .unwrap_or_default()
            .to_string();
        let bad_ns = conn
            .query(
                "SELECT pg_catalog.pg_get_userbyid(a.grantee), a.privilege_type \
                 FROM pg_catalog.pg_namespace n, \
                 LATERAL pg_catalog.aclexplode(COALESCE(n.nspacl, pg_catalog.acldefault('n', n.nspowner))) a \
                 WHERE n.nspname = $1 AND a.grantee <> n.nspowner",
                &[PgParam::text(pg_schema.to_string())],
            )
            .map_err(pg_err)?;
        for row in &bad_ns.rows {
            issues.push(format!(
                "unexpected schema grant on {pg_schema} (owner {owner}): {:?} {:?}",
                col_text(row, 0),
                col_text(row, 1)
            ));
        }
        let bad_rel = conn
            .query(
                "SELECT c.relname, COALESCE(pg_catalog.pg_get_userbyid(a.grantee), 'public'), a.privilege_type \
                 FROM pg_catalog.pg_class c \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace, \
                 LATERAL pg_catalog.aclexplode(COALESCE(c.relacl, pg_catalog.acldefault('r', c.relowner))) a \
                 WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v') AND a.grantee <> c.relowner",
                &[PgParam::text(pg_schema.to_string())],
            )
            .map_err(pg_err)?;
        for row in &bad_rel.rows {
            issues.push(format!(
                "unexpected relation grant on {pg_schema}.{}: {} {}",
                col_text(row, 0).unwrap_or_default(),
                col_text(row, 1).unwrap_or_default(),
                col_text(row, 2).unwrap_or_default()
            ));
        }
    }
    Ok(issues)
}

fn verify_backup_manifest(
    target: &DdlTarget,
    backup: &VerifiedBackup,
    live_pin: &SchemaPinRow,
    live_partitions: &[String],
    allow_unverified_restore: bool,
    now_epoch_secs: Option<i64>,
) -> Result<(), DdlError> {
    if backup.format != "ap_pg_backup_verify_v1" {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!("unexpected manifest format: {}", backup.format),
        ));
    }
    if backup.database != target.config.database || backup.pg_schema != target.pg_schema {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!(
                "manifest targets {}/{} but command targets {}/{}",
                backup.database, backup.pg_schema, target.config.database, target.pg_schema
            ),
        ));
    }
    if !backup.toc_verified {
        return Err(DdlError::new("pg_backup_invalid", "toc_verified is false"));
    }
    let toc_tables: BTreeSet<&str> = backup.toc_tables.iter().map(String::as_str).collect();
    for t in BASE_TABLES {
        if !toc_tables.contains(t) {
            return Err(DdlError::new(
                "pg_backup_invalid",
                format!("manifest toc_tables missing {t}"),
            ));
        }
    }
    let toc_parts: BTreeSet<&str> = backup.toc_partitions.iter().map(String::as_str).collect();
    for p in live_partitions {
        if !toc_parts.contains(p.as_str()) {
            return Err(DdlError::new(
                "pg_backup_invalid",
                format!("manifest toc_partitions missing live partition {p}"),
            ));
        }
    }
    if !backup.staging_restore_verified {
        if !allow_unverified_restore {
            return Err(DdlError::new(
                "pg_backup_invalid",
                "staging_restore_verified is false (required for production mutations)",
            ));
        }
        if !is_scratch_db_name(&target.config.database) {
            return Err(DdlError::new(
                "pg_backup_invalid",
                format!(
                    "--allow-unverified-restore refused on non-scratch database {}",
                    target.config.database
                ),
            ));
        }
    }
    let age = now_secs(now_epoch_secs) - backup.created_at;
    if !(-BACKUP_MAX_FUTURE_SKEW_SECS..=BACKUP_MAX_AGE_SECS).contains(&age) {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!(
                "backup manifest age {age}s outside [-{BACKUP_MAX_FUTURE_SKEW_SECS}, {BACKUP_MAX_AGE_SECS}]"
            ),
        ));
    }
    if backup.schema_version != live_pin.version
        || backup.schema_sha256.to_ascii_lowercase() != live_pin.sha256
    {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!(
                "manifest pin ({}, {}) != live pin ({}, {})",
                backup.schema_version, backup.schema_sha256, live_pin.version, live_pin.sha256
            ),
        ));
    }
    Ok(())
}

/// Read-only verification of PG17 DDL state, storage strategies (`STORAGE PLAIN`
/// on `hot_fields` and `x`/`m` on the other 5 varlena columns per `N4-2`),
/// trigger, packer tag, leaf indexes, statistics, and ACLs (`N4-1`).
pub fn check_ddl(target: &DdlTarget, opts: &CheckOptions) -> Result<Value, DdlError> {
    let mut conn = PgConn::connect_checked(
        &target.config,
        PgConnectionScope::Domain {
            domain: &target.domain,
            pg_schema: &target.pg_schema,
            schema: None,
        },
    )
    .map_err(pg_err)?;
    conn.assert_schema_allowed(&target.pg_schema)
        .map_err(pg_err)?;
    check_ownership(&mut conn, &target.pg_schema)?;
    let pin = read_latest_schema(&mut conn, &target.pg_schema)?;
    let schema = parse_schema(&pin.bytes)?;
    check_pg_connection_policy(
        conn.database(),
        &target.domain,
        &target.pg_schema,
        Some(&schema),
    )
    .map_err(pg_err)?;
    let state = read_ddl_state(&mut conn, &target.pg_schema).map_err(pg_err)?;
    let expected_hot_digest = ddl_digest(
        &schema,
        &pin.sha256,
        &target.pg_schema,
        target.reader_role.as_deref(),
        HOT_PACK_VERSION,
    )
    .map_err(ref_err)?;
    let expected_legacy_digest = ddl_digest(
        &schema,
        &pin.sha256,
        &target.pg_schema,
        target.reader_role.as_deref(),
        0,
    )
    .map_err(ref_err)?;
    let mut drift = Vec::new();
    let phase = state
        .as_ref()
        .map(|st| st.phase.as_str())
        .unwrap_or("legacy_v0");
    let hold_auto_reactivate = state
        .as_ref()
        .map(|st| st.hold_auto_reactivate)
        .unwrap_or(false);
    let rollback_reason = state.as_ref().and_then(|st| st.rollback_reason.clone());
    let target_pack_version = state.as_ref().and_then(|st| st.target_pack_version);
    let needs_full_recompute = state
        .as_ref()
        .map(|st| st.needs_full_recompute)
        .unwrap_or(false);
    let hot_pack_version = state.as_ref().map(|st| st.hot_pack_version).unwrap_or(0);
    let pack_upgrade_required = hot_pack_version > 0
        && hot_pack_version < HOT_PACK_VERSION
        && state
            .as_ref()
            .is_some_and(|st| st.phase == "active" || st.is_forward_intermediate());
    let pack_version_newer = hot_pack_version > HOT_PACK_VERSION
        || target_pack_version.is_some_and(|v| v > HOT_PACK_VERSION);
    let installed_digest = state.as_ref().and_then(|st| st.ddl_digest.clone());
    let checking_legacy = opts.expect_legacy;
    let (_, views) = view_sqls(&schema, &target.pg_schema, !checking_legacy).map_err(ref_err)?;

    // N4-2: Check the 5 other varlena columns keep attstorage IN ('x', 'm').
    let mut check_rels = vec!["heads".to_string()];
    check_rels.extend(list_leaf_partitions(&mut conn, &target.pg_schema)?);
    for rel in &check_rels {
        let rows = conn
            .query(
                "SELECT a.attname, a.attstorage::text \
                 FROM pg_catalog.pg_attribute a \
                 JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = $2 AND NOT a.attisdropped AND a.attnum > 0",
                &[
                    PgParam::text(target.pg_schema.clone()),
                    PgParam::text(rel.clone()),
                ],
            )
            .map_err(pg_err)?;
        let mut cols: BTreeMap<String, String> = BTreeMap::new();
        for r in &rows.rows {
            if let (Some(n), Some(st)) = (col_text(r, 0), col_text(r, 1)) {
                cols.insert(n.to_string(), st.to_string());
            }
        }
        for col in EXTENDED_HEADS_COLUMNS {
            match cols.get(col) {
                None => drift.push(format!("{}.{rel}.{col} missing (N4-2)", target.pg_schema)),
                Some(st) if !matches!(st.as_str(), "x" | "m") => drift.push(format!(
                    "{}.{rel}.{col} attstorage={st} (expected x or m)",
                    target.pg_schema
                )),
                Some(_) => {}
            }
        }
    }

    if checking_legacy {
        if !matches!(phase, "legacy_v0" | "rolled_back") {
            drift.push(format!("expected legacy/rolled_back phase, got {phase}"));
        }
        let trg_rows = conn
            .query(
                "SELECT 1 FROM pg_catalog.pg_trigger t \
                 JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = 'heads' AND t.tgname = $2 AND NOT t.tgisinternal",
                &[
                    PgParam::text(target.pg_schema.clone()),
                    PgParam::text(HOT_TRIGGER_NAME.to_string()),
                ],
            )
            .map_err(pg_err)?;
        if !trg_rows.rows.is_empty() {
            drift.push("hot_fields trigger still present in legacy state".to_string());
        }
        // Verify legacy views, leaf indexes, and statistics exist and do NOT reference hot_fields.
        let view_rows = conn
            .query(
                "SELECT c.relname, COALESCE(array_to_string(c.reloptions, ','), ''), pg_catalog.pg_get_viewdef(c.oid) \
                 FROM pg_catalog.pg_class c \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relkind = 'v'",
                &[PgParam::text(target.pg_schema.clone())],
            )
            .map_err(pg_err)?;
        let mut live_views: BTreeMap<String, (String, String)> = BTreeMap::new();
        for r in &view_rows.rows {
            if let (Some(n), Some(o), Some(vd)) = (col_text(r, 0), col_text(r, 1), col_text(r, 2)) {
                live_views.insert(n.to_string(), (o.to_string(), vd.to_string()));
            }
        }
        for v in &views {
            match live_views.get(v) {
                None => drift.push(format!("missing legacy view {v}")),
                Some((opts_s, vd)) => {
                    if opts_s.contains("security_invoker=true") {
                        drift.push(format!("legacy view {v} has security_invoker=true"));
                    }
                    if vd.contains("hot_fields") {
                        drift.push(format!("legacy view {v} references hot_fields"));
                    }
                }
            }
        }
        let specs = leaf_index_specs(&schema, &target.pg_schema, false).map_err(ref_err)?;
        let idx_rows = conn
            .query(
                "SELECT ci.relname, ct.relname, ix.indisvalid, ix.indisready, pg_catalog.pg_get_indexdef(ci.oid) \
                 FROM pg_catalog.pg_index ix \
                 JOIN pg_catalog.pg_class ci ON ci.oid = ix.indexrelid \
                 JOIN pg_catalog.pg_class ct ON ct.oid = ix.indrelid \
                 JOIN pg_catalog.pg_namespace n ON n.oid = ci.relnamespace \
                 WHERE n.nspname = $1 AND ci.relname LIKE 'idx\\_ont\\_%'",
                &[PgParam::text(target.pg_schema.clone())],
            )
            .map_err(pg_err)?;
        let mut live_idx: BTreeMap<String, (String, bool, bool, String)> = BTreeMap::new();
        for r in &idx_rows.rows {
            let name = col_text(r, 0).unwrap_or_default().to_string();
            let tbl = col_text(r, 1).unwrap_or_default().to_string();
            let valid = col_bool(r, 2).unwrap_or(false);
            let ready = col_bool(r, 3).unwrap_or(false);
            let def = col_text(r, 4).unwrap_or_default().to_string();
            if tbl == "heads" {
                drift.push(format!("parent index {name} on heads"));
            }
            if name.starts_with("idx_ont_s1_") || name.starts_with("idx_ont_r0_") {
                drift.push(format!("leftover staged index {name}"));
            }
            live_idx.insert(name, (tbl, valid, ready, def));
        }
        for spec in &specs {
            match live_idx.get(&spec.canonical_name) {
                None => drift.push(format!("missing legacy index {}", spec.canonical_name)),
                Some((tbl, valid, ready, def)) => {
                    if tbl != &spec.leaf_part || !valid || !ready {
                        drift.push(format!(
                            "legacy index {} invalid/misattached (tbl={tbl}, valid={valid}, ready={ready})",
                            spec.canonical_name
                        ));
                    }
                    if !def.contains("USING btree")
                        || !def.contains("NOT retracted")
                        || def.contains("hot_fields")
                    {
                        drift.push(format!(
                            "legacy index {} def mismatch: {def}",
                            spec.canonical_name
                        ));
                    }
                }
            }
        }
    } else {
        if phase != "active" {
            drift.push(format!("phase={phase} (expected active)"));
        }
        if hot_pack_version != HOT_PACK_VERSION {
            drift.push(format!(
                "hot_pack_version={hot_pack_version} (expected {HOT_PACK_VERSION})"
            ));
        }
        if installed_digest.as_deref() != Some(expected_hot_digest.as_str()) {
            drift.push("ddl_digest mismatch".to_string());
        }
        // Check hot_fields attstorage = 'p' and attnotnull = true on heads & every leaf.
        for rel in &check_rels {
            let rows = conn
                .query(
                    "SELECT a.attstorage::text, a.attnotnull \
                     FROM pg_catalog.pg_attribute a \
                     JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
                     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = $1 AND c.relname = $2 AND a.attname = 'hot_fields' AND NOT a.attisdropped",
                    &[
                        PgParam::text(target.pg_schema.clone()),
                        PgParam::text(rel.clone()),
                    ],
                )
                .map_err(pg_err)?;
            match rows.rows.first() {
                None => drift.push(format!("{}.{rel} missing hot_fields", target.pg_schema)),
                Some(r) => {
                    let st = col_text(r, 0).unwrap_or_default();
                    let nn = col_bool(r, 1).unwrap_or(false);
                    if st != "p" {
                        drift.push(format!(
                            "{}.{rel}.hot_fields attstorage={st} (expected p)",
                            target.pg_schema
                        ));
                    }
                    if !nn {
                        drift.push(format!("{}.{rel}.hot_fields is nullable", target.pg_schema));
                    }
                }
            }
        }
        // Check trigger enabled on heads.
        let trg_rows = conn
            .query(
                "SELECT t.tgenabled::text, pg_catalog.pg_get_triggerdef(t.oid) \
                 FROM pg_catalog.pg_trigger t \
                 JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = 'heads' AND t.tgname = $2 AND NOT t.tgisinternal",
                &[
                    PgParam::text(target.pg_schema.clone()),
                    PgParam::text(HOT_TRIGGER_NAME.to_string()),
                ],
            )
            .map_err(pg_err)?;
        match trg_rows.rows.first() {
            None => drift.push("missing ont_heads_hot_fields_trg".to_string()),
            Some(r) => {
                let en = col_text(r, 0).unwrap_or_default();
                let def = col_text(r, 1).unwrap_or_default();
                if en != "O" {
                    drift.push(format!("trigger tgenabled={en} (expected O)"));
                }
                if !def.contains("BEFORE INSERT OR UPDATE OF fields, hot_fields") {
                    drift.push(format!("unexpected triggerdef: {def}"));
                }
            }
        }
        // Check packer function comment tag.
        let expected_pack_tag = pack_function_tag(&target.pg_schema).map_err(ref_err)?;
        let expected_pack_body =
            crate::ddl::pack_function_body_pub(&target.pg_schema).map_err(ref_err)?;
        let fn_rows = conn
            .query(
                "SELECT pg_catalog.obj_description(p.oid, 'pg_proc'), p.prosrc \
                 FROM pg_catalog.pg_proc p \
                 JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
                 WHERE n.nspname = $1 AND p.proname = $2",
                &[
                    PgParam::text(target.pg_schema.clone()),
                    PgParam::text(HOT_PACK_FN_NAME.to_string()),
                ],
            )
            .map_err(pg_err)?;
        match fn_rows.rows.first() {
            Some(r) => {
                if col_text(r, 0) != Some(expected_pack_tag.as_str()) {
                    drift.push(format!("packer tag mismatch: {:?}", col_text(r, 0)));
                }
                if col_text(r, 1).map(str::trim) != Some(expected_pack_body.trim()) {
                    drift.push("packer prosrc body mismatch".to_string());
                }
            }
            None => drift.push("missing ont_pack_hot_fields function".to_string()),
        }
        // Check trigger function prosrc body matches canonical body.
        let tf_rows = conn
            .query(
                "SELECT p.prosrc FROM pg_catalog.pg_proc p \
                 JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
                 WHERE n.nspname = $1 AND p.proname = $2",
                &[
                    PgParam::text(target.pg_schema.clone()),
                    PgParam::text(HOT_TRIGGER_FN_NAME.to_string()),
                ],
            )
            .map_err(pg_err)?;
        let s = quoted(&target.pg_schema);
        let expected_tf_assign = format!("NEW.hot_fields := {s}.{HOT_PACK_FN_NAME}(NEW.fields);");
        match tf_rows.rows.first().and_then(|r| col_text(r, 0)) {
            Some(src) if src.contains(&expected_tf_assign) && src.contains("RETURN NEW;") => {}
            other => drift.push(format!("trigger function prosrc mismatch: {other:?}")),
        }
        // Check all expected object_* and link_* views exist with security_invoker = false and expected body.
        let view_rows = conn
            .query(
                "SELECT c.relname, COALESCE(array_to_string(c.reloptions, ','), ''), pg_catalog.pg_get_viewdef(c.oid) \
                 FROM pg_catalog.pg_class c \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relkind = 'v'",
                &[PgParam::text(target.pg_schema.clone())],
            )
            .map_err(pg_err)?;
        let mut live_views: BTreeMap<String, (String, String)> = BTreeMap::new();
        for r in &view_rows.rows {
            if let (Some(n), Some(o), Some(vd)) = (col_text(r, 0), col_text(r, 1), col_text(r, 2)) {
                live_views.insert(n.to_string(), (o.to_string(), vd.to_string()));
            }
        }
        for v in &views {
            match live_views.get(v) {
                None => drift.push(format!("missing view {v}")),
                Some((opts_s, vd)) => {
                    if opts_s.contains("security_invoker=true") {
                        drift.push(format!("view {v} has security_invoker=true"));
                    }
                    if v.starts_with("object_") && !vd.contains("NOT retracted") {
                        drift.push(format!("view {v} missing NOT retracted filter"));
                    }
                }
            }
        }
        // Check leaf partition triggers are cloned, enabled ('O'), and match expected definition.
        for leaf in &check_rels {
            if leaf == "heads" {
                continue;
            }
            let lt_rows = conn
                .query(
                    "SELECT t.tgenabled::text, pg_catalog.pg_get_triggerdef(t.oid) FROM pg_catalog.pg_trigger t \
                     JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid \
                     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = $1 AND c.relname = $2 AND t.tgname = $3 AND NOT t.tgisinternal",
                    &[
                        PgParam::text(target.pg_schema.clone()),
                        PgParam::text(leaf.clone()),
                        PgParam::text(HOT_TRIGGER_NAME.to_string()),
                    ],
                )
                .map_err(pg_err)?;
            match lt_rows.rows.first() {
                Some(r) => {
                    let en = col_text(r, 0).unwrap_or_default();
                    let def = col_text(r, 1).unwrap_or_default();
                    if en != "O" {
                        drift.push(format!("leaf {leaf} trigger state={en} (expected O)"));
                    }
                    if !def.contains("BEFORE INSERT OR UPDATE OF fields, hot_fields") {
                        drift.push(format!("leaf {leaf} triggerdef mismatch: {def}"));
                    }
                }
                None => drift.push(format!("leaf {leaf} missing trigger {HOT_TRIGGER_NAME}")),
            }
        }
        // Check all expected leaf indexes have indisvalid/indisready and ont-idx:v2: tag.
        let specs = leaf_index_specs(&schema, &target.pg_schema, true).map_err(ref_err)?;
        let idx_rows = conn
            .query(
                "SELECT ci.relname, ct.relname, ix.indisvalid, ix.indisready, \
                 pg_catalog.obj_description(ci.oid, 'pg_class'), \
                 pg_catalog.pg_get_indexdef(ci.oid) \
                 FROM pg_catalog.pg_index ix \
                 JOIN pg_catalog.pg_class ci ON ci.oid = ix.indexrelid \
                 JOIN pg_catalog.pg_class ct ON ct.oid = ix.indrelid \
                 JOIN pg_catalog.pg_namespace n ON n.oid = ci.relnamespace \
                 WHERE n.nspname = $1 AND ci.relname LIKE 'idx\\_ont\\_%'",
                &[PgParam::text(target.pg_schema.clone())],
            )
            .map_err(pg_err)?;
        let mut live_idx: BTreeMap<String, (String, bool, bool, Option<String>, String)> =
            BTreeMap::new();
        for r in &idx_rows.rows {
            let name = col_text(r, 0).unwrap_or_default().to_string();
            let tbl = col_text(r, 1).unwrap_or_default().to_string();
            let valid = col_bool(r, 2).unwrap_or(false);
            let ready = col_bool(r, 3).unwrap_or(false);
            let tag = col_text(r, 4).map(str::to_string);
            let def = col_text(r, 5).unwrap_or_default().to_string();
            if tbl == "heads" {
                drift.push(format!("parent index {name} on heads"));
            }
            if name.starts_with("idx_ont_s1_") || name.starts_with("idx_ont_r0_") {
                drift.push(format!("leftover staged index {name}"));
            }
            live_idx.insert(name, (tbl, valid, ready, tag, def));
        }
        for spec in &specs {
            match live_idx.get(&spec.canonical_name) {
                None => drift.push(format!("missing index {}", spec.canonical_name)),
                Some((tbl, valid, ready, tag, def)) => {
                    if tbl != &spec.leaf_part {
                        drift.push(format!(
                            "index {} attached to {tbl}, expected {}",
                            spec.canonical_name, spec.leaf_part
                        ));
                    }
                    if !valid || !ready {
                        drift.push(format!(
                            "index {} invalid/unready (valid={valid}, ready={ready})",
                            spec.canonical_name
                        ));
                    }
                    if tag.as_deref() != Some(spec.tag.as_str()) {
                        drift.push(format!("index {} tag mismatch", spec.canonical_name));
                    }
                    if !def.contains("USING btree")
                        || !def.contains("NOT retracted")
                        || !def.contains("hot_fields")
                    {
                        drift.push(format!("index {} def mismatch: {def}", spec.canonical_name));
                    }
                }
            }
        }
        // Check extended statistics tags.
        let st_specs = stat_specs(&schema, true).map_err(ref_err)?;
        let st_rows = conn
            .query(
                "SELECT x.stxname, t.relname, pg_catalog.obj_description(x.oid, 'pg_statistic_ext'), \
                 pg_catalog.pg_get_statisticsobjdef(x.oid) \
                 FROM pg_catalog.pg_statistic_ext x \
                 JOIN pg_catalog.pg_class t ON t.oid = x.stxrelid \
                 JOIN pg_catalog.pg_namespace n ON n.oid = x.stxnamespace \
                 WHERE n.nspname = $1 AND x.stxname LIKE 'stat\\_ont\\_%'",
                &[PgParam::text(target.pg_schema.clone())],
            )
            .map_err(pg_err)?;
        let mut live_stats: BTreeMap<String, (String, Option<String>, String)> = BTreeMap::new();
        for r in &st_rows.rows {
            live_stats.insert(
                col_text(r, 0).unwrap_or_default().to_string(),
                (
                    col_text(r, 1).unwrap_or_default().to_string(),
                    col_text(r, 2).map(str::to_string),
                    col_text(r, 3).unwrap_or_default().to_string(),
                ),
            );
        }
        for spec in &st_specs {
            match live_stats.get(&spec.name) {
                None => drift.push(format!("missing statistics {}", spec.name)),
                Some((tbl, tag, def)) => {
                    if tbl != &spec.leaf_part {
                        drift.push(format!(
                            "statistics {} attached to {tbl}, expected {}",
                            spec.name, spec.leaf_part
                        ));
                    }
                    if tag.as_deref() != Some(spec.tag.as_str()) {
                        drift.push(format!("statistics {} tag mismatch", spec.name));
                    }
                    if !def.contains("(mcv)")
                        || !def.contains("retracted")
                        || !def.contains("hot_fields")
                    {
                        drift.push(format!("statistics {} def mismatch: {def}", spec.name));
                    }
                }
            }
        }
    }

    // ACL audit (always lowercase 'public', N4-1).
    let acl_issues = audit_acls(
        &mut conn,
        &target.pg_schema,
        target.reader_role.as_deref(),
        &views,
    )?;
    drift.extend(acl_issues);

    // M-4: Read-only probe for ENGINE_ACTION_LOG_INDEXES surfaced separately
    // from `drift_reasons` so missing/INVALID engine indexes are visible
    // without triggering idx_ont_% drift or full hot_fields refreshes.
    let (engine_indexes_ok, engine_indexes) =
        crate::engine_indexes::probe_engine_indexes(&mut conn, &target.pg_schema)?;

    let ok = drift.is_empty();
    Ok(json!({
        "status": if ok { "ok" } else { "drift" },
        "ok": ok,
        "domain": target.domain,
        "database": target.config.database,
        "pg_schema": target.pg_schema,
        "reader_role": target.reader_role,
        "schema_version": pin.version,
        "schema_sha256": pin.sha256,
        "phase": phase,
        "hot_pack_version": hot_pack_version,
        "expected_hot_pack_version": HOT_PACK_VERSION,
        "installed_ddl_digest": installed_digest,
        "expected_ddl_digest": if checking_legacy { expected_legacy_digest } else { expected_hot_digest },
        "hold_auto_reactivate": hold_auto_reactivate,
        "rollback_reason": rollback_reason,
        "target_pack_version": target_pack_version,
        "pack_upgrade_required": pack_upgrade_required,
        "pack_version_newer": pack_version_newer,
        "needs_full_recompute": needs_full_recompute,
        "drift_reasons": drift,
        "engine_indexes_ok": engine_indexes_ok,
        "engine_indexes": engine_indexes,
    }))
}

fn ensure_staged_indexes(
    conn: &mut PgConn,
    pg_schema: &str,
    specs: &[LeafIndexSpec],
    use_rollback_prefix: bool,
) -> Result<(usize, usize), DdlError> {
    let s = quoted(pg_schema);
    let mut created = 0usize;
    let mut reused = 0usize;
    let tag_prefix = if use_rollback_prefix {
        LEGACY_IDX_TAG_PREFIX
    } else {
        IDX_TAG_PREFIX
    };
    let rows = conn
        .query(
            "SELECT ci.relname, ix.indisvalid, ix.indisready, \
             pg_catalog.obj_description(ci.oid, 'pg_class') \
             FROM pg_catalog.pg_index ix \
             JOIN pg_catalog.pg_class ci ON ci.oid = ix.indexrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = ci.relnamespace \
             WHERE n.nspname = $1 AND ci.relname LIKE $2",
            &[
                PgParam::text(pg_schema.to_string()),
                PgParam::text(if use_rollback_prefix {
                    "idx\\_ont\\_r0\\_%".to_string()
                } else {
                    "idx\\_ont\\_s1\\_%".to_string()
                }),
            ],
        )
        .map_err(pg_err)?;
    let mut existing: BTreeMap<String, (bool, bool, Option<String>)> = BTreeMap::new();
    for r in &rows.rows {
        existing.insert(
            col_text(r, 0).unwrap_or_default().to_string(),
            (
                col_bool(r, 1).unwrap_or(false),
                col_bool(r, 2).unwrap_or(false),
                col_text(r, 3).map(str::to_string),
            ),
        );
    }
    for spec in specs {
        let name = if use_rollback_prefix {
            &spec.staged_legacy_name
        } else {
            &spec.staged_hot_name
        };
        if let Some((valid, ready, tag)) = existing.get(name) {
            if *valid && *ready && tag.as_deref() == Some(spec.tag.as_str()) {
                reused += 1;
                continue;
            }
            conn.batch_execute(&format!(
                "DROP INDEX CONCURRENTLY IF EXISTS {s}.{}",
                quoted(name)
            ))
            .map_err(pg_err)?;
        }
        let sql = format!(
            "CREATE INDEX CONCURRENTLY {} ON {s}.{} (({})) WHERE NOT retracted",
            quoted(name),
            quoted(&spec.leaf_part),
            spec.expr
        );
        conn.batch_execute(&sql).map_err(pg_err)?;
        debug_assert!(spec.tag.starts_with(tag_prefix));
        conn.batch_execute(&format!(
            "COMMENT ON INDEX {s}.{} IS '{}'",
            quoted(name),
            escape_lit(&spec.tag)
        ))
        .map_err(pg_err)?;
        created += 1;
    }
    Ok((created, reused))
}

fn apply_r14_acls_sql(
    pg_schema: &str,
    reader_role: Option<&str>,
    views: &[String],
    include_packer_revoke: bool,
    partitions: &[String],
) -> Vec<String> {
    let s = quoted(pg_schema);
    let mut out = Vec::new();
    let bases: Vec<String> = BASE_TABLES.iter().map(|t| format!("{s}.{t}")).collect();
    let base_fns = format!("{s}.ont_day(bigint), {s}.ont_minutes(bigint, bigint)");
    let from = match reader_role {
        Some(r) => format!("PUBLIC, {}", quoted(r)),
        None => "PUBLIC".to_string(),
    };
    out.push(format!(
        "REVOKE ALL ON ALL TABLES IN SCHEMA {s} FROM PUBLIC"
    ));
    out.push(format!(
        "REVOKE ALL ON TABLE {} FROM {from}",
        bases.join(", ")
    ));
    out.push(format!(
        "REVOKE ALL ON ALL SEQUENCES IN SCHEMA {s} FROM {from}"
    ));
    out.push(format!("REVOKE CREATE ON SCHEMA {s} FROM {from}"));
    out.push(format!("REVOKE ALL ON FUNCTION {base_fns} FROM PUBLIC"));
    if include_packer_revoke && let Ok(rev) = revoke_packer_sql(pg_schema, reader_role) {
        out.extend(rev);
    }
    if let Some(reader) = reader_role {
        let rq = quoted(reader);
        for p in partitions {
            out.push(format!("REVOKE ALL ON TABLE {s}.{} FROM {rq}", quoted(p)));
        }
        out.push(format!("GRANT USAGE ON SCHEMA {s} TO {rq}"));
        out.push(format!("GRANT EXECUTE ON FUNCTION {base_fns} TO {rq}"));
        if !views.is_empty() {
            let vlist: Vec<String> = views.iter().map(|v| format!("{s}.{}", quoted(v))).collect();
            out.push(format!("GRANT SELECT ON {} TO {rq}", vlist.join(", ")));
        }
    }
    out
}

/// Phased, resumable, fail-closed `hot_fields` DDL activation (`W10-G1..G4`).
pub fn refresh_ddl(
    target: &DdlTarget,
    opts: &RefreshOptions,
    backup: Option<&VerifiedBackup>,
) -> Result<Value, DdlError> {
    let t0 = Instant::now();
    if opts.batch_size == 0 || opts.batch_size > 5_000 {
        return Err(DdlError::new(
            "invalid_argument",
            "batch-size must be in 1..=5000",
        ));
    }
    if opts.batch_sleep_ms > 5_000 {
        return Err(DdlError::new(
            "invalid_argument",
            "batch-sleep-ms must be in 0..=5000",
        ));
    }
    if opts.mode != "phased" {
        return Err(DdlError::new(
            "invalid_argument",
            "mode must be phased (atomic mode is not supported on live partitioned schemas)",
        ));
    }
    // Fail closed if --allow-unverified-restore is used on ANY non-scratch DB (N4-5).
    if opts.allow_unverified_restore && !is_scratch_db_name(&target.config.database) {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!(
                "--allow-unverified-restore refused on non-scratch database {}",
                target.config.database
            ),
        ));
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
    conn.assert_schema_allowed(&target.pg_schema)
        .map_err(pg_err)?;
    check_ownership(&mut conn, &target.pg_schema)?;
    if !try_advisory_session_lock(&mut conn, &target.pg_schema).map_err(pg_err)? {
        return Err(DdlError::new(
            "pg_ddl_locked",
            format!("DDL lock held for schema {}", target.pg_schema),
        ));
    }
    let res = refresh_ddl_locked(&mut conn, target, opts, backup, t0);
    unlock_advisory_session(&mut conn, &target.pg_schema);
    res
}

fn refresh_ddl_locked(
    conn: &mut PgConn,
    target: &DdlTarget,
    opts: &RefreshOptions,
    backup: Option<&VerifiedBackup>,
    t0: Instant,
) -> Result<Value, DdlError> {
    conn.assert_schema_allowed(&target.pg_schema)
        .map_err(pg_err)?;
    // Re-read live schema pin AFTER acquiring advisory lock (closing TOCTOU, MF3-4).
    let pin = read_latest_schema(conn, &target.pg_schema)?;
    let schema = parse_schema(&pin.bytes)?;
    check_pg_connection_policy(
        conn.database(),
        &target.domain,
        &target.pg_schema,
        Some(&schema),
    )
    .map_err(pg_err)?;
    let partitions = list_leaf_partitions(conn, &target.pg_schema)?;
    let expected_digest = ddl_digest(
        &schema,
        &pin.sha256,
        &target.pg_schema,
        target.reader_role.as_deref(),
        HOT_PACK_VERSION,
    )
    .map_err(ref_err)?;
    let current = read_ddl_state(conn, &target.pg_schema).map_err(pg_err)?;
    let cur_phase = current
        .as_ref()
        .map(|s| s.phase.as_str())
        .unwrap_or("legacy_v0");
    if cur_phase == "rolling_back" {
        return Err(DdlError::new(
            "pg_rollback_in_progress",
            "finish rollback-ddl before refresh-ddl",
        ));
    }
    let cur_pack = current.as_ref().map(|s| s.hot_pack_version).unwrap_or(0);
    let cur_target = current.as_ref().and_then(|s| s.target_pack_version);
    if cur_pack > HOT_PACK_VERSION || cur_target.is_some_and(|v| v > HOT_PACK_VERSION) {
        return Err(DdlError::new(
            "pg_pack_version_downgrade",
            format!(
                "database pack version ({cur_pack}, target={cur_target:?}) exceeds binary HOT_PACK_VERSION={HOT_PACK_VERSION}"
            ),
        ));
    }
    // W10C-F6: enforce pack version match across ALL forward intermediate phases as well as active.
    if current
        .as_ref()
        .is_some_and(|s| s.is_forward_intermediate())
        && cur_pack != HOT_PACK_VERSION
    {
        return Err(DdlError::new(
            "pg_pack_upgrade_requires_legacy",
            format!(
                "intermediate phase={cur_phase} hot_pack_version={cur_pack} != {HOT_PACK_VERSION}; rollback to legacy first"
            ),
        ));
    }
    if cur_phase == "active" {
        if cur_pack != HOT_PACK_VERSION {
            return Err(DdlError::new(
                "pg_pack_upgrade_requires_legacy",
                format!(
                    "active hot_pack_version={cur_pack} != {HOT_PACK_VERSION}; rollback to legacy first"
                ),
            ));
        }
        let cur_digest = current.as_ref().and_then(|s| s.ddl_digest.as_deref());
        if cur_digest == Some(expected_digest.as_str()) {
            let chk = check_ddl(
                target,
                &CheckOptions {
                    expect_legacy: false,
                },
            )?;
            if chk.get("ok").and_then(Value::as_bool) == Some(true) {
                return Ok(json!({
                    "status": "ok",
                    "changed": false,
                    "domain": target.domain,
                    "pg_schema": target.pg_schema,
                    "phase": "active",
                    "ddl_digest": expected_digest,
                    "elapsed_ms": t0.elapsed().as_millis() as u64,
                }));
            }
        }
    }
    if cur_phase == "rolled_back"
        && current.as_ref().is_some_and(|s| s.hold_auto_reactivate)
        && !opts.clear_rollback_hold
    {
        return Err(DdlError::new(
            "pg_rollback_hold_active",
            "hold_auto_reactivate is true; pass --clear-rollback-hold to re-activate",
        ));
    }
    if opts.dry_run {
        return Ok(json!({
            "status": "ok",
            "dry_run": true,
            "changed": true,
            "domain": target.domain,
            "pg_schema": target.pg_schema,
            "from_phase": cur_phase,
            "to_phase": "active",
            "expected_ddl_digest": expected_digest,
        }));
    }
    let Some(backup_ref) = backup else {
        return Err(DdlError::new(
            "pg_backup_invalid",
            "--verified-backup <manifest> is required for DDL mutations",
        ));
    };
    verify_backup_manifest(
        target,
        backup_ref,
        &pin,
        &partitions,
        opts.allow_unverified_restore,
        opts.now_epoch_secs,
    )?;

    let s = quoted(&target.pg_schema);
    let mut state = current.clone().unwrap_or(DdlState {
        format: DDL_STATE_FORMAT.to_string(),
        ddl_digest: None,
        hot_pack_version: HOT_PACK_VERSION,
        schema_version: pin.version,
        schema_sha256: pin.sha256.clone(),
        reader_role: target.reader_role.clone(),
        phase: "backfilling".to_string(),
        backfill_mode: Some("null_only".to_string()),
        backfill_cursor: None,
        needs_full_recompute: false,
        hold_auto_reactivate: false,
        rollback_reason: None,
        target_pack_version: None,
        updated_at: now_secs(opts.now_epoch_secs),
    });

    // Phase 1: Metadata TX (column, STORAGE PLAIN, packer, trigger, immediate REVOKE).
    let p1_start = Instant::now();
    let need_phase1 = matches!(cur_phase, "legacy_v0" | "rolled_back" | "active");
    if need_phase1 {
        let force_full = cur_phase == "rolled_back"
            || cur_phase == "active"
            || state.needs_full_recompute
            || state.hot_pack_version != HOT_PACK_VERSION;
        let backfill_mode = if force_full { "full" } else { "null_only" };
        let run = (|| -> Result<(), DdlError> {
            conn.batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")
                .map_err(pg_err)?;
            conn.batch_execute(&format!(
                "SET LOCAL lock_timeout = {}",
                opts.lock_timeout_ms
            ))
            .map_err(pg_err)?;
            conn.batch_execute(&format!("LOCK TABLE {s}.schema_installs IN EXCLUSIVE MODE"))
                .map_err(pg_err)?;
            let live_pin = read_latest_schema(conn, &target.pg_schema)?;
            verify_backup_manifest(
                target,
                backup_ref,
                &live_pin,
                &partitions,
                opts.allow_unverified_restore,
                opts.now_epoch_secs,
            )?;
            conn.batch_execute(&format!(
                "ALTER TABLE {s}.heads ADD COLUMN IF NOT EXISTS hot_fields jsonb"
            ))
            .map_err(pg_err)?;
            conn.batch_execute(
                &plain_hot_fields_stmt(&target.pg_schema, "heads").map_err(ref_err)?,
            )
            .map_err(pg_err)?;
            for p in &partitions {
                conn.batch_execute(&plain_hot_fields_stmt(&target.pg_schema, p).map_err(ref_err)?)
                    .map_err(pg_err)?;
            }
            for stmt in pack_function_sql(&target.pg_schema).map_err(ref_err)? {
                conn.batch_execute(&stmt).map_err(pg_err)?;
            }
            conn.batch_execute(&trigger_function_sql(&target.pg_schema).map_err(ref_err)?)
                .map_err(pg_err)?;
            // MF3-5: Immediate same-TX REVOKE before commit!
            for stmt in revoke_packer_sql(&target.pg_schema, target.reader_role.as_deref())
                .map_err(ref_err)?
            {
                conn.batch_execute(&stmt).map_err(pg_err)?;
            }
            // In-TX ownership & non-owner EXECUTE check BEFORE Phase 1 commits (W10C-F11, N4-1).
            let fn_issues =
                audit_packer_functions(conn, &target.pg_schema, target.reader_role.as_deref())?;
            if !fn_issues.is_empty() {
                return Err(DdlError::new("pg_acl_audit_failed", fn_issues.join("; ")));
            }
            for stmt in create_trigger_sql(&target.pg_schema).map_err(ref_err)? {
                conn.batch_execute(&stmt).map_err(pg_err)?;
            }
            state = DdlState {
                format: DDL_STATE_FORMAT.to_string(),
                ddl_digest: None,
                hot_pack_version: HOT_PACK_VERSION,
                schema_version: live_pin.version,
                schema_sha256: live_pin.sha256,
                reader_role: target.reader_role.clone(),
                phase: "backfilling".to_string(),
                backfill_mode: Some(backfill_mode.to_string()),
                backfill_cursor: None,
                needs_full_recompute: force_full,
                hold_auto_reactivate: false,
                rollback_reason: None,
                target_pack_version: None,
                updated_at: now_secs(opts.now_epoch_secs),
            };
            conn.batch_execute(&state.to_comment_sql(&target.pg_schema).map_err(ref_err)?)
                .map_err(pg_err)?;
            Ok(())
        })();
        match run {
            Ok(()) => conn.commit().map_err(pg_err)?,
            Err(e) => {
                let _ = conn.rollback();
                return Err(e);
            }
        }
    }
    let phase1_ms = p1_start.elapsed().as_millis() as u64;

    // Phase 2: Batched trigger-maintained backfill (resumable).
    let p2_start = Instant::now();
    let mut updated_rows = 0usize;
    let is_full = state.backfill_mode.as_deref() == Some("full") || state.needs_full_recompute;
    if state.phase == "backfilling" {
        if is_full {
            let mut cursor = state.backfill_cursor.clone();
            let mut since_ckpt = 0usize;
            loop {
                conn.batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")
                    .map_err(pg_err)?;
                conn.batch_execute(&format!(
                    "SET LOCAL lock_timeout = {}",
                    opts.lock_timeout_ms
                ))
                .map_err(pg_err)?;
                let upd_rows = match &cursor {
                    None => conn
                        .query(
                            &format!(
                                "WITH picked AS (\
                                   SELECT type, key FROM {s}.heads ORDER BY type, key LIMIT $1 FOR UPDATE\
                                 ) UPDATE {s}.heads h SET hot_fields = hot_fields \
                                 FROM picked p WHERE h.type = p.type AND h.key = p.key \
                                 RETURNING h.type, h.key"
                            ),
                            &[PgParam::int8(opts.batch_size as i64)],
                        )
                        .map_err(pg_err)?,
                    Some((ct, ck)) => conn
                        .query(
                            &format!(
                                "WITH picked AS (\
                                   SELECT type, key FROM {s}.heads \
                                   WHERE (type, key) > ($1, $2) ORDER BY type, key LIMIT $3 FOR UPDATE\
                                 ) UPDATE {s}.heads h SET hot_fields = hot_fields \
                                 FROM picked p WHERE h.type = p.type AND h.key = p.key \
                                 RETURNING h.type, h.key"
                            ),
                            &[
                                PgParam::text(ct.clone()),
                                PgParam::text(ck.clone()),
                                PgParam::int8(opts.batch_size as i64),
                            ],
                        )
                        .map_err(pg_err)?,
                };
                if upd_rows.rows.is_empty() {
                    conn.commit().map_err(pg_err)?;
                    break;
                }
                let next_cursor = upd_rows
                    .rows
                    .iter()
                    .filter_map(|r| {
                        Some((col_text(r, 0)?.to_string(), col_text(r, 1)?.to_string()))
                    })
                    .max()
                    .ok_or_else(|| DdlError::new("store_failure", "empty cursor from RETURNING"))?;
                let n_batch = upd_rows.rows.len();
                updated_rows += n_batch;
                since_ckpt += n_batch;
                cursor = Some(next_cursor.clone());
                if since_ckpt >= CURSOR_CHECKPOINT_ROWS {
                    state.backfill_cursor = Some(next_cursor);
                    state.updated_at = now_secs(opts.now_epoch_secs);
                    conn.batch_execute(&state.to_comment_sql(&target.pg_schema).map_err(ref_err)?)
                        .map_err(pg_err)?;
                    since_ckpt = 0;
                }
                conn.commit().map_err(pg_err)?;
                if opts.batch_sleep_ms > 0 {
                    thread::sleep(Duration::from_millis(opts.batch_sleep_ms));
                }
            }
            // Catch any rows inserted concurrently below cursor with hot_fields IS NULL.
            loop {
                conn.batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")
                    .map_err(pg_err)?;
                conn.batch_execute(&format!(
                    "SET LOCAL lock_timeout = {}",
                    opts.lock_timeout_ms
                ))
                .map_err(pg_err)?;
                let r = conn
                    .query(
                        &format!(
                            "WITH picked AS (\
                               SELECT type, key FROM {s}.heads WHERE hot_fields IS NULL \
                               ORDER BY type, key LIMIT $1 FOR UPDATE\
                             ) UPDATE {s}.heads h SET hot_fields = hot_fields \
                             FROM picked p WHERE h.type = p.type AND h.key = p.key \
                             RETURNING 1"
                        ),
                        &[PgParam::int8(opts.batch_size as i64)],
                    )
                    .map_err(pg_err)?;
                conn.commit().map_err(pg_err)?;
                if r.rows.is_empty() {
                    break;
                }
                updated_rows += r.rows.len();
                if opts.batch_sleep_ms > 0 {
                    thread::sleep(Duration::from_millis(opts.batch_sleep_ms));
                }
            }
        } else {
            loop {
                conn.batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")
                    .map_err(pg_err)?;
                conn.batch_execute(&format!(
                    "SET LOCAL lock_timeout = {}",
                    opts.lock_timeout_ms
                ))
                .map_err(pg_err)?;
                let r = conn
                    .query(
                        &format!(
                            "WITH picked AS (\
                               SELECT type, key FROM {s}.heads WHERE hot_fields IS NULL \
                               ORDER BY type, key LIMIT $1 FOR UPDATE\
                             ) UPDATE {s}.heads h SET hot_fields = hot_fields \
                             FROM picked p WHERE h.type = p.type AND h.key = p.key \
                             RETURNING 1"
                        ),
                        &[PgParam::int8(opts.batch_size as i64)],
                    )
                    .map_err(pg_err)?;
                conn.commit().map_err(pg_err)?;
                if r.rows.is_empty() {
                    break;
                }
                updated_rows += r.rows.len();
                if opts.batch_sleep_ms > 0 {
                    thread::sleep(Duration::from_millis(opts.batch_sleep_ms));
                }
            }
        }
        state.phase = "validating_not_null".to_string();
        state.backfill_cursor = None;
        state.updated_at = now_secs(opts.now_epoch_secs);
        conn.batch_execute(&state.to_comment_sql(&target.pg_schema).map_err(ref_err)?)
            .map_err(pg_err)?;
    }
    let phase2_ms = p2_start.elapsed().as_millis() as u64;

    // Phase 3a: Online CHECK NOT VALID + VALIDATE CONSTRAINT + concurrent leaf indexes.
    let p3a_start = Instant::now();
    let idx_specs = leaf_index_specs(&schema, &target.pg_schema, true).map_err(ref_err)?;
    let (mut idx_created, mut idx_reused) = (0usize, 0usize);
    if matches!(state.phase.as_str(), "validating_not_null" | "swapping") {
        let chk = has_check_constraint(conn, &target.pg_schema)?;
        if chk.is_none() {
            // Check if hot_fields is already NOT NULL (e.g. re-activation on active schema).
            let nn_r = conn
                .query(
                    "SELECT a.attnotnull FROM pg_catalog.pg_attribute a \
                     JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
                     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = $1 AND c.relname = 'heads' AND a.attname = 'hot_fields'",
                    &[PgParam::text(target.pg_schema.clone())],
                )
                .map_err(pg_err)?;
            let already_nn = nn_r
                .rows
                .first()
                .and_then(|r| col_bool(r, 0))
                .unwrap_or(false);
            if !already_nn {
                conn.batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")
                    .map_err(pg_err)?;
                conn.batch_execute(&format!(
                    "SET LOCAL lock_timeout = {}",
                    opts.lock_timeout_ms
                ))
                .map_err(pg_err)?;
                conn.batch_execute(&format!(
                    "ALTER TABLE {s}.heads ADD CONSTRAINT {NOT_NULL_CHECK_NAME} CHECK (hot_fields IS NOT NULL) NOT VALID"
                ))
                .map_err(pg_err)?;
                conn.commit().map_err(pg_err)?;
                conn.batch_execute(&format!(
                    "ALTER TABLE {s}.heads VALIDATE CONSTRAINT {NOT_NULL_CHECK_NAME}"
                ))
                .map_err(pg_err)?;
            }
        } else if chk == Some(false) {
            conn.batch_execute(&format!(
                "ALTER TABLE {s}.heads VALIDATE CONSTRAINT {NOT_NULL_CHECK_NAME}"
            ))
            .map_err(pg_err)?;
        }
        state.phase = "swapping".to_string();
        state.updated_at = now_secs(opts.now_epoch_secs);
        conn.batch_execute(&state.to_comment_sql(&target.pg_schema).map_err(ref_err)?)
            .map_err(pg_err)?;
        let (c, u) = ensure_staged_indexes(conn, &target.pg_schema, &idx_specs, false)?;
        idx_created = c;
        idx_reused = u;
    }
    let phase3a_ms = p3a_start.elapsed().as_millis() as u64;

    // Phase 3b: Short atomic cutover TX.
    let p3b_start = Instant::now();
    let st_specs = stat_specs(&schema, true).map_err(ref_err)?;
    let (view_stmts, views) = view_sqls(&schema, &target.pg_schema, true).map_err(ref_err)?;
    let cutover = (|| -> Result<(), DdlError> {
        conn.batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")
            .map_err(pg_err)?;
        conn.batch_execute(&format!(
            "SET LOCAL lock_timeout = {}",
            opts.lock_timeout_ms
        ))
        .map_err(pg_err)?;
        conn.batch_execute(&format!("LOCK TABLE {s}.schema_installs IN EXCLUSIVE MODE"))
            .map_err(pg_err)?;
        let live_pin = read_latest_schema(conn, &target.pg_schema)?;
        if live_pin.version != state.schema_version || live_pin.sha256 != state.schema_sha256 {
            return Err(DdlError::new(
                "schema_pin_mismatch",
                format!(
                    "pin drifted from ({}, {}) to ({}, {})",
                    state.schema_version, state.schema_sha256, live_pin.version, live_pin.sha256
                ),
            ));
        }
        let preserved =
            snapshot_preserved_grants(conn, &target.pg_schema, target.reader_role.as_deref())
                .map_err(pg_err)?;
        // Zero-scan SET NOT NULL proof from validated CHECK in PG17.
        conn.batch_execute(&format!(
            "ALTER TABLE {s}.heads ALTER COLUMN hot_fields SET NOT NULL"
        ))
        .map_err(pg_err)?;
        conn.batch_execute(&format!(
            "ALTER TABLE {s}.heads DROP CONSTRAINT IF EXISTS {NOT_NULL_CHECK_NAME}"
        ))
        .map_err(pg_err)?;
        // Drop existing object_*/link_* views.
        let pg_s = escape_lit(&target.pg_schema);
        conn.batch_execute(&format!(
            "DO $ont$ DECLARE r record; BEGIN \
             FOR r IN SELECT c.relname FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{pg_s}' AND c.relkind = 'v' \
             AND (c.relname LIKE 'object\\_%' OR c.relname LIKE 'link\\_%') LOOP \
             EXECUTE format('DROP VIEW %I.%I', '{pg_s}', r.relname); END LOOP; END $ont$"
        ))
        .map_err(pg_err)?;
        for stmt in &view_stmts {
            conn.batch_execute(stmt).map_err(pg_err)?;
        }
        // Drop old canonical/parent/r0 idx_ont_* (keeping staged idx_ont_s1_*).
        conn.batch_execute(&format!(
            "DO $ont$ DECLARE r record; BEGIN \
             FOR r IN SELECT c.relname FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{pg_s}' AND c.relkind IN ('i', 'I') \
             AND c.relname LIKE 'idx\\_ont\\_%' \
             AND c.relname NOT LIKE 'idx\\_ont\\_s1\\_%' LOOP \
             EXECUTE format('DROP INDEX %I.%I', '{pg_s}', r.relname); END LOOP; END $ont$"
        ))
        .map_err(pg_err)?;
        // Rename staged idx_ont_s1_* -> canonical idx_ont_*.
        for spec in &idx_specs {
            conn.batch_execute(&format!(
                "ALTER INDEX {s}.{} RENAME TO {}",
                quoted(&spec.staged_hot_name),
                quoted(&spec.canonical_name)
            ))
            .map_err(pg_err)?;
        }
        // Drop & recreate per-leaf extended statistics.
        conn.batch_execute(&format!(
            "DO $ont$ DECLARE r record; BEGIN \
             FOR r IN SELECT x.stxname FROM pg_catalog.pg_statistic_ext x \
             JOIN pg_catalog.pg_namespace n ON n.oid = x.stxnamespace \
             WHERE n.nspname = '{pg_s}' AND x.stxname LIKE 'stat\\_ont\\_%' LOOP \
             EXECUTE format('DROP STATISTICS %I.%I', '{pg_s}', r.stxname); END LOOP; END $ont$"
        ))
        .map_err(pg_err)?;
        for spec in &st_specs {
            conn.batch_execute(&format!(
                "CREATE STATISTICS {s}.{} (mcv) ON {} FROM {s}.{}",
                quoted(&spec.name),
                spec.exprs.join(", "),
                quoted(&spec.leaf_part)
            ))
            .map_err(pg_err)?;
            conn.batch_execute(&format!(
                "COMMENT ON STATISTICS {s}.{} IS '{}'",
                quoted(&spec.name),
                escape_lit(&spec.tag)
            ))
            .map_err(pg_err)?;
        }
        // Apply R14 ACLs + restore preserved non-owner grants (e.g. ont_engine on corpus).
        for stmt in apply_r14_acls_sql(
            &target.pg_schema,
            target.reader_role.as_deref(),
            &views,
            true,
            &partitions,
        ) {
            conn.batch_execute(&stmt).map_err(pg_err)?;
        }
        let existing_rels = list_existing_relations(conn, &target.pg_schema)?;
        for stmt in restore_preserved_grants_sql(&target.pg_schema, &preserved, &existing_rels) {
            conn.batch_execute(&stmt).map_err(pg_err)?;
        }
        let acl_issues = audit_acls(
            conn,
            &target.pg_schema,
            target.reader_role.as_deref(),
            &views,
        )?;
        if !acl_issues.is_empty() {
            return Err(DdlError::new("pg_acl_audit_failed", acl_issues.join("; ")));
        }
        state = DdlState {
            format: DDL_STATE_FORMAT.to_string(),
            ddl_digest: Some(expected_digest.clone()),
            hot_pack_version: HOT_PACK_VERSION,
            schema_version: live_pin.version,
            schema_sha256: live_pin.sha256,
            reader_role: target.reader_role.clone(),
            phase: "active".to_string(),
            backfill_mode: None,
            backfill_cursor: None,
            needs_full_recompute: false,
            hold_auto_reactivate: false,
            rollback_reason: None,
            target_pack_version: None,
            updated_at: now_secs(opts.now_epoch_secs),
        };
        conn.batch_execute(&state.to_comment_sql(&target.pg_schema).map_err(ref_err)?)
            .map_err(pg_err)?;
        Ok(())
    })();
    match cutover {
        Ok(()) => conn.commit().map_err(pg_err)?,
        Err(e) => {
            let _ = conn.rollback();
            return Err(e);
        }
    }
    let phase3b_ms = p3b_start.elapsed().as_millis() as u64;

    // Phase 3c: Per-leaf ANALYZE + independent readback check.
    let p3c_start = Instant::now();
    for p in &partitions {
        conn.batch_execute(&format!("ANALYZE {s}.{}", quoted(p)))
            .map_err(pg_err)?;
    }
    let readback = check_ddl(
        target,
        &CheckOptions {
            expect_legacy: false,
        },
    )?;
    let phase3c_ms = p3c_start.elapsed().as_millis() as u64;
    if readback.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(DdlError::new(
            "store_failure",
            format!("post-activation check-ddl failed: {readback}"),
        ));
    }
    Ok(json!({
        "status": "ok",
        "changed": true,
        "domain": target.domain,
        "database": target.config.database,
        "pg_schema": target.pg_schema,
        "phase": "active",
        "hot_pack_version": HOT_PACK_VERSION,
        "ddl_digest": expected_digest,
        "updated_rows": updated_rows,
        "backfill_mode": if is_full { "full" } else { "null_only" },
        "indexes_created": idx_created,
        "indexes_reused": idx_reused,
        "phase1_ms": phase1_ms,
        "phase2_ms": phase2_ms,
        "phase3a_ms": phase3a_ms,
        "phase3b_ms": phase3b_ms,
        "phase3c_ms": phase3c_ms,
        "elapsed_ms": t0.elapsed().as_millis() as u64,
        "backup_sha256": backup_ref.dump_sha256,
    }))
}

/// Same-version rollback to canonical `fields` views/indexes/statistics.
/// - `RollbackReason::Operator` (default): sets `hold_auto_reactivate = true`,
///   `rollback_reason = "operator"`, `target_pack_version = None`, `needs_full_recompute = true` (`MF3-6`, `W10C-F5`).
/// - `RollbackReason::PackUpgrade`: refuses when `hold_auto_reactivate == true`
///   (`pg_rollback_held`), requires a verified backup manifest validated under
///   the advisory session lock (`W10C-F9`), persists `rollback_reason = "pack_upgrade"`,
///   `hold_auto_reactivate = false`, `target_pack_version = Some(HOT_PACK_VERSION)`,
///   and `needs_full_recompute = true` (`W10C-F5`, `W10C-F6`).
pub fn rollback_ddl(
    target: &DdlTarget,
    opts: &RollbackOptions,
    backup: Option<&VerifiedBackup>,
) -> Result<Value, DdlError> {
    let t0 = Instant::now();
    if opts.target != "legacy-fields-v0" {
        return Err(DdlError::new(
            "invalid_argument",
            "target must be legacy-fields-v0",
        ));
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
    conn.assert_schema_allowed(&target.pg_schema)
        .map_err(pg_err)?;
    check_ownership(&mut conn, &target.pg_schema)?;
    if !try_advisory_session_lock(&mut conn, &target.pg_schema).map_err(pg_err)? {
        return Err(DdlError::new(
            "pg_ddl_locked",
            format!("DDL lock held for schema {}", target.pg_schema),
        ));
    }
    let res = rollback_ddl_locked(&mut conn, target, opts, backup, t0);
    unlock_advisory_session(&mut conn, &target.pg_schema);
    res
}

fn rollback_ddl_locked(
    conn: &mut PgConn,
    target: &DdlTarget,
    opts: &RollbackOptions,
    backup: Option<&VerifiedBackup>,
    t0: Instant,
) -> Result<Value, DdlError> {
    conn.assert_schema_allowed(&target.pg_schema)
        .map_err(pg_err)?;
    // W10C-F5 / W10C-F9: re-read pin, partitions, and DDL state AFTER acquiring advisory lock.
    let pin = read_latest_schema(conn, &target.pg_schema)?;
    let schema = parse_schema(&pin.bytes)?;
    check_pg_connection_policy(
        conn.database(),
        &target.domain,
        &target.pg_schema,
        Some(&schema),
    )
    .map_err(pg_err)?;
    let partitions = list_leaf_partitions(conn, &target.pg_schema)?;
    let current = read_ddl_state(conn, &target.pg_schema).map_err(pg_err)?;
    let cur_phase = current
        .as_ref()
        .map(|s| s.phase.as_str())
        .unwrap_or("legacy_v0");
    let cur_pack = current.as_ref().map(|s| s.hot_pack_version).unwrap_or(0);
    let cur_hold = current.as_ref().is_some_and(|s| s.hold_auto_reactivate);
    let cur_reason = current.as_ref().and_then(|s| s.rollback_reason.as_deref());
    let cur_target = current.as_ref().and_then(|s| s.target_pack_version);
    let has_col = has_hot_fields_column(conn, &target.pg_schema)?;
    let is_pack_upgrade = opts.reason == RollbackReason::PackUpgrade;

    // W10C-F5 + W10C-F6 + W10C-F9: strict guards for --reason pack-upgrade.
    if is_pack_upgrade {
        if cur_hold {
            return Err(DdlError::new(
                "pg_rollback_held",
                "hold_auto_reactivate is true; pack-upgrade rollback refused",
            ));
        }
        if cur_pack > HOT_PACK_VERSION || cur_target.is_some_and(|v| v > HOT_PACK_VERSION) {
            return Err(DdlError::new(
                "pg_pack_version_downgrade",
                format!(
                    "database pack version ({cur_pack}, target={cur_target:?}) exceeds binary HOT_PACK_VERSION={HOT_PACK_VERSION}"
                ),
            ));
        }
        let valid_source = match cur_phase {
            "active" | "backfilling" | "validating_not_null" | "swapping" => {
                cur_pack > 0 && cur_pack < HOT_PACK_VERSION
            }
            "rolling_back" => {
                cur_reason == Some("pack_upgrade")
                    && matches!(cur_target, None | Some(HOT_PACK_VERSION))
            }
            _ => false,
        };
        if !valid_source {
            return Err(DdlError::new(
                "pg_invalid_phase",
                format!(
                    "pack-upgrade rollback refused from phase={cur_phase}, hot_pack_version={cur_pack}, rollback_reason={cur_reason:?}, target_pack_version={cur_target:?}"
                ),
            ));
        }
        if !opts.dry_run {
            let Some(backup_ref) = backup else {
                return Err(DdlError::new(
                    "pg_backup_invalid",
                    "--verified-backup <manifest> is required for --reason pack-upgrade",
                ));
            };
            verify_backup_manifest(
                target,
                backup_ref,
                &pin,
                &partitions,
                false,
                opts.now_epoch_secs,
            )?;
        }
    } else {
        // Operator rollback (default).
        if cur_phase == "legacy_v0" && !has_col {
            let rb = check_ddl(
                target,
                &CheckOptions {
                    expect_legacy: true,
                },
            )?;
            if rb.get("ok").and_then(Value::as_bool) != Some(true) {
                return Err(DdlError::new(
                    "store_failure",
                    format!("legacy_v0 readback failed: {rb}"),
                ));
            }
            return Ok(json!({
                "status": "ok",
                "changed": false,
                "domain": target.domain,
                "pg_schema": target.pg_schema,
                "phase": "legacy_v0",
                "hold_auto_reactivate": false,
                "rollback_reason": Value::Null,
                "target_pack_version": Value::Null,
                "elapsed_ms": t0.elapsed().as_millis() as u64,
            }));
        }
        if cur_phase == "rolled_back" && !(opts.drop_column && has_col) {
            // W10C-F5: if rolled_back was written by pack_upgrade (hold=false),
            // an operator rollback MUST persist rollback_reason="operator" and
            // hold_auto_reactivate=true under lock instead of early-returning!
            if cur_reason != Some("operator") || !cur_hold {
                let mut st = current.clone().unwrap_or(DdlState {
                    format: DDL_STATE_FORMAT.to_string(),
                    ddl_digest: None,
                    hot_pack_version: 0,
                    schema_version: pin.version,
                    schema_sha256: pin.sha256.clone(),
                    reader_role: target.reader_role.clone(),
                    phase: "rolled_back".to_string(),
                    backfill_mode: None,
                    backfill_cursor: None,
                    needs_full_recompute: true,
                    hold_auto_reactivate: true,
                    rollback_reason: Some("operator".to_string()),
                    target_pack_version: None,
                    updated_at: now_secs(opts.now_epoch_secs),
                });
                st.phase = "rolled_back".to_string();
                st.hot_pack_version = 0;
                st.hold_auto_reactivate = true;
                st.rollback_reason = Some("operator".to_string());
                st.target_pack_version = None;
                st.needs_full_recompute = true;
                st.updated_at = now_secs(opts.now_epoch_secs);
                if opts.dry_run {
                    return Ok(json!({
                        "status": "ok",
                        "dry_run": true,
                        "changed": true,
                        "domain": target.domain,
                        "pg_schema": target.pg_schema,
                        "from_phase": cur_phase,
                        "to_phase": "rolled_back",
                        "hold_auto_reactivate": true,
                        "rollback_reason": "operator",
                        "target_pack_version": Value::Null,
                        "needs_full_recompute": true,
                    }));
                }
                conn.batch_execute(&st.to_comment_sql(&target.pg_schema).map_err(ref_err)?)
                    .map_err(pg_err)?;
                let rb = check_ddl(
                    target,
                    &CheckOptions {
                        expect_legacy: true,
                    },
                )?;
                if rb.get("ok").and_then(Value::as_bool) != Some(true) {
                    return Err(DdlError::new(
                        "store_failure",
                        format!("rolled_back readback failed: {rb}"),
                    ));
                }
                return Ok(json!({
                    "status": "ok",
                    "changed": true,
                    "domain": target.domain,
                    "pg_schema": target.pg_schema,
                    "phase": "rolled_back",
                    "hot_pack_version": 0,
                    "hold_auto_reactivate": true,
                    "rollback_reason": "operator",
                    "target_pack_version": Value::Null,
                    "needs_full_recompute": true,
                    "elapsed_ms": t0.elapsed().as_millis() as u64,
                }));
            }
            let rb = check_ddl(
                target,
                &CheckOptions {
                    expect_legacy: true,
                },
            )?;
            if rb.get("ok").and_then(Value::as_bool) != Some(true) {
                return Err(DdlError::new(
                    "store_failure",
                    format!("rolled_back readback failed: {rb}"),
                ));
            }
            return Ok(json!({
                "status": "ok",
                "changed": false,
                "domain": target.domain,
                "pg_schema": target.pg_schema,
                "phase": "rolled_back",
                "hot_pack_version": 0,
                "hold_auto_reactivate": true,
                "rollback_reason": "operator",
                "target_pack_version": Value::Null,
                "needs_full_recompute": true,
                "elapsed_ms": t0.elapsed().as_millis() as u64,
            }));
        }
    }

    let next_hold = !is_pack_upgrade;
    let next_reason = opts.reason.as_str().to_string();
    let next_target = if is_pack_upgrade {
        Some(HOT_PACK_VERSION)
    } else {
        None
    };

    if opts.dry_run {
        return Ok(json!({
            "status": "ok",
            "dry_run": true,
            "changed": true,
            "domain": target.domain,
            "pg_schema": target.pg_schema,
            "from_phase": cur_phase,
            "to_phase": "rolled_back",
            "hold_auto_reactivate": next_hold,
            "rollback_reason": next_reason,
            "target_pack_version": next_target,
        }));
    }

    let s = quoted(&target.pg_schema);
    let pg_s = escape_lit(&target.pg_schema);
    let mut state = current.unwrap_or(DdlState {
        format: DDL_STATE_FORMAT.to_string(),
        ddl_digest: None,
        hot_pack_version: 0,
        schema_version: pin.version,
        schema_sha256: pin.sha256.clone(),
        reader_role: target.reader_role.clone(),
        phase: "rolling_back".to_string(),
        backfill_mode: None,
        backfill_cursor: None,
        needs_full_recompute: true,
        hold_auto_reactivate: next_hold,
        rollback_reason: Some(next_reason.clone()),
        target_pack_version: next_target,
        updated_at: now_secs(opts.now_epoch_secs),
    });
    state.phase = "rolling_back".to_string();
    state.hold_auto_reactivate = next_hold;
    state.rollback_reason = Some(next_reason.clone());
    state.target_pack_version = next_target;
    state.needs_full_recompute = true;
    state.updated_at = now_secs(opts.now_epoch_secs);
    conn.batch_execute(&state.to_comment_sql(&target.pg_schema).map_err(ref_err)?)
        .map_err(pg_err)?;

    // Phase R1: Build legacy leaf idx_ont_r0_* concurrently.
    let legacy_idxs = leaf_index_specs(&schema, &target.pg_schema, false).map_err(ref_err)?;
    let (idx_created, idx_reused) =
        ensure_staged_indexes(conn, &target.pg_schema, &legacy_idxs, true)?;

    // Phase R2: Atomic legacy restore TX.
    let has_packer_fn = has_function(conn, &target.pg_schema, HOT_PACK_FN_NAME)?
        || has_function(conn, &target.pg_schema, HOT_TRIGGER_FN_NAME)?;
    let legacy_stats = stat_specs(&schema, false).map_err(ref_err)?;
    let (legacy_views, view_names) =
        view_sqls(&schema, &target.pg_schema, false).map_err(ref_err)?;
    let r2 = (|| -> Result<(), DdlError> {
        conn.batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")
            .map_err(pg_err)?;
        conn.batch_execute(&format!(
            "SET LOCAL lock_timeout = {}",
            opts.lock_timeout_ms
        ))
        .map_err(pg_err)?;
        conn.batch_execute(&format!("LOCK TABLE {s}.schema_installs IN EXCLUSIVE MODE"))
            .map_err(pg_err)?;
        let live_pin = read_latest_schema(conn, &target.pg_schema)?;
        if is_pack_upgrade && let Some(backup_ref) = backup {
            verify_backup_manifest(
                target,
                backup_ref,
                &live_pin,
                &partitions,
                false,
                opts.now_epoch_secs,
            )?;
        }
        let preserved =
            snapshot_preserved_grants(conn, &target.pg_schema, target.reader_role.as_deref())
                .map_err(pg_err)?;
        conn.batch_execute(&format!(
            "DROP TRIGGER IF EXISTS {HOT_TRIGGER_NAME} ON {s}.heads"
        ))
        .map_err(pg_err)?;
        conn.batch_execute(&format!(
            "ALTER TABLE {s}.heads DROP CONSTRAINT IF EXISTS {NOT_NULL_CHECK_NAME}"
        ))
        .map_err(pg_err)?;
        if has_col {
            if opts.drop_column {
                // Views may reference hot_fields; drop views before dropping column.
                conn.batch_execute(&format!(
                    "DO $ont$ DECLARE r record; BEGIN \
                     FOR r IN SELECT c.relname FROM pg_catalog.pg_class c \
                     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = '{pg_s}' AND c.relkind = 'v' \
                     AND (c.relname LIKE 'object\\_%' OR c.relname LIKE 'link\\_%') LOOP \
                     EXECUTE format('DROP VIEW %I.%I', '{pg_s}', r.relname); END LOOP; END $ont$"
                ))
                .map_err(pg_err)?;
                // Also drop any hot_fields indexes/stats before dropping column.
                conn.batch_execute(&format!(
                    "DO $ont$ DECLARE r record; BEGIN \
                     FOR r IN SELECT c.relname FROM pg_catalog.pg_class c \
                     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = '{pg_s}' AND c.relkind IN ('i', 'I') \
                     AND c.relname LIKE 'idx\\_ont\\_%' \
                     AND c.relname NOT LIKE 'idx\\_ont\\_r0\\_%' LOOP \
                     EXECUTE format('DROP INDEX %I.%I', '{pg_s}', r.relname); END LOOP; END $ont$"
                ))
                .map_err(pg_err)?;
                conn.batch_execute(&format!(
                    "DO $ont$ DECLARE r record; BEGIN \
                     FOR r IN SELECT x.stxname FROM pg_catalog.pg_statistic_ext x \
                     JOIN pg_catalog.pg_namespace n ON n.oid = x.stxnamespace \
                     WHERE n.nspname = '{pg_s}' AND x.stxname LIKE 'stat\\_ont\\_%' LOOP \
                     EXECUTE format('DROP STATISTICS %I.%I', '{pg_s}', r.stxname); END LOOP; END $ont$"
                ))
                .map_err(pg_err)?;
                conn.batch_execute(&format!("ALTER TABLE {s}.heads DROP COLUMN hot_fields"))
                    .map_err(pg_err)?;
            } else {
                conn.batch_execute(&format!(
                    "ALTER TABLE {s}.heads ALTER COLUMN hot_fields DROP NOT NULL"
                ))
                .map_err(pg_err)?;
            }
        }
        // Drop existing object_*/link_* views (no-op if already dropped above).
        conn.batch_execute(&format!(
            "DO $ont$ DECLARE r record; BEGIN \
             FOR r IN SELECT c.relname FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{pg_s}' AND c.relkind = 'v' \
             AND (c.relname LIKE 'object\\_%' OR c.relname LIKE 'link\\_%') LOOP \
             EXECUTE format('DROP VIEW %I.%I', '{pg_s}', r.relname); END LOOP; END $ont$"
        ))
        .map_err(pg_err)?;
        for stmt in &legacy_views {
            conn.batch_execute(stmt).map_err(pg_err)?;
        }
        // Drop non-r0 idx_ont_* (cleans up hot indexes & any staged idx_ont_s1_*).
        conn.batch_execute(&format!(
            "DO $ont$ DECLARE r record; BEGIN \
             FOR r IN SELECT c.relname FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{pg_s}' AND c.relkind IN ('i', 'I') \
             AND c.relname LIKE 'idx\\_ont\\_%' \
             AND c.relname NOT LIKE 'idx\\_ont\\_r0\\_%' LOOP \
             EXECUTE format('DROP INDEX %I.%I', '{pg_s}', r.relname); END LOOP; END $ont$"
        ))
        .map_err(pg_err)?;
        for spec in &legacy_idxs {
            conn.batch_execute(&format!(
                "ALTER INDEX {s}.{} RENAME TO {}",
                quoted(&spec.staged_legacy_name),
                quoted(&spec.canonical_name)
            ))
            .map_err(pg_err)?;
        }
        conn.batch_execute(&format!(
            "DO $ont$ DECLARE r record; BEGIN \
             FOR r IN SELECT x.stxname FROM pg_catalog.pg_statistic_ext x \
             JOIN pg_catalog.pg_namespace n ON n.oid = x.stxnamespace \
             WHERE n.nspname = '{pg_s}' AND x.stxname LIKE 'stat\\_ont\\_%' LOOP \
             EXECUTE format('DROP STATISTICS %I.%I', '{pg_s}', r.stxname); END LOOP; END $ont$"
        ))
        .map_err(pg_err)?;
        for spec in &legacy_stats {
            conn.batch_execute(&format!(
                "CREATE STATISTICS {s}.{} (mcv) ON {} FROM {s}.{}",
                quoted(&spec.name),
                spec.exprs.join(", "),
                quoted(&spec.leaf_part)
            ))
            .map_err(pg_err)?;
            conn.batch_execute(&format!(
                "COMMENT ON STATISTICS {s}.{} IS '{}'",
                quoted(&spec.name),
                escape_lit(&spec.tag)
            ))
            .map_err(pg_err)?;
        }
        for stmt in apply_r14_acls_sql(
            &target.pg_schema,
            target.reader_role.as_deref(),
            &view_names,
            has_packer_fn,
            &partitions,
        ) {
            conn.batch_execute(&stmt).map_err(pg_err)?;
        }
        let existing_rels = list_existing_relations(conn, &target.pg_schema)?;
        for stmt in restore_preserved_grants_sql(&target.pg_schema, &preserved, &existing_rels) {
            conn.batch_execute(&stmt).map_err(pg_err)?;
        }
        let acl_issues = audit_acls(
            conn,
            &target.pg_schema,
            target.reader_role.as_deref(),
            &view_names,
        )?;
        if !acl_issues.is_empty() {
            return Err(DdlError::new("pg_acl_audit_failed", acl_issues.join("; ")));
        }
        let legacy_digest = ddl_digest(
            &schema,
            &live_pin.sha256,
            &target.pg_schema,
            target.reader_role.as_deref(),
            0,
        )
        .map_err(ref_err)?;
        state = DdlState {
            format: DDL_STATE_FORMAT.to_string(),
            ddl_digest: Some(legacy_digest),
            hot_pack_version: 0,
            schema_version: live_pin.version,
            schema_sha256: live_pin.sha256,
            reader_role: target.reader_role.clone(),
            phase: "rolled_back".to_string(),
            backfill_mode: None,
            backfill_cursor: None,
            needs_full_recompute: true,
            hold_auto_reactivate: next_hold,
            rollback_reason: Some(next_reason.clone()),
            target_pack_version: next_target,
            updated_at: now_secs(opts.now_epoch_secs),
        };
        conn.batch_execute(&state.to_comment_sql(&target.pg_schema).map_err(ref_err)?)
            .map_err(pg_err)?;
        Ok(())
    })();
    match r2 {
        Ok(()) => conn.commit().map_err(pg_err)?,
        Err(e) => {
            let _ = conn.rollback();
            return Err(e);
        }
    }

    // Phase R3: ANALYZE per leaf + independent legacy readback verification.
    for p in &partitions {
        conn.batch_execute(&format!("ANALYZE {s}.{}", quoted(p)))
            .map_err(pg_err)?;
    }
    let readback = check_ddl(
        target,
        &CheckOptions {
            expect_legacy: true,
        },
    )?;
    if readback.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(DdlError::new(
            "store_failure",
            format!("post-rollback check-ddl --expect-legacy failed: {readback}"),
        ));
    }
    Ok(json!({
        "status": "ok",
        "changed": true,
        "domain": target.domain,
        "database": target.config.database,
        "pg_schema": target.pg_schema,
        "phase": "rolled_back",
        "hot_pack_version": 0,
        "hold_auto_reactivate": next_hold,
        "rollback_reason": next_reason,
        "target_pack_version": next_target,
        "needs_full_recompute": true,
        "drop_column": opts.drop_column,
        "indexes_created": idx_created,
        "indexes_reused": idx_reused,
        "elapsed_ms": t0.elapsed().as_millis() as u64,
    }))
}

/// Used by `store.rs` `install_schema`/`install_planned` to pick the correct
/// `DdlMode` and check the `MF3-2` intermediate-phase + `F4-1` pack-version
/// guards right after acquiring `LOCK TABLE schema_installs` + advisory xact lock.
pub(crate) fn guard_schema_install(
    conn: &mut PgConn,
    pg_schema: &str,
) -> Result<(DdlMode, Option<DdlState>), Refusal> {
    conn.assert_schema_allowed(pg_schema)
        .map_err(|e| e.refusal())?;
    if !try_advisory_xact_lock(conn, pg_schema).map_err(|_| Refusal {
        code: "store_failure",
        violations: Vec::new(),
    })? {
        return Err(Refusal {
            code: "store_busy",
            violations: Vec::new(),
        });
    }
    let state = read_ddl_state(conn, pg_schema).map_err(|_| Refusal {
        code: "store_failure",
        violations: Vec::new(),
    })?;
    if let Some(ref st) = state {
        if st.is_intermediate() {
            return Err(Refusal {
                code: "store_busy",
                violations: Vec::new(),
            });
        }
        if st.phase == "active" {
            if st.hot_pack_version != HOT_PACK_VERSION {
                return Err(Refusal {
                    code: "pg_pack_upgrade_requires_legacy",
                    violations: Vec::new(),
                });
            }
            return Ok((
                DdlMode::HotFields {
                    preserve_packer: true,
                },
                state,
            ));
        }
    }
    Ok((DdlMode::Legacy, state))
}
