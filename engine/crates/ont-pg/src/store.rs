//! The PostgreSQL store backend of the configured domains
//! (`specs/ont/store-pg.md` R21 to R30, R33, R34): `PgStore` implements
//! `ont_sql::StoreBackend`, `PgSnapshot` `DomainRead`, and `PgWrite`
//! `DomainWrite` and `DomainRead`, over the tables, views and functions of
//! `ddl` in one PostgreSQL schema a domain, with the codes of the SQLite
//! backend.
use crate::ddl::{
    DdlMode, DdlState, HOT_PACK_VERSION, ddl_digest, drop_retyped_indexes, install_ddl_with_mode,
    pg_ident, pushdown_expr, quoted, value_type_expr,
};
use crate::ddl_ops::{
    guard_schema_install, restore_preserved_grants_sql, snapshot_preserved_grants,
};
use crate::dialect::{TranslatedSql, translate_select_views};
use crate::wire::{
    OID_BOOL, OID_BYTEA, OID_FLOAT4, OID_FLOAT8, OID_INT2, OID_INT4, OID_INT8, OID_JSON, OID_JSONB,
    OID_NUMERIC, OID_OID, OID_TEXT, PgConfig, PgConn, PgConnectionScope, PgError, PgParam, PgRow,
    PgRows, bytea_bytes, check_pg_connection_policy,
};
use ont_core::schema::{
    CheckedSchema, FunctionDef, PropertyType, ScalarType, Schema, SchemaPin, SchemaSet, Violation,
    codes, valid_name,
};
use ont_core::{Change, Id, Knowledge, Observation, Scope};
use ont_sql::{
    ActionLogQuery, ActionRow, AppliedAction, CandidatePushdown, DomainRead, DomainWrite, Edit,
    FnCall, HEADS_BY_KEYS_MAX, Head, HeadAccess, HeadWithRow, HistoryRow, Install,
    InstallProvenance, LoggedAction, MAX_LOGGED_ANSWER_BYTES, MAX_SELECT_ROWS, ObjectViewRow, Plan,
    PlanHead, PlanHeads, PlanPin, Planned, PushdownForm, Refusal, RefusedAction,
    RefusedActionsQuery, SelectRefusal, SelectRows, SqlCell, StoreBackend, fold, plan_over,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

/// The domain of `PgStoreConfig::new`.
pub const DOMAIN: &str = "corpus";
/// The PostgreSQL schema of the domain of `PgStoreConfig::new`.
pub const DEFAULT_PG_SCHEMA: &str = "corpus";
/// The role that may read the views only, in `PgStoreConfig::new`.
pub const DEFAULT_READER_ROLE: &str = "corpus_reader";
/// The `statement_timeout` of one SELECT of a function of kind sql (H7).
pub const DEFAULT_SELECT_TIMEOUT_MS: u64 = 5000;
/// The `lock_timeout` of a write transaction or an install.
pub const LOCK_TIMEOUT_MS: u64 = 10_000;
/// The `lock_timeout` of `write_domain` (read-side `busy.jsonl` imports and
/// refused-row writes).
pub const LOG_LOCK_TIMEOUT_MS: u64 = 250;
const SELECT_SAVEPOINT: &str = "ont_select";
const STEP_SAVEPOINT: &str = "ont_step";
const MAX_MESSAGE_BYTES: usize = 200;
/// The most translated SQL function bodies cached per snapshot or write (LRU),
/// mirroring `wire::MAX_PREPARED_STATEMENTS`.
pub const MAX_TRANSLATED_SELECTS: usize = 64;

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct SelectCacheKey {
    schema_sha256: String,
    schema_version: u64,
    pg_schema: String,
    sql: String,
    param_order: Vec<String>,
}

struct SelectCacheEntry {
    translated: TranslatedSql,
    views: BTreeSet<String>,
    last_used: u64,
}

#[derive(Default)]
struct SelectCache {
    clock: u64,
    entries: HashMap<SelectCacheKey, SelectCacheEntry>,
}

impl SelectCache {
    fn tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn get(&mut self, key: &SelectCacheKey) -> Option<(TranslatedSql, BTreeSet<String>)> {
        let now = self.tick();
        let entry = self.entries.get_mut(key)?;
        entry.last_used = now;
        Some((entry.translated.clone(), entry.views.clone()))
    }

    fn insert(&mut self, key: SelectCacheKey, translated: TranslatedSql, views: BTreeSet<String>) {
        if self.entries.len() >= MAX_TRANSLATED_SELECTS
            && !self.entries.contains_key(&key)
            && let Some(evict) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&evict);
        }
        let now = self.tick();
        self.entries.insert(
            key,
            SelectCacheEntry {
                translated,
                views,
                last_used: now,
            },
        );
    }
}

/// One domain the store serves (R33): its name, the PostgreSQL schema that
/// holds it, and the role that may read its views only, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgDomain {
    pub name: String,
    pub pg_schema: String,
    pub reader_role: Option<String>,
}

/// Where the store is: the wire configuration (its password never shown),
/// the domains it serves and the time limit of one SELECT of a function of
/// kind sql.
#[derive(Debug, Clone)]
pub struct PgStoreConfig {
    pub wire: PgConfig,
    pub domains: Vec<PgDomain>,
    pub select_timeout_ms: u64,
}
impl PgStoreConfig {
    /// `wire` with the one domain `corpus` in the schema `corpus`, the
    /// reader `corpus_reader`, and a SELECT time limit of 5000 ms.
    pub fn new(wire: PgConfig) -> Self {
        Self {
            wire,
            domains: vec![PgDomain {
                name: DOMAIN.to_string(),
                pg_schema: DEFAULT_PG_SCHEMA.to_string(),
                reader_role: Some(DEFAULT_READER_ROLE.to_string()),
            }],
            select_timeout_ms: DEFAULT_SELECT_TIMEOUT_MS,
        }
    }

    /// `wire` with `domains` and a SELECT time limit of 5000 ms (R33). A
    /// name, schema or role that is not a schema name, a name or schema
    /// given twice, an empty domain list, or a zero-PII policy violation
    /// is `store_failure`.
    pub fn with_domains(wire: PgConfig, domains: Vec<PgDomain>) -> Result<Self, Refusal> {
        check_domains(&domains)?;
        for d in &domains {
            check_pg_connection_policy(&wire.database, &d.name, &d.pg_schema, None).map_err(pg)?;
        }
        Ok(Self {
            wire,
            domains,
            select_timeout_ms: DEFAULT_SELECT_TIMEOUT_MS,
        })
    }

    /// The configured domain `name`.
    pub fn domain(&self, name: &str) -> Option<&PgDomain> {
        self.domains.iter().find(|d| d.name == name)
    }
}

/// Non-empty list, every name a schema name, no name and no PostgreSQL schema twice.
fn check_domains(domains: &[PgDomain]) -> Result<(), Refusal> {
    if domains.is_empty() {
        return Err(failure());
    }
    let mut names = BTreeSet::new();
    let mut schemas = BTreeSet::new();
    for d in domains {
        let valid = valid_name(&d.name)
            && valid_name(&d.pg_schema)
            && d.reader_role.as_deref().is_none_or(valid_name);
        if !valid || !names.insert(d.name.as_str()) || !schemas.insert(d.pg_schema.as_str()) {
            return Err(failure());
        }
    }
    Ok(())
}

fn refusal(code: &'static str) -> Refusal {
    Refusal {
        code,
        violations: Vec::new(),
    }
}
fn failure() -> Refusal {
    refusal("store_failure")
}
fn schema_refusal(violations: Vec<Violation>) -> Refusal {
    Refusal {
        code: "schema_violation",
        violations,
    }
}
fn violation(code: &'static str, pointer: impl Into<String>) -> Refusal {
    schema_refusal(vec![Violation {
        code,
        pointer: pointer.into(),
        message: None,
    }])
}
fn pg(e: PgError) -> Refusal {
    e.refusal()
}
fn to_i64(v: u64) -> Result<i64, Refusal> {
    i64::try_from(v).map_err(|_| refusal("value_out_of_range"))
}
fn to_u64(v: i64) -> Result<u64, Refusal> {
    u64::try_from(v).map_err(|_| failure())
}
fn limit_i64(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}
fn esc(s: &str) -> String {
    s.replace('~', "~0").replace('/', "~1")
}
fn cut(text: &str) -> String {
    let mut end = text.len().min(MAX_MESSAGE_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default().to_string()
}
// The crate names no `serde` trait (its dependencies stay `serde_json`):
// these are macros so that each call site infers its type.
macro_rules! json_text {
    ($value:expr) => {
        serde_json::to_string($value).map_err(|_| failure())
    };
}
macro_rules! decode {
    ($raw:expr) => {
        serde_json::from_str($raw).map_err(|_| failure())
    };
}
macro_rules! decode_word {
    ($word:expr) => {
        serde_json::from_value(Value::String($word)).map_err(|_| failure())
    };
}
macro_rules! word {
    ($value:expr) => {
        match serde_json::to_value($value) {
            Ok(Value::String(s)) => Ok(s),
            _ => Err(failure()),
        }
    };
}
/// The lowercase sha256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// Cells of a text-form row.
fn txt(row: &PgRow, i: usize) -> Result<String, Refusal> {
    row.get(i).map(str::to_string).ok_or_else(failure)
}
fn opt(row: &PgRow, i: usize) -> Option<String> {
    row.get(i).map(str::to_string)
}
fn int(row: &PgRow, i: usize) -> Result<i64, Refusal> {
    row.get(i).and_then(|v| v.parse().ok()).ok_or_else(failure)
}
fn opt_int(row: &PgRow, i: usize) -> Result<Option<i64>, Refusal> {
    row.get(i)
        .map(|v| v.parse().map_err(|_| failure()))
        .transpose()
}
fn boolean(row: &PgRow, i: usize) -> Result<bool, Refusal> {
    match row.get(i) {
        Some("t") => Ok(true),
        Some("f") => Ok(false),
        _ => Err(failure()),
    }
}

/// A stored scope must be a valid `Scope::Domain` of the domain.
fn decode_scope(raw: &str, domain: &str) -> Result<Scope, Refusal> {
    let scope: Scope = decode!(raw)?;
    match &scope {
        Scope::Domain { domain: d, .. } if d == domain && scope.validate().is_ok() => Ok(scope),
        _ => Err(failure()),
    }
}

/// The latest `schema_installs` row: version, sha256 and bytes.
struct Latest {
    version: i64,
    sha256: String,
    bytes: Vec<u8>,
}

/// Read the latest `schema_installs` row including `source_path` for `plan_schema` / `install_planned`.
fn latest_for_plan(
    conn: &mut PgConn,
    s: &str,
) -> Result<Option<(Latest, Option<String>)>, PgError> {
    let bad = || PgError::client("schema_installs row does not decode");
    let rows = conn.query_raw_formats(
        &format!(
            "SELECT version, sha256, bytes, source_path FROM {s}.schema_installs ORDER BY version DESC LIMIT 1"
        ),
        &[],
        &[0, 0, 1, 0],
    )?;
    let Some(row) = rows.rows.first() else {
        return Ok(None);
    };
    let version = row
        .first()
        .and_then(|v| v.as_deref())
        .and_then(|b| std::str::from_utf8(b).ok())
        .and_then(|t| t.parse::<i64>().ok())
        .ok_or_else(bad)?;
    let sha256 = row
        .get(1)
        .and_then(|v| v.as_deref())
        .and_then(|b| std::str::from_utf8(b).ok())
        .map(str::to_string)
        .ok_or_else(bad)?;
    let raw_bytes = row.get(2).and_then(|v| v.as_deref()).ok_or_else(bad)?;
    let bytes = if rows.format_codes.get(2).copied() == Some(1) {
        raw_bytes.to_vec()
    } else {
        let text = std::str::from_utf8(raw_bytes).map_err(|_| bad())?;
        bytea_bytes(text).ok_or_else(bad)?
    };
    let source_path = match row.get(3).and_then(|v| v.as_deref()) {
        None => None,
        Some(b) => Some(std::str::from_utf8(b).map_err(|_| bad())?.to_string()),
    };
    Ok(Some((
        Latest {
            version,
            sha256,
            bytes,
        },
        source_path,
    )))
}

/// The heads a plan counts, read from the partitions of `<s>.heads` (R29).
struct PgHeads<'a> {
    conn: &'a mut PgConn,
    s: &'a str,
}
impl PlanHeads for PgHeads<'_> {
    const MIGRATES: bool = false;
    fn heads(
        &mut self,
        object_type: Option<&str>,
        property: Option<&str>,
    ) -> Result<Vec<PlanHead>, Refusal> {
        let mut sql = format!(
            "SELECT type, key, (fields -> $1)::text FROM {}.heads WHERE NOT retracted",
            self.s
        );
        let mut params = vec![match property {
            Some(p) => PgParam::text(p),
            None => PgParam::null(OID_TEXT),
        }];
        if let Some(ty) = object_type {
            sql.push_str(" AND type = $2");
            params.push(PgParam::text(ty));
        }
        let rows = self.conn.query(&sql, &params).map_err(pg)?;
        rows.rows
            .iter()
            .map(|r| {
                Ok(PlanHead {
                    object_type: txt(r, 0)?,
                    key: txt(r, 1)?,
                    held: r.get(2).map(|held| decode!(held)).transpose()?,
                })
            })
            .collect()
    }
}

/// The plan of `checked` against the latest install `latest` of `domain`,
/// its heads counted over `conn` (R29).
fn plan_latest(
    conn: &mut PgConn,
    s: &str,
    domain: &str,
    latest: &Latest,
    checked: &CheckedSchema,
) -> Result<Plan, Refusal> {
    let from = PlanPin {
        version: to_u64(latest.version)?,
        sha256: latest.sha256.clone(),
    };
    plan_over(
        &mut PgHeads { conn, s },
        domain,
        from,
        &latest.bytes,
        checked,
    )
}

fn latest_install(conn: &mut PgConn, s: &str, with_bytes: bool) -> Result<Option<Latest>, PgError> {
    let bad = || PgError::client("schema_installs row does not decode");
    if with_bytes {
        let rows = conn.query_raw_formats(
            &format!("SELECT version, sha256, bytes FROM {s}.schema_installs ORDER BY version DESC LIMIT 1"),
            &[],
            &[0, 0, 1],
        )?;
        let Some(row) = rows.rows.first() else {
            return Ok(None);
        };
        let version = row
            .first()
            .and_then(|v| v.as_deref())
            .and_then(|b| std::str::from_utf8(b).ok())
            .and_then(|t| t.parse::<i64>().ok())
            .ok_or_else(bad)?;
        let sha256 = row
            .get(1)
            .and_then(|v| v.as_deref())
            .and_then(|b| std::str::from_utf8(b).ok())
            .map(str::to_string)
            .ok_or_else(bad)?;
        let raw_bytes = row.get(2).and_then(|v| v.as_deref()).ok_or_else(bad)?;
        let bytes = if rows.format_codes.get(2).copied() == Some(1) {
            raw_bytes.to_vec()
        } else {
            let text = std::str::from_utf8(raw_bytes).map_err(|_| bad())?;
            bytea_bytes(text).ok_or_else(bad)?
        };
        return Ok(Some(Latest {
            version,
            sha256,
            bytes,
        }));
    }
    let rows = conn.query(
        &format!(
            "SELECT version, sha256, NULL FROM {s}.schema_installs ORDER BY version DESC LIMIT 1"
        ),
        &[],
    )?;
    let Some(row) = rows.rows.first() else {
        return Ok(None);
    };
    let version = int(row, 0).map_err(|_| bad())?;
    let sha256 = txt(row, 1).map_err(|_| bad())?;
    Ok(Some(Latest {
        version,
        sha256,
        bytes: Vec::new(),
    }))
}

/// The checked schema of an install row: its bytes check as installed
/// bytes of `domain`, beside the object types of the other domains
/// `others`, with the row's version and sha256.
fn checked_install(
    latest: &Latest,
    domain: &str,
    others: &BTreeSet<String>,
) -> Result<CheckedSchema, Refusal> {
    let checked = Schema::check_installed_bytes(&latest.bytes, others).map_err(schema_refusal)?;
    let pin = checked.pin();
    if pin.domain != domain {
        return Err(failure());
    }
    if pin.version != to_u64(latest.version)? || pin.sha256 != latest.sha256 {
        return Err(refusal("schema_pin_mismatch"));
    }
    Ok(checked)
}

/// The object type names of every domain of `set` but `domain`.
fn other_types(set: &SchemaSet, domain: &str) -> BTreeSet<String> {
    set.pins()
        .keys()
        .filter(|d| d.as_str() != domain)
        .filter_map(|d| set.schema(d))
        .flat_map(|s| s.object_types.keys().cloned())
        .collect()
}

/// The schema set of the latest install of each domain, each checked
/// beside the other domains' object type names and against its own row.
fn load_set(installs: &[(&str, Latest)]) -> Result<SchemaSet, Refusal> {
    if let [(domain, latest)] = installs {
        let checked = checked_install(latest, domain, &BTreeSet::new())?;
        return SchemaSet::installed(vec![checked]).map_err(schema_refusal);
    }
    let types: Vec<BTreeSet<String>> = installs
        .iter()
        .map(|(_, latest)| {
            Schema::parse(&latest.bytes)
                .map(|s| s.object_types.keys().cloned().collect())
                .unwrap_or_default()
        })
        .collect();
    let mut checked = Vec::new();
    for (i, (domain, latest)) in installs.iter().enumerate() {
        let others: BTreeSet<String> = types
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .flat_map(|(_, ts)| ts.iter().cloned())
            .collect();
        checked.push(checked_install(latest, domain, &others)?);
    }
    SchemaSet::installed(checked).map_err(schema_refusal)
}

/// Whether the latest row is `pin`.
fn same_pin(latest: Option<&Latest>, pin: Option<&SchemaPin>) -> Result<bool, Refusal> {
    Ok(match (latest, pin) {
        (Some(l), Some(p)) => to_i64(p.version)? == l.version && p.sha256 == l.sha256,
        _ => false,
    })
}

/// The store: one connection of the writer, the schema set of the latest
/// install of each configured domain in its PostgreSQL schema.
pub struct PgStore {
    config: PgStoreConfig,
    conn: RefCell<PgConn>,
    set: SchemaSet,
    immutable: BTreeSet<String>,
}

impl std::fmt::Debug for PgStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgStore")
            .field("config", &self.config)
            .field("domains", &self.set.pins().keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl PgStore {
    /// Connect and read the latest `schema_installs` row of each
    /// configured domain's schema, in name order (R22): none, or no schema
    /// or table yet, leaves the domain uninstalled; a row of another domain
    /// is `store_failure`. A configuration `with_domains` refuses is
    /// `store_failure` before any connection.
    pub fn open(config: PgStoreConfig) -> Result<Self, Refusal> {
        check_domains(&config.domains)?;
        let mut conn = PgConn::connect_checked(
            &config.wire,
            PgConnectionScope::StoreDomains {
                domains: &config.domains,
            },
        )
        .map_err(pg)?;
        let ordered: BTreeMap<&str, &PgDomain> = config
            .domains
            .iter()
            .map(|d| (d.name.as_str(), d))
            .collect();
        let mut installs = Vec::new();
        for d in ordered.values() {
            conn.assert_schema_allowed(&d.pg_schema).map_err(pg)?;
            match latest_install(&mut conn, &quoted(&d.pg_schema), true) {
                Ok(None) => {}
                Ok(Some(latest)) => installs.push((d.name.as_str(), latest)),
                Err(e) if matches!(e.sqlstate.as_deref(), Some("42P01" | "3F000")) => {}
                Err(e) => return Err(pg(e)),
            }
        }
        let set = load_set(&installs)?;
        for d in ordered.values() {
            if let Some(schema) = set.schema(&d.name) {
                check_pg_connection_policy(conn.database(), &d.name, &d.pg_schema, Some(schema))
                    .map_err(pg)?;
            }
        }
        drop(installs);
        Ok(Self {
            config,
            conn: RefCell::new(conn),
            set,
            immutable: BTreeSet::new(),
        })
    }

    /// The configuration the store was opened with.
    pub fn config(&self) -> &PgStoreConfig {
        &self.config
    }

    /// Build a [`crate::ddl_ops::DdlTarget`] for a configured domain so CLI
    /// post-commit hooks (`ont schema install`) can invoke online index
    /// reconciliation on a separate direct connection outside any transaction.
    pub fn domain_ddl_target(&self, domain: &str) -> Option<crate::ddl_ops::DdlTarget> {
        let d = self.config.domain(domain)?;
        Some(crate::ddl_ops::DdlTarget {
            config: self.config.wire.clone(),
            domain: d.name.clone(),
            pg_schema: d.pg_schema.clone(),
            reader_role: d.reader_role.clone(),
        })
    }

    /// The domain must be configured and installed, else
    /// `unknown_domain`; the answer is its configuration.
    fn check_domain(&self, domain: &str) -> Result<PgDomain, Refusal> {
        match self.config.domain(domain) {
            Some(d) if self.set.pin(domain).is_some() => Ok(d.clone()),
            _ => Err(refusal("unknown_domain")),
        }
    }

    /// The writer's connection, opened again when a failure broke it.
    fn ready(&self) -> Result<(), Refusal> {
        let mut conn = self.conn.try_borrow_mut().map_err(|_| failure())?;
        if conn.is_broken() {
            *conn = PgConn::connect_checked(
                &self.config.wire,
                PgConnectionScope::StoreDomains {
                    domains: &self.config.domains,
                },
            )
            .map_err(pg)?;
        }
        Ok(())
    }

    fn tx<T>(
        &self,
        domain: &PgDomain,
        set: &SchemaSet,
        keep: bool,
        lock_ms: u64,
        lock_mode: Option<&str>,
        f: impl FnOnce(&mut PgWrite<'_>) -> Result<T, Refusal>,
    ) -> Result<(T, Option<SchemaSet>), Refusal> {
        self.ready()?;
        let schema_q = quoted(&domain.pg_schema);
        let rollback = |conn: &RefCell<PgConn>| {
            if let Ok(mut c) = conn.try_borrow_mut() {
                let _ = c.rollback();
            }
        };
        let begun = (|| {
            let mut c = self.conn.try_borrow_mut().map_err(|_| failure())?;
            c.assert_schema_allowed(&domain.pg_schema).map_err(pg)?;
            c.batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")
                .map_err(pg)?;
            c.batch_execute(&format!("SET LOCAL lock_timeout = {lock_ms}"))
                .map_err(pg)?;
            if let Some(mode) = lock_mode {
                c.batch_execute(&format!(
                    "LOCK TABLE {schema_q}.schema_installs IN {mode} MODE"
                ))
                .map_err(pg)?;
            }
            refresh(&mut c, &schema_q, &domain.name, &domain.pg_schema, set)
        })();
        let refreshed = match begun {
            Ok(r) => r,
            Err(e) => {
                rollback(&self.conn);
                return Err(e);
            }
        };
        let current = refreshed.as_ref().unwrap_or(set);
        let out = match PgWrite::new(&self.conn, &self.config, domain, current) {
            Ok(mut w) => f(&mut w),
            Err(e) => Err(e),
        };
        let mut c = self.conn.try_borrow_mut().map_err(|_| failure())?;
        match out {
            Ok(v) if keep => {
                c.commit().map_err(pg)?;
                Ok((v, refreshed))
            }
            Ok(v) => {
                c.rollback().map_err(pg)?;
                Ok((v, None))
            }
            Err(e) => {
                let _ = c.rollback();
                Err(e)
            }
        }
    }

    /// Install a schema of a configured domain without plan or gate
    /// (R24): in one transaction the DDL of `install_ddl` in the domain's
    /// schema with its reader role, then, under the lock of
    /// `schema_installs`, the latest row's bytes are a no-op (rolled back),
    /// a version not above it `schema_version_conflict`, else the new row.
    /// A domain not configured is `unknown_domain` before any statement.
    pub fn install_schema(
        &mut self,
        bytes: &[u8],
        install: &Install,
    ) -> Result<SchemaPin, Refusal> {
        let candidate = Schema::parse(bytes).map(|s| s.domain).unwrap_or_default();
        let Some(domain) = self.config.domain(&candidate).cloned() else {
            return Err(refusal("unknown_domain"));
        };
        let checked = Schema::check_bytes(bytes, &other_types(&self.set, &candidate))
            .map_err(schema_refusal)?;
        check_pg_connection_policy(
            &self.config.wire.database,
            &domain.name,
            &domain.pg_schema,
            Some(checked.schema()),
        )
        .map_err(pg)?;
        let next = self
            .set
            .with_domain(checked.clone())
            .map_err(schema_refusal)?;
        self.ready()?;
        let pin = checked.pin().clone();
        let has_table = self.set.pin(&candidate).is_some();
        let s = quoted(&domain.pg_schema);
        let mut c = self.conn.try_borrow_mut().map_err(|_| failure())?;
        c.assert_schema_allowed(&domain.pg_schema).map_err(pg)?;
        check_pg_connection_policy(
            c.database(),
            &domain.name,
            &domain.pg_schema,
            Some(checked.schema()),
        )
        .map_err(pg)?;
        let run = (|| -> Result<bool, Refusal> {
            c.batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")
                .map_err(pg)?;
            c.batch_execute(&format!("SET LOCAL lock_timeout = {LOCK_TIMEOUT_MS}"))
                .map_err(pg)?;
            let table_exists = has_table
                || c.query(
                    "SELECT pg_catalog.to_regclass($1) IS NOT NULL",
                    &[PgParam::text(format!("{s}.schema_installs"))],
                )
                .map_err(pg)?
                .rows
                .first()
                .and_then(|r| r.get(0))
                    == Some("t");
            if table_exists {
                c.batch_execute(&format!("LOCK TABLE {s}.schema_installs IN EXCLUSIVE MODE"))
                    .map_err(pg)?;
            }
            // MF3-2 + F4-1: acquire advisory xact lock and check persisted phase
            // and hot_pack_version BEFORE running any DDL.
            let (ddl_mode, prev_state) = guard_schema_install(&mut c, &domain.pg_schema)?;
            let preserved = if table_exists {
                snapshot_preserved_grants(&mut c, &domain.pg_schema, domain.reader_role.as_deref())
                    .map_err(pg)?
            } else {
                Default::default()
            };
            let ddl = install_ddl_with_mode(
                checked.schema(),
                c.database(),
                &domain.pg_schema,
                domain.reader_role.as_deref(),
                ddl_mode,
            )?;
            if table_exists && let Some(latest) = latest_install(&mut c, &s, false).map_err(pg)? {
                if latest.sha256 == pin.sha256 {
                    return Ok(false);
                }
                if to_i64(pin.version)? <= latest.version {
                    return Err(refusal("schema_version_conflict"));
                }
            }
            for statement in &ddl {
                c.batch_execute(statement).map_err(pg)?;
            }
            if !table_exists {
                c.batch_execute(&format!("LOCK TABLE {s}.schema_installs IN EXCLUSIVE MODE"))
                    .map_err(pg)?;
                if let Some(latest) = latest_install(&mut c, &s, false).map_err(pg)? {
                    if latest.sha256 == pin.sha256 {
                        return Ok(false);
                    }
                    if to_i64(pin.version)? <= latest.version {
                        return Err(refusal("schema_version_conflict"));
                    }
                }
            }
            let text = |v: &Option<String>| match v {
                Some(t) => PgParam::text(t.clone()),
                None => PgParam::null(OID_TEXT),
            };
            c.execute(
                &format!("INSERT INTO {s}.schema_installs(version,sha256,bytes,installed_at,source_repository,source_commit,source_path,principal,host,role,client,plan_sha256,request) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)"),
                &[
                    PgParam::int8(to_i64(pin.version)?),
                    PgParam::text(pin.sha256.to_ascii_lowercase()),
                    PgParam::bytea(bytes),
                    PgParam::int8(to_i64(install.installed_at)?),
                    text(&install.source_repository),
                    text(&install.source_commit),
                    text(&install.source_path),
                    text(&install.principal),
                    text(&install.host),
                    text(&install.role),
                    text(&install.client),
                    text(&install.plan_sha256),
                    text(&install.request),
                ],
            )
            .map_err(pg)?;
            if table_exists {
                let rel_rows = c
                    .query(
                        "SELECT c.relname FROM pg_catalog.pg_class c \
                         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                         WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v')",
                        &[PgParam::text(domain.pg_schema.clone())],
                    )
                    .map_err(pg)?;
                let existing_rels: BTreeSet<String> = rel_rows
                    .rows
                    .iter()
                    .filter_map(|r| r.get(0).map(str::to_string))
                    .collect();
                for stmt in
                    restore_preserved_grants_sql(&domain.pg_schema, &preserved, &existing_rels)
                {
                    c.batch_execute(&stmt).map_err(pg)?;
                }
            }
            if let Some(mut st) = prev_state {
                st.schema_version = pin.version;
                st.schema_sha256 = pin.sha256.to_ascii_lowercase();
                st.updated_at = to_i64(install.installed_at)?;
                if matches!(ddl_mode, DdlMode::HotFields { .. }) {
                    st.ddl_digest = Some(ddl_digest(
                        checked.schema(),
                        &pin.sha256,
                        &domain.pg_schema,
                        domain.reader_role.as_deref(),
                        HOT_PACK_VERSION,
                    )?);
                } else if st.phase == "rolled_back" {
                    st.ddl_digest = Some(ddl_digest(
                        checked.schema(),
                        &pin.sha256,
                        &domain.pg_schema,
                        domain.reader_role.as_deref(),
                        0,
                    )?);
                }
                c.batch_execute(&st.to_comment_sql(&domain.pg_schema)?)
                    .map_err(pg)?;
            }
            Ok(true)
        })();
        // DDL may drop and recreate views; discard cached statements so later
        // queries never hit 0A000 (cached plan must not change result type).
        c.clear_prepared();
        match run {
            Ok(true) => {
                c.commit().map_err(pg)?;
                drop(c);
                self.set = next;
                Ok(pin)
            }
            Ok(false) => {
                c.rollback().map_err(pg)?;
                drop(c);
                self.set = next;
                Ok(pin)
            }
            Err(e) => {
                let _ = c.rollback();
                Err(e)
            }
        }
    }

    /// The plan of a candidate schema against its domain's latest install over
    /// one read-only snapshot, with the heads each breaking change touches
    /// (R29); writes nothing.
    pub fn plan_schema(&self, bytes: &[u8]) -> Result<Plan, Refusal> {
        let candidate = Schema::parse(bytes).map(|s| s.domain).unwrap_or_default();
        let Some(domain) = self.config.domain(&candidate).cloned() else {
            return Err(refusal("unknown_domain"));
        };
        let checked = Schema::check_bytes(bytes, &other_types(&self.set, &candidate))
            .map_err(schema_refusal)?;
        check_pg_connection_policy(
            &self.config.wire.database,
            &domain.name,
            &domain.pg_schema,
            Some(checked.schema()),
        )
        .map_err(pg)?;
        self.set
            .with_domain(checked.clone())
            .map_err(schema_refusal)?;
        if self.set.pin(&candidate).is_none() {
            return Ok(Plan::unchanged(&candidate, None, checked.pin()));
        }
        self.ready()?;
        let s = quoted(&domain.pg_schema);
        let mut c = self.conn.try_borrow_mut().map_err(|_| failure())?;
        c.assert_schema_allowed(&domain.pg_schema).map_err(pg)?;
        check_pg_connection_policy(
            c.database(),
            &domain.name,
            &domain.pg_schema,
            Some(checked.schema()),
        )
        .map_err(pg)?;
        let plan = (|| {
            c.batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .map_err(pg)?;
            match latest_for_plan(&mut c, &s).map_err(pg)? {
                None => Ok(Plan::unchanged(&candidate, None, checked.pin())),
                Some((latest, _)) => plan_latest(&mut c, &s, &candidate, &latest, &checked),
            }
        })();
        let _ = c.rollback();
        plan
    }

    /// Install a candidate schema through its plan in one transaction (R29). A
    /// breaking change is installed when it touches no head and the install
    /// names the request that accepted it; no migration runs.
    pub fn install_planned(&mut self, bytes: &[u8], install: &Install) -> Result<Planned, Refusal> {
        let candidate = Schema::parse(bytes).map(|s| s.domain).unwrap_or_default();
        let Some(domain) = self.config.domain(&candidate).cloned() else {
            return Err(refusal("unknown_domain"));
        };
        let checked = Schema::check_bytes(bytes, &other_types(&self.set, &candidate))
            .map_err(schema_refusal)?;
        check_pg_connection_policy(
            &self.config.wire.database,
            &domain.name,
            &domain.pg_schema,
            Some(checked.schema()),
        )
        .map_err(pg)?;
        let next = self
            .set
            .with_domain(checked.clone())
            .map_err(schema_refusal)?;
        self.ready()?;
        let pin = checked.pin().clone();
        let has_table = self.set.pin(&candidate).is_some();
        let s = quoted(&domain.pg_schema);
        let mut c = self.conn.try_borrow_mut().map_err(|_| failure())?;
        c.assert_schema_allowed(&domain.pg_schema).map_err(pg)?;
        check_pg_connection_policy(
            c.database(),
            &domain.name,
            &domain.pg_schema,
            Some(checked.schema()),
        )
        .map_err(pg)?;
        // The plan over the rows `c` reads and whether to install it: false for
        // the latest install's own bytes.
        let gate = |c: &mut PgConn| -> Result<(Plan, bool), Refusal> {
            let Some((latest, source_path)) = latest_for_plan(c, &s).map_err(pg)? else {
                return Ok((Plan::unchanged(&candidate, None, &pin), true));
            };
            let plan = plan_latest(c, &s, &candidate, &latest, &checked)?;
            if latest.sha256 == pin.sha256 {
                return Ok((plan, false));
            }
            if source_path.is_some() && install.source_path.is_none() {
                return Err(refusal("install_requires_commit"));
            }
            if !plan.uncovered.is_empty() {
                return Err(refusal("breaking_change_has_heads"));
            }
            if plan.breaking && install.request.is_none() {
                return Err(refusal("plan_not_accepted"));
            }
            Ok((plan, true))
        };
        let run = (|| -> Result<(Plan, bool), Refusal> {
            c.batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")
                .map_err(pg)?;
            c.batch_execute(&format!("SET LOCAL lock_timeout = {LOCK_TIMEOUT_MS}"))
                .map_err(pg)?;
            let table_exists = has_table
                || c.query(
                    "SELECT pg_catalog.to_regclass($1) IS NOT NULL",
                    &[PgParam::text(format!("{s}.schema_installs"))],
                )
                .map_err(pg)?
                .rows
                .first()
                .and_then(|r| r.get(0))
                    == Some("t");
            if table_exists {
                c.batch_execute(&format!("LOCK TABLE {s}.schema_installs IN EXCLUSIVE MODE"))
                    .map_err(pg)?;
            }
            // MF3-2 + F4-1: acquire advisory xact lock and check persisted phase
            // and hot_pack_version BEFORE running any DDL.
            let (ddl_mode, prev_state) = guard_schema_install(&mut c, &domain.pg_schema)?;
            let preserved = if table_exists {
                snapshot_preserved_grants(&mut c, &domain.pg_schema, domain.reader_role.as_deref())
                    .map_err(pg)?
            } else {
                Default::default()
            };
            let ddl = install_ddl_with_mode(
                checked.schema(),
                c.database(),
                &domain.pg_schema,
                domain.reader_role.as_deref(),
                ddl_mode,
            )?;
            let plan = if table_exists {
                let (p, proceed) = gate(&mut c)?;
                if !proceed {
                    return Ok((p, false));
                }
                c.batch_execute(&drop_retyped_indexes(checked.schema(), &domain.pg_schema)?)
                    .map_err(pg)?;
                for statement in &ddl {
                    c.batch_execute(statement).map_err(pg)?;
                }
                p
            } else {
                for statement in &ddl {
                    c.batch_execute(statement).map_err(pg)?;
                }
                c.batch_execute(&format!("LOCK TABLE {s}.schema_installs IN EXCLUSIVE MODE"))
                    .map_err(pg)?;
                // Re-read and gate under the exclusive lock so a racing first install cannot bypass
                // version, commit-form, or breaking-change checks (DDL rolls back on Err/no-op).
                let (p, proceed) = gate(&mut c)?;
                if !proceed {
                    return Ok((p, false));
                }
                p
            };
            let plan_sha = plan.sha256();
            let text = |v: &Option<String>| match v {
                Some(t) => PgParam::text(t.clone()),
                None => PgParam::null(OID_TEXT),
            };
            c.execute(
                &format!("INSERT INTO {s}.schema_installs(version,sha256,bytes,installed_at,source_repository,source_commit,source_path,principal,host,role,client,plan_sha256,request) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)"),
                &[
                    PgParam::int8(to_i64(pin.version)?),
                    PgParam::text(pin.sha256.to_ascii_lowercase()),
                    PgParam::bytea(bytes),
                    PgParam::int8(to_i64(install.installed_at)?),
                    text(&install.source_repository),
                    text(&install.source_commit),
                    text(&install.source_path),
                    text(&install.principal),
                    text(&install.host),
                    text(&install.role),
                    text(&install.client),
                    PgParam::text(plan_sha),
                    text(&install.request),
                ],
            )
            .map_err(pg)?;
            if table_exists {
                let rel_rows = c
                    .query(
                        "SELECT c.relname FROM pg_catalog.pg_class c \
                         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                         WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v')",
                        &[PgParam::text(domain.pg_schema.clone())],
                    )
                    .map_err(pg)?;
                let existing_rels: BTreeSet<String> = rel_rows
                    .rows
                    .iter()
                    .filter_map(|r| r.get(0).map(str::to_string))
                    .collect();
                for stmt in
                    restore_preserved_grants_sql(&domain.pg_schema, &preserved, &existing_rels)
                {
                    c.batch_execute(&stmt).map_err(pg)?;
                }
            }
            if let Some(mut st) = prev_state {
                st.schema_version = pin.version;
                st.schema_sha256 = pin.sha256.to_ascii_lowercase();
                st.updated_at = to_i64(install.installed_at)?;
                if matches!(ddl_mode, DdlMode::HotFields { .. }) {
                    st.ddl_digest = Some(ddl_digest(
                        checked.schema(),
                        &pin.sha256,
                        &domain.pg_schema,
                        domain.reader_role.as_deref(),
                        HOT_PACK_VERSION,
                    )?);
                } else if st.phase == "rolled_back" {
                    st.ddl_digest = Some(ddl_digest(
                        checked.schema(),
                        &pin.sha256,
                        &domain.pg_schema,
                        domain.reader_role.as_deref(),
                        0,
                    )?);
                }
                c.batch_execute(&st.to_comment_sql(&domain.pg_schema)?)
                    .map_err(pg)?;
            }
            Ok((plan, true))
        })();
        c.clear_prepared();
        match run {
            Ok((plan, true)) => {
                c.commit().map_err(pg)?;
                drop(c);
                self.set = next;
                Ok(Planned {
                    pin,
                    changed: true,
                    plan,
                    migrated: 0,
                    backed_up: false,
                })
            }
            Ok((plan, false)) => {
                c.rollback().map_err(pg)?;
                drop(c);
                self.set = next;
                Ok(Planned {
                    pin,
                    changed: false,
                    plan,
                    migrated: 0,
                    backed_up: false,
                })
            }
            Err(e) => {
                let _ = c.rollback();
                Err(e)
            }
        }
    }
}

/// Inside a transaction: the set to use when the latest install of
/// `domain` in the schema `s` differs from the cached pin (re-read and
/// re-checked, the other domains kept), else `None`.
fn refresh(
    conn: &mut PgConn,
    s: &str,
    domain: &str,
    pg_schema: &str,
    set: &SchemaSet,
) -> Result<Option<SchemaSet>, Refusal> {
    conn.assert_schema_allowed(pg_schema).map_err(pg)?;
    let latest = latest_install(conn, s, false)
        .map_err(pg)?
        .ok_or_else(failure)?;
    if same_pin(Some(&latest), set.pin(domain))? {
        return Ok(None);
    }
    let latest = latest_install(conn, s, true)
        .map_err(pg)?
        .ok_or_else(failure)?;
    let checked = checked_install(&latest, domain, &other_types(set, domain))?;
    check_pg_connection_policy(conn.database(), domain, pg_schema, Some(checked.schema()))
        .map_err(pg)?;
    Ok(Some(set.with_domain(checked).map_err(schema_refusal)?))
}

impl StoreBackend for PgStore {
    type Snapshot = PgSnapshot;
    type Write<'a> = PgWrite<'a>;

    fn schema_set(&self) -> &SchemaSet {
        &self.set
    }
    fn domains(&self) -> Vec<&str> {
        self.set.pins().keys().map(String::as_str).collect()
    }
    fn immutable_domains(&self) -> &BTreeSet<String> {
        &self.immutable
    }
    fn snapshot(&self, domain: &str) -> Result<PgSnapshot, Refusal> {
        let d = self.check_domain(domain)?;
        let schema = self.set.schema(domain);
        let object_types = schema
            .map(|s| s.object_types.keys().cloned().collect())
            .unwrap_or_default();
        PgSnapshot::begin(&self.config, &d, self.set.pin(domain), schema, object_types)
    }
    fn write<T>(
        &mut self,
        domain: &str,
        f: impl FnOnce(&mut Self::Write<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        let d = self.check_domain(domain)?;
        let (out, fresh) = self.tx(
            &d,
            &self.set,
            true,
            LOCK_TIMEOUT_MS,
            Some("SHARE ROW EXCLUSIVE"),
            f,
        )?;
        if let Some(fresh) = fresh {
            self.set = fresh;
        }
        Ok(out)
    }
    fn write_domain<T>(
        &self,
        domain: &str,
        f: impl FnOnce(&mut Self::Write<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        let d = self.check_domain(domain)?;
        self.tx(
            &d,
            &self.set,
            true,
            LOG_LOCK_TIMEOUT_MS,
            Some("SHARE ROW EXCLUSIVE"),
            f,
        )
        .map(|(out, _)| out)
    }
    fn log_fn_calls(
        &self,
        domain: &str,
        calls: &[FnCall],
        each_in_step: bool,
        before: impl FnOnce() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let d = self.check_domain(domain)?;
        if calls.is_empty() {
            return Ok(());
        }
        // Take ROW SHARE on `schema_installs` before inserting into `fn_calls`
        // to match the install lock order (EXCLUSIVE on `schema_installs`,
        // then SHARE on `fn_calls` for CREATE INDEX IF NOT EXISTS). ROW SHARE
        // does not conflict with SHARE ROW EXCLUSIVE writers; only a running
        // install holding EXCLUSIVE blocks it (up to 10 s).
        self.tx(
            &d,
            &self.set,
            true,
            LOCK_TIMEOUT_MS,
            Some("ROW SHARE"),
            |w| {
                before()?;
                for call in calls {
                    if each_in_step {
                        w.begin_step()?;
                        if let Err(e) = w.log_fn_call(call) {
                            let _ = w.end_step(false);
                            if e.code == "store_busy"
                                || w.conn.try_borrow().is_ok_and(|c| c.is_broken())
                            {
                                return Err(e);
                            }
                        } else {
                            w.end_step(true)?;
                        }
                    } else {
                        w.log_fn_call(call)?;
                    }
                }
                Ok(())
            },
        )
        .map(|(out, _)| out)
    }
    fn trial<T>(
        &mut self,
        domain: &str,
        f: impl FnOnce(&mut Self::Write<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        let d = self.check_domain(domain)?;
        self.tx(
            &d,
            &self.set,
            false,
            LOCK_TIMEOUT_MS,
            Some("SHARE ROW EXCLUSIVE"),
            f,
        )
        .map(|(out, _)| out)
    }
    /// A copy of a PostgreSQL schema is `pg_dump`'s, outside the engine:
    /// `unknown_domain` for a domain not configured or not installed, else
    /// `store_failure` (R29).
    fn backup_to(&self, domain: &str, _target: &Path) -> Result<(), Refusal> {
        self.check_domain(domain)?;
        Err(failure())
    }
    fn install_schema(&mut self, bytes: &[u8], install: &Install) -> Result<SchemaPin, Refusal> {
        PgStore::install_schema(self, bytes, install)
    }
    /// Compute a non-breaking schema plan on PostgreSQL (R29); breaking changes fail closed.
    fn plan_schema(&self, bytes: &[u8]) -> Result<Plan, Refusal> {
        PgStore::plan_schema(self, bytes)
    }
    /// Install a non-breaking schema on PostgreSQL in one transaction (R29); breaking changes fail closed.
    fn install_planned(
        &mut self,
        bytes: &[u8],
        install: &Install,
        _backup: Option<&Path>,
    ) -> Result<Planned, Refusal> {
        PgStore::install_planned(self, bytes, install)
    }
}

/// Boxed snapshot metadata for `run_select` / `types_read` translation
/// caching so `PgSnapshot` stays compact inside `ont::backend::BackendSnapshot`
/// (avoiding `clippy::large_enum_variant`).
struct SelectMemo {
    pin: Option<SchemaPin>,
    object_types: BTreeSet<String>,
    cache: RefCell<SelectCache>,
    hot_fields_active: Cell<Option<bool>>,
}

/// A read snapshot of one domain: its own connection inside one
/// `REPEATABLE READ READ ONLY` transaction whose first read is the latest
/// install of the domain, rolled back when dropped (R23).
pub struct PgSnapshot {
    conn: Box<RefCell<PgConn>>,
    domain: String,
    pg_schema: String,
    schema_q: String,
    memo: Box<SelectMemo>,
    select_timeout_ms: u64,
}

impl std::fmt::Debug for PgSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgSnapshot")
            .field("domain", &self.domain)
            .field("pg_schema", &self.pg_schema)
            .finish_non_exhaustive()
    }
}

impl Drop for PgSnapshot {
    fn drop(&mut self) {
        let conn = self.conn.get_mut();
        if !conn.is_broken() {
            let _ = conn.rollback();
        }
    }
}

impl PgSnapshot {
    fn begin(
        config: &PgStoreConfig,
        domain: &PgDomain,
        pin: Option<&SchemaPin>,
        schema: Option<&Schema>,
        object_types: BTreeSet<String>,
    ) -> Result<Self, Refusal> {
        let mut conn = PgConn::connect_checked(
            &config.wire,
            PgConnectionScope::Domain {
                domain: &domain.name,
                pg_schema: &domain.pg_schema,
                schema,
            },
        )
        .map_err(pg)?;
        conn.assert_schema_allowed(&domain.pg_schema).map_err(pg)?;
        let schema_q = quoted(&domain.pg_schema);
        conn.batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .map_err(pg)?;
        let snapshot = Self {
            conn: Box::new(RefCell::new(conn)),
            domain: domain.name.clone(),
            pg_schema: domain.pg_schema.clone(),
            schema_q,
            memo: Box::new(SelectMemo {
                pin: pin.cloned(),
                object_types,
                cache: RefCell::new(SelectCache::default()),
                hot_fields_active: Cell::new(None),
            }),
            select_timeout_ms: config.select_timeout_ms,
        };
        let latest = {
            let mut c = snapshot.conn.try_borrow_mut().map_err(|_| failure())?;
            latest_install(&mut c, &snapshot.schema_q, false).map_err(pg)?
        };
        if !same_pin(latest.as_ref(), pin)? {
            return Err(refusal("store_busy"));
        }
        Ok(snapshot)
    }

    /// Open a per-read savepoint (`ont_read`) inside this snapshot's
    /// transaction so a failed statement does not abort the next read.
    pub fn begin_read(&self) -> Result<(), Refusal> {
        let mut c = self.conn.try_borrow_mut().map_err(|_| failure())?;
        c.savepoint("ont_read").map_err(pg)
    }

    /// Roll back to and release the `ont_read` savepoint after a failed read.
    pub fn rollback_read(&self) -> Result<(), Refusal> {
        let mut c = self.conn.try_borrow_mut().map_err(|_| failure())?;
        if c.is_broken() {
            return Err(failure());
        }
        c.rollback_to_savepoint("ont_read")
            .and_then(|()| c.release_savepoint("ont_read"))
            .map_err(pg)
    }

    /// Release the `ont_read` savepoint after a successful read.
    pub fn release_read(&self) -> Result<(), Refusal> {
        let mut c = self.conn.try_borrow_mut().map_err(|_| failure())?;
        if c.is_broken() {
            return Err(failure());
        }
        c.release_savepoint("ont_read").map_err(pg)
    }

    /// Whether this snapshot's PostgreSQL connection is broken.
    pub fn is_broken(&self) -> bool {
        self.conn
            .try_borrow()
            .map(|c| c.is_broken())
            .unwrap_or(true)
    }

    /// Whether this snapshot's PostgreSQL transaction is in aborted state (`E`).
    pub fn in_aborted_tx(&self) -> bool {
        self.conn
            .try_borrow()
            .map(|c| c.transaction_status() == b'E')
            .unwrap_or(true)
    }

    fn rd(&self) -> Reader<'_> {
        Reader {
            conn: &self.conn,
            domain: &self.domain,
            pg_schema: &self.pg_schema,
            s: &self.schema_q,
            pin: self.memo.pin.as_ref(),
            known_types: KnownTypes::Set(&self.memo.object_types),
            select_cache: &self.memo.cache,
            hot_fields_active: &self.memo.hot_fields_active,
            select_timeout_ms: self.select_timeout_ms,
        }
    }
}

/// One write transaction on one configured domain over the writer's
/// connection (R27); its reads see its own appends.
pub struct PgWrite<'a> {
    conn: &'a RefCell<PgConn>,
    config: &'a PgStoreConfig,
    domain: &'a str,
    pg_schema: &'a str,
    schema_q: String,
    set: &'a SchemaSet,
    schema: &'a Schema,
    pin: &'a SchemaPin,
    select_cache: RefCell<SelectCache>,
    hot_fields_active: Cell<Option<bool>>,
    select_timeout_ms: u64,
    step: bool,
}

impl std::fmt::Debug for PgWrite<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgWrite")
            .field("domain", &self.domain)
            .field("pg_schema", &self.pg_schema)
            .field("pin", self.pin)
            .field("step", &self.step)
            .finish_non_exhaustive()
    }
}

enum KnownTypes<'a> {
    Set(&'a BTreeSet<String>),
    Map(&'a BTreeMap<String, ont_core::schema::ObjectType>),
}
impl KnownTypes<'_> {
    fn contains(&self, name: &str) -> bool {
        match self {
            Self::Set(s) => s.contains(name),
            Self::Map(m) => m.contains_key(name),
        }
    }
}

/// The reads of one connection (a snapshot's or a write's).
struct Reader<'a> {
    conn: &'a RefCell<PgConn>,
    domain: &'a str,
    pg_schema: &'a str,
    s: &'a str,
    pin: Option<&'a SchemaPin>,
    known_types: KnownTypes<'a>,
    select_cache: &'a RefCell<SelectCache>,
    hot_fields_active: &'a Cell<Option<bool>>,
    select_timeout_ms: u64,
}

/// The columns of a history row, with its install's sha256; `{s}` is the schema.
const ROW_SQL: &str = "SELECT h.sequence,h.type,h.key,h.revision,h.source_revision,h.observed_at,h.fresh_until,h.change,h.supersedes,h.coverage,h.fields::text,h.lineage,h.ingested_at,h.schema_version,s.sha256 FROM {s}.history h JOIN {s}.schema_installs s ON s.version=h.schema_version";

/// The history row of `domain` in the 15 columns of `ROW_SQL` from `base` on.
fn history_row(r: &PgRow, base: usize, domain: &str) -> Result<HistoryRow, Refusal> {
    Ok(HistoryRow {
        sequence: int(r, base)?,
        object_type: txt(r, base + 1)?,
        key: txt(r, base + 2)?,
        revision: txt(r, base + 3)?,
        source_revision: txt(r, base + 4)?,
        observed_at: to_u64(int(r, base + 5)?)?,
        fresh_until: to_u64(int(r, base + 6)?)?,
        change: decode_word!(txt(r, base + 7)?)?,
        supersedes: opt(r, base + 8),
        coverage: decode_word!(txt(r, base + 9)?)?,
        changes: decode!(&txt(r, base + 10)?)?,
        lineage: decode!(&txt(r, base + 11)?)?,
        ingested_at: to_u64(int(r, base + 12)?)?,
        schema: SchemaPin {
            domain: domain.to_string(),
            version: to_u64(int(r, base + 13)?)?,
            sha256: txt(r, base + 14)?,
        },
    })
}

/// The head in the columns `fields::text`, `revision`, `sequence`, `scope`
/// and `retracted` from `base` on, decoded as SQLite's; its scope must be
/// of `domain`.
fn head_of(
    r: &PgRow,
    base: usize,
    domain: &str,
    object_type: &str,
    key: &str,
) -> Result<Head, Refusal> {
    let retracted = boolean(r, base + 4)?;
    let fields: BTreeMap<String, Knowledge> = decode!(&txt(r, base)?)?;
    if fields.keys().any(String::is_empty) || (retracted && !fields.is_empty()) {
        return Err(failure());
    }
    Ok(Head {
        object_type: object_type.to_string(),
        key: key.to_string(),
        fields,
        revision: txt(r, base + 1)?,
        sequence: int(r, base + 2)?,
        scope: decode_scope(&txt(r, base + 3)?, domain)?,
        retracted,
    })
}

/// Whether `row` is the history row of `head`: of its object and revision.
fn row_of(head: &Head, row: &HistoryRow) -> bool {
    row.object_type == head.object_type && row.key == head.key && row.revision == head.revision
}

/// One row of `heads_by_keys` (the ordinality, the head, the history row)
/// decoded as `head` then `head_row` would answer.
fn head_with_row(r: &PgRow, domain: &str, object_type: &str, key: &str) -> HeadWithRow {
    let head = head_of(r, 1, domain, object_type, key)?;
    let row = history_row(r, 6, domain)?;
    if !row_of(&head, &row) {
        return Err(failure());
    }
    Ok(Some((head, row)))
}

impl Reader<'_> {
    fn q(&self, sql: &str, params: &[PgParam]) -> Result<PgRows, Refusal> {
        let mut c = self.conn.try_borrow_mut().map_err(|_| failure())?;
        c.assert_schema_allowed(self.pg_schema).map_err(pg)?;
        c.query(sql, params).map_err(pg)
    }

    fn qp(&self, sql: &str, params: &[PgParam]) -> Result<PgRows, Refusal> {
        let mut c = self.conn.try_borrow_mut().map_err(|_| failure())?;
        c.assert_schema_allowed(self.pg_schema).map_err(pg)?;
        c.query_prepared(sql, params).map_err(pg)
    }

    fn history_rows(&self, tail: &str, params: &[PgParam]) -> Result<Vec<HistoryRow>, Refusal> {
        let sql = format!("{} {tail}", ROW_SQL.replace("{s}", self.s));
        let rows = self.qp(&sql, params)?;
        let mut out = Vec::with_capacity(rows.rows.len());
        for r in &rows.rows {
            out.push(history_row(r, 0, self.domain)?);
        }
        Ok(out)
    }

    fn head(&self, object_type: &str, key: &str) -> Result<Option<Head>, Refusal> {
        let rows = self.qp(
            &format!(
                "SELECT fields::text,revision,sequence,scope,retracted FROM {}.heads WHERE type=$1 AND key=$2",
                self.s
            ),
            &[PgParam::text(object_type), PgParam::text(key)],
        )?;
        let Some(r) = rows.rows.first() else {
            return Ok(None);
        };
        head_of(r, 0, self.domain, object_type, key).map(Some)
    }

    /// The heads of `keys` with their history rows in one extended query
    /// (`specs/ont/store-pg.md` R31): when every pair names one installed
    /// object type, `unnest($2::text[]) WITH ORDINALITY` joins its partition
    /// `heads_t_<type>` directly with `hd.type=$1` (avoiding 23-partition
    /// parent planning); otherwise the pairs go as two `text[]` parameters
    /// joined to `heads`. Each row decodes as `head` then `head_row`.
    fn heads_by_keys(&self, keys: &[(&str, &str)]) -> Result<Vec<HeadWithRow>, Refusal> {
        if keys.len() > HEADS_BY_KEYS_MAX {
            return Err(refusal("limit_too_large"));
        }
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let names: Vec<&str> = keys.iter().map(|(_, k)| *k).collect();
        let s = self.s;
        let single_type = keys.first().map(|(t, _)| *t).filter(|t| {
            valid_name(t)
                && self.known_types.contains(t)
                && keys.iter().all(|(other, _)| other == t)
        });
        let rows = if let Some(object_type) = single_type {
            let part = quoted(&pg_ident(&format!("heads_t_{object_type}")));
            self.qp(
                &format!(
                    "SELECT k.i,hd.fields::text,hd.revision,hd.sequence,hd.scope,hd.retracted,\
                     h.sequence,h.type,h.key,h.revision,h.source_revision,h.observed_at,h.fresh_until,\
                     h.change,h.supersedes,h.coverage,h.fields::text,h.lineage,h.ingested_at,\
                     h.schema_version,si.sha256 \
                     FROM unnest($2::text[]) WITH ORDINALITY AS k(ky,i) \
                     JOIN {s}.{part} hd ON hd.type=$1 AND hd.key=k.ky \
                     LEFT JOIN {s}.history h ON h.sequence=hd.sequence \
                     LEFT JOIN {s}.schema_installs si ON si.version=h.schema_version"
                ),
                &[PgParam::text(object_type), PgParam::text_array(&names)],
            )?
        } else {
            let types: Vec<&str> = keys.iter().map(|(t, _)| *t).collect();
            self.qp(
                &format!(
                    "SELECT k.i,hd.fields::text,hd.revision,hd.sequence,hd.scope,hd.retracted,\
                     h.sequence,h.type,h.key,h.revision,h.source_revision,h.observed_at,h.fresh_until,\
                     h.change,h.supersedes,h.coverage,h.fields::text,h.lineage,h.ingested_at,\
                     h.schema_version,si.sha256 \
                     FROM unnest($1::text[],$2::text[]) WITH ORDINALITY AS k(t,ky,i) \
                     JOIN {s}.heads hd ON hd.type=k.t AND hd.key=k.ky \
                     LEFT JOIN {s}.history h ON h.sequence=hd.sequence \
                     LEFT JOIN {s}.schema_installs si ON si.version=h.schema_version"
                ),
                &[PgParam::text_array(&types), PgParam::text_array(&names)],
            )?
        };
        let mut slots: Vec<Option<HeadWithRow>> = (0..keys.len()).map(|_| None).collect();
        for r in &rows.rows {
            let at = int(r, 0)
                .ok()
                .and_then(|i| usize::try_from(i).ok())
                .and_then(|i| i.checked_sub(1));
            let Some((slot, (object_type, key))) =
                at.and_then(|i| Some((slots.get_mut(i)?, keys.get(i)?)))
            else {
                return Err(failure());
            };
            // A second row for one pair cannot be (`heads` and `history` keys).
            *slot = Some(match slot {
                Some(_) => Err(failure()),
                None => head_with_row(r, self.domain, object_type, key),
            });
        }
        Ok(slots
            .into_iter()
            .map(|slot| slot.unwrap_or(Ok(None)))
            .collect())
    }

    fn history(&self, object_type: &str, key: &str) -> Result<Vec<HistoryRow>, Refusal> {
        let rows = self.history_rows(
            "WHERE h.type=$1 AND h.key=$2 ORDER BY h.sequence",
            &[PgParam::text(object_type), PgParam::text(key)],
        )?;
        if fold(&rows).iter().any(|o| o.validate().is_err()) {
            return Err(failure());
        }
        Ok(rows)
    }

    fn head_row(&self, head: &Head) -> Result<HistoryRow, Refusal> {
        let mut rows = self.history_rows(
            "WHERE h.sequence=$1 ORDER BY h.sequence",
            &[PgParam::int8(head.sequence)],
        )?;
        match rows.pop() {
            Some(row) if rows.is_empty() && row_of(head, &row) => Ok(row),
            _ => Err(failure()),
        }
    }

    fn head_access(&self, object_type: &str, key: &str) -> Result<Option<HeadAccess>, Refusal> {
        let rows = self.qp(
            &format!(
                "SELECT scope,retracted FROM {}.heads WHERE type=$1 AND key=$2",
                self.s
            ),
            &[PgParam::text(object_type), PgParam::text(key)],
        )?;
        let Some(r) = rows.rows.first() else {
            return Ok(None);
        };
        Ok(Some(HeadAccess {
            key: key.to_string(),
            scope: decode_scope(&txt(r, 0)?, self.domain)?,
            retracted: boolean(r, 1)?,
        }))
    }

    fn scan_heads(
        &self,
        object_type: &str,
        after_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<HeadAccess>, Refusal> {
        let s = self.s;
        let table = if valid_name(object_type) && self.known_types.contains(object_type) {
            format!(
                "{s}.{}",
                quoted(&pg_ident(&format!("heads_t_{object_type}")))
            )
        } else {
            format!("{s}.heads")
        };
        let rows = match after_key {
            Some(after) => self.qp(
                &format!("SELECT key,scope,retracted FROM {table} WHERE type=$1 AND key>$2 ORDER BY key LIMIT $3"),
                &[
                    PgParam::text(object_type),
                    PgParam::text(after),
                    PgParam::int8(limit_i64(limit)),
                ],
            )?,
            None => self.qp(
                &format!("SELECT key,scope,retracted FROM {table} WHERE type=$1 ORDER BY key LIMIT $2"),
                &[PgParam::text(object_type), PgParam::int8(limit_i64(limit))],
            )?,
        };
        rows.rows
            .iter()
            .map(|r| {
                Ok(HeadAccess {
                    key: txt(r, 0)?,
                    scope: decode_scope(&txt(r, 1)?, self.domain)?,
                    retracted: boolean(r, 2)?,
                })
            })
            .collect()
    }

    fn live_keys(&self, object_type: &str, limit: usize) -> Result<Vec<String>, Refusal> {
        let rows = self.qp(
            &format!(
                "SELECT key FROM {}.heads WHERE type=$1 AND NOT retracted ORDER BY key LIMIT $2",
                self.s
            ),
            &[PgParam::text(object_type), PgParam::int8(limit_i64(limit))],
        )?;
        rows.rows.iter().map(|r| txt(r, 0)).collect()
    }

    fn object_view_page(
        &self,
        object_type: &str,
        after_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ObjectViewRow>, Refusal> {
        if !valid_name(object_type) || !self.known_types.contains(object_type) {
            return Err(failure());
        }
        let s = self.s;
        let part = quoted(&pg_ident(&format!("heads_t_{object_type}")));
        let head = format!(
            "SELECT hd.key, hd.scope, hd.fields::text, hi.coverage, hi.fresh_until, hi.schema_version, si.sha256 \
             FROM {s}.{part} hd \
             JOIN {s}.history hi ON hi.sequence=hd.sequence \
             JOIN {s}.schema_installs si ON si.version=hi.schema_version \
             WHERE hd.type=$1 AND NOT hd.retracted"
        );
        let rows = match after_key {
            Some(after) => self.qp(
                &format!("{head} AND hd.key > $2 ORDER BY hd.key LIMIT $3"),
                &[
                    PgParam::text(object_type),
                    PgParam::text(after),
                    PgParam::int8(limit_i64(limit)),
                ],
            )?,
            None => self.qp(
                &format!("{head} ORDER BY hd.key LIMIT $2"),
                &[PgParam::text(object_type), PgParam::int8(limit_i64(limit))],
            )?,
        };
        rows.rows
            .iter()
            .map(|r| {
                Ok(ObjectViewRow {
                    key: txt(r, 0)?,
                    scope: decode_scope(&txt(r, 1)?, self.domain)?,
                    fields: decode!(&txt(r, 2)?)?,
                    coverage: decode_word!(txt(r, 3)?)?,
                    fresh_until: to_u64(int(r, 4)?)?,
                    schema: SchemaPin {
                        domain: self.domain.to_string(),
                        version: to_u64(int(r, 5)?)?,
                        sha256: txt(r, 6)?,
                    },
                })
            })
            .collect()
    }

    fn is_hot_fields_active(&self) -> Result<bool, Refusal> {
        if let Some(active) = self.hot_fields_active.get() {
            return Ok(active);
        }
        let rows = self.q(
            "SELECT pg_catalog.obj_description(n.oid, 'pg_namespace') \
             FROM pg_catalog.pg_namespace n WHERE n.nspname = $1",
            &[PgParam::text(self.pg_schema)],
        )?;
        let active = rows
            .rows
            .first()
            .and_then(|r| r.get(0))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(DdlState::parse_comment)
            .is_some_and(|st| st.phase == "active");
        self.hot_fields_active.set(Some(active));
        Ok(active)
    }

    fn object_view_projected_page(
        &self,
        object_type: &str,
        after_key: Option<&str>,
        limit: usize,
        props: &[&str],
        pushdown: Option<&CandidatePushdown>,
    ) -> Result<Option<Vec<ObjectViewRow>>, Refusal> {
        if !valid_name(object_type) || !self.known_types.contains(object_type) {
            return Err(failure());
        }
        if props.is_empty() || props.len() > 16 {
            return Ok(None);
        }
        let s = self.s;
        let part = quoted(&pg_ident(&format!("heads_t_{object_type}")));
        let mut params =
            Vec::with_capacity(props.len() + 4 + pushdown.map_or(0, |pd| pd.terms.len()));
        params.push(PgParam::text(object_type));
        let mut projections = String::new();
        for p in props {
            params.push(PgParam::text(*p));
            projections.push_str(&format!(", (hd.fields -> ${})::text", params.len()));
        }
        let mut head = format!(
            "SELECT hd.key, hd.scope, hi.coverage, hi.fresh_until, hi.schema_version, si.sha256{projections} \
             FROM {s}.{part} hd \
             JOIN {s}.history hi ON hi.sequence=hd.sequence \
             JOIN {s}.schema_installs si ON si.version=hi.schema_version \
             WHERE hd.type=$1 AND NOT hd.retracted"
        );
        if let Some(pd) = pushdown {
            if pd.terms.is_empty() || pd.terms.len() > 4 {
                return Err(failure());
            }
            let is_hot = self.is_hot_fields_active()?;
            params.push(PgParam::int8(to_i64(pd.now_unix)?));
            let now_idx = params.len();
            head.push_str(&format!(
                " AND (hi.coverage <> 'complete' OR hi.fresh_until <= ${now_idx} OR ("
            ));
            for (i, term) in pd.terms.iter().enumerate() {
                if i > 0 {
                    head.push_str(" AND ");
                }
                let expr = pushdown_expr("hd.", &term.property, term.form, is_hot)?;
                let ty_expr = value_type_expr("hd.", &term.property, is_hot)?;
                params.push(PgParam::text_array(&term.values));
                let values_idx = params.len();
                let cast = match term.form {
                    PushdownForm::Ref | PushdownForm::Text => "",
                    PushdownForm::Integer => "::bigint[]",
                    PushdownForm::Boolean => "::integer[]",
                };
                // A head of an earlier schema version can hold another type, and
                // PostgreSQL does not evaluate OR arms in a fixed order: only the
                // CASE keeps the cast away from such a value.
                head.push_str(&format!(
                    "({ty_expr} IS DISTINCT FROM '{}' OR CASE WHEN {ty_expr} = '{}' THEN ({expr}) = ANY(${values_idx}::text[]{cast}) END)",
                    term.json_type.as_str(),
                    term.json_type.as_str(),
                ));
            }
            head.push_str("))");
        }
        let sql = match after_key {
            Some(after) => {
                params.push(PgParam::text(after));
                let after_idx = params.len();
                params.push(PgParam::int8(limit_i64(limit)));
                let lim_idx = params.len();
                format!("{head} AND hd.key > ${after_idx} ORDER BY hd.key LIMIT ${lim_idx}")
            }
            None => {
                params.push(PgParam::int8(limit_i64(limit)));
                let lim_idx = params.len();
                format!("{head} ORDER BY hd.key LIMIT ${lim_idx}")
            }
        };
        let rows = self.qp(&sql, &params)?;
        let mut out = Vec::with_capacity(rows.rows.len());
        for r in &rows.rows {
            if r.0.len() != 6 + props.len() {
                return Err(failure());
            }
            let mut fields = BTreeMap::new();
            for (idx, p) in props.iter().enumerate() {
                if let Some(raw) = r.get(6 + idx) {
                    let k: Knowledge = decode!(raw)?;
                    fields.insert((*p).to_string(), k);
                }
            }
            out.push(ObjectViewRow {
                key: txt(r, 0)?,
                scope: decode_scope(&txt(r, 1)?, self.domain)?,
                fields,
                coverage: decode_word!(txt(r, 2)?)?,
                fresh_until: to_u64(int(r, 3)?)?,
                schema: SchemaPin {
                    domain: self.domain.to_string(),
                    version: to_u64(int(r, 4)?)?,
                    sha256: txt(r, 5)?,
                },
            });
        }
        Ok(Some(out))
    }

    fn latest_install_provenance(&self) -> Result<InstallProvenance, Refusal> {
        let rows = self.q(
            &format!(
                "SELECT source_repository,source_commit,source_path FROM {}.schema_installs ORDER BY version DESC LIMIT 1",
                self.s
            ),
            &[],
        )?;
        let r = rows.rows.first().ok_or_else(failure)?;
        Ok(InstallProvenance {
            source_repository: opt(r, 0),
            source_commit: opt(r, 1),
            source_path: opt(r, 2),
        })
    }

    fn history_page(
        &self,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<HistoryRow>, Refusal> {
        let limit = PgParam::int8(limit_i64(limit));
        match before_seq {
            Some(seq) => self.history_rows(
                "WHERE h.sequence < $1 ORDER BY h.sequence DESC LIMIT $2",
                &[PgParam::int8(seq), limit],
            ),
            None => self.history_rows("ORDER BY h.sequence DESC LIMIT $1", &[limit]),
        }
    }

    fn action_log_page(
        &self,
        query: &ActionLogQuery,
        limit: usize,
    ) -> Result<Vec<AppliedAction>, Refusal> {
        let s = self.s;
        let mut sql = format!(
            "SELECT seq,action_id,action_type,domain,schema_domain,schema_version,actor,submitted_at,parameters,basis,edits,outcome,functions \
             FROM {s}.action_log WHERE "
        );
        let mut args = Vec::new();
        match query.outcome.as_deref() {
            None | Some("applied") => sql.push_str("outcome='applied'"),
            Some(outcome) => {
                args.push(PgParam::text(outcome.to_string()));
                sql.push_str(&format!("outcome = ${}", args.len()));
            }
        }
        if let Some(bound) = query.before_seq {
            args.push(PgParam::int8(bound));
            let op = if query.inclusive { "<=" } else { "<" };
            sql.push_str(&format!(" AND seq {op} ${}", args.len()));
        }
        if let Some(action_id) = &query.action_id {
            args.push(PgParam::text(action_id.clone()));
            sql.push_str(&format!(" AND action_id = ${}", args.len()));
        }
        if let Some(action_type) = &query.action_type {
            args.push(PgParam::text(action_type.clone()));
            sql.push_str(&format!(" AND action_type = ${}", args.len()));
        }
        if let Some(since) = query.since {
            let Ok(since_i64) = i64::try_from(since) else {
                return Ok(Vec::new());
            };
            args.push(PgParam::int8(since_i64));
            sql.push_str(&format!(" AND submitted_at >= ${}", args.len()));
        }
        if let Some(until) = query.until
            && let Ok(until_i64) = i64::try_from(until)
        {
            args.push(PgParam::int8(until_i64));
            sql.push_str(&format!(" AND submitted_at < ${}", args.len()));
        }
        if let Some(intent_key) = &query.param_intent_key {
            args.push(PgParam::text(intent_key.clone()));
            sql.push_str(&format!(
                " AND ((parameters::jsonb -> 'intent') ->> 'native_key') = ${} \
                 AND jsonb_typeof((parameters::jsonb -> 'intent') -> 'native_key') = 'string'",
                args.len()
            ));
        }
        if let Some((object_type, key)) = &query.object {
            args.push(PgParam::text(object_type.clone()));
            args.push(PgParam::text(key.clone()));
            sql.push_str(&format!(
                " AND seq IN (SELECT e.action_seq FROM {s}.action_edits e JOIN {s}.history h ON h.sequence = e.history_sequence WHERE h.type = ${} AND h.key = ${})",
                args.len() - 1,
                args.len()
            ));
        }
        args.push(PgParam::int8(limit_i64(limit)));
        sql.push_str(&format!(" ORDER BY seq DESC LIMIT ${}", args.len()));
        let rows = self.q(&sql, &args)?;
        rows.rows
            .iter()
            .map(|r| {
                Ok(AppliedAction {
                    seq: int(r, 0)?,
                    action_id: opt(r, 1).unwrap_or_default(),
                    action_type: txt(r, 2)?,
                    domain: txt(r, 3)?,
                    schema_domain: txt(r, 4)?,
                    schema_version: to_u64(int(r, 5)?)?,
                    actor: decode!(&txt(r, 6)?)?,
                    submitted_at: to_u64(int(r, 7)?)?,
                    parameters: decode!(&txt(r, 8)?)?,
                    basis: decode!(&txt(r, 9)?)?,
                    edits: decode!(&txt(r, 10)?)?,
                    outcome: txt(r, 11)?,
                    functions: decode!(&txt(r, 12)?)?,
                })
            })
            .collect()
    }

    fn refused_actions_page(
        &self,
        query: &RefusedActionsQuery,
        limit: usize,
    ) -> Result<Vec<RefusedAction>, Refusal> {
        let mut sql = format!(
            "SELECT seq,action_type,domain,schema_version,actor,submitted_at,parameters,basis,code,failed,request_id \
             FROM {}.action_log WHERE outcome='refused'",
            self.s
        );
        let mut args = Vec::new();
        if let Some(bound) = query.before_seq {
            args.push(PgParam::int8(bound));
            let op = if query.inclusive { "<=" } else { "<" };
            sql.push_str(&format!(" AND seq {op} ${}", args.len()));
        }
        if query.require_request_id {
            sql.push_str(" AND request_id IS NOT NULL");
        }
        if let Some(action_type) = &query.action_type {
            args.push(PgParam::text(action_type.clone()));
            sql.push_str(&format!(" AND action_type = ${}", args.len()));
        }
        if let Some(since) = query.since {
            let Ok(since_i64) = i64::try_from(since) else {
                return Ok(Vec::new());
            };
            args.push(PgParam::int8(since_i64));
            sql.push_str(&format!(" AND submitted_at >= ${}", args.len()));
        }
        if let Some(until) = query.until
            && let Ok(until_i64) = i64::try_from(until)
        {
            args.push(PgParam::int8(until_i64));
            sql.push_str(&format!(" AND submitted_at < ${}", args.len()));
        }
        if let Some(intent_key) = &query.param_intent_key {
            args.push(PgParam::text(intent_key.clone()));
            sql.push_str(&format!(
                " AND ((parameters::jsonb -> 'intent') ->> 'native_key') = ${} \
                 AND jsonb_typeof((parameters::jsonb -> 'intent') -> 'native_key') = 'string'",
                args.len()
            ));
        }
        args.push(PgParam::int8(limit_i64(limit)));
        sql.push_str(&format!(" ORDER BY seq DESC LIMIT ${}", args.len()));
        let rows = self.q(&sql, &args)?;
        rows.rows
            .iter()
            .map(|r| {
                Ok(RefusedAction {
                    seq: int(r, 0)?,
                    action_type: txt(r, 1)?,
                    domain: txt(r, 2)?,
                    schema_version: to_u64(int(r, 3)?)?,
                    actor: decode!(&txt(r, 4)?)?,
                    submitted_at: to_u64(int(r, 5)?)?,
                    parameters: decode!(&txt(r, 6)?)?,
                    basis: decode!(&txt(r, 7)?)?,
                    code: opt(r, 8),
                    failed: opt(r, 9).as_deref().map(|v| decode!(v)).transpose()?,
                    request_id: opt(r, 10),
                })
            })
            .collect()
    }

    fn translated_select(
        &self,
        schema: &Schema,
        def: &FunctionDef,
    ) -> Result<(TranslatedSql, BTreeSet<String>), SelectRefusal> {
        let order: Vec<String> = def.parameters.keys().cloned().collect();
        let Some(pin) = self
            .pin
            .filter(|p| p.domain == schema.domain && p.version == schema.version)
        else {
            return translate_select_views(schema, self.pg_schema, &def.sql, &order);
        };
        let key = SelectCacheKey {
            schema_sha256: pin.sha256.clone(),
            schema_version: pin.version,
            pg_schema: self.pg_schema.to_string(),
            sql: def.sql.clone(),
            param_order: order,
        };
        if let Ok(mut cache) = self.select_cache.try_borrow_mut()
            && let Some(hit) = cache.get(&key)
        {
            return Ok(hit);
        }
        let result = translate_select_views(schema, self.pg_schema, &def.sql, &key.param_order)?;
        if let Ok(mut cache) = self.select_cache.try_borrow_mut() {
            cache.insert(key, result.0.clone(), result.1.clone());
        }
        Ok(result)
    }

    fn types_read(
        &self,
        schema: &Schema,
        def: &FunctionDef,
    ) -> Result<BTreeSet<String>, SelectRefusal> {
        let (_, views) = self.translated_select(schema, def)?;
        Ok(types_of_views(schema, &views))
    }

    fn run_select(
        &self,
        schema: &Schema,
        def: &FunctionDef,
        args: &BTreeMap<String, Value>,
        now: u64,
    ) -> Result<SelectRows, SelectRefusal> {
        let (t, _) = self.translated_select(schema, def)?;
        let params = t
            .params
            .iter()
            .map(|name| select_param(schema, def, name, args, now))
            .collect::<Result<Vec<_>, _>>()?;
        let mut c = self
            .conn
            .try_borrow_mut()
            .map_err(|_| SelectRefusal::Step("connection is busy".into()))?;
        c.assert_schema_allowed(self.pg_schema)
            .map_err(|e| SelectRefusal::Step(cut(&e.message)))?;
        bounded_select(&mut c, &t.sql, &params, self.select_timeout_ms)
    }

    fn action_count(&self) -> Result<usize, Refusal> {
        let rows = self.q(
            &format!(
                "SELECT COUNT(*) FROM {}.action_log WHERE outcome='applied'",
                self.s
            ),
            &[],
        )?;
        let n = rows.rows.first().map(|r| int(r, 0)).ok_or_else(failure)??;
        usize::try_from(n).map_err(|_| failure())
    }

    fn find_action(&self, action_id: &str) -> Result<Option<LoggedAction>, Refusal> {
        let rows = self.q(
            &format!(
                "SELECT seq,domain,action_id,action_type,schema_version,actor,submitted_at,parameters,basis,edits,request_id FROM {}.action_log WHERE action_id=$1",
                self.s
            ),
            &[PgParam::text(action_id)],
        )?;
        let Some(r) = rows.rows.first() else {
            return Ok(None);
        };
        Ok(Some(LoggedAction {
            seq: int(r, 0)?,
            domain: txt(r, 1)?,
            action_id: txt(r, 2)?,
            action_type: txt(r, 3)?,
            schema_version: to_u64(int(r, 4)?)?,
            actor: decode!(&txt(r, 5)?)?,
            submitted_at: to_u64(int(r, 6)?)?,
            parameters: decode!(&txt(r, 7)?)?,
            basis: decode!(&txt(r, 8)?)?,
            edits: decode!(&txt(r, 9)?)?,
            request_id: opt(r, 10),
        }))
    }

    fn last_applied_seq(&self) -> Result<Option<u64>, Refusal> {
        let rows = self.q(
            &format!(
                "SELECT MAX(seq) FROM {}.action_log WHERE outcome='applied'",
                self.s
            ),
            &[],
        )?;
        let r = rows.rows.first().ok_or_else(failure)?;
        opt_int(r, 0)?.map(to_u64).transpose()
    }
}

/// The object types the views read: `object_<T>` is T, `link_<L>` the `from` of L.
fn types_of_views(schema: &Schema, views: &BTreeSet<String>) -> BTreeSet<String> {
    let mut types = BTreeSet::new();
    for view in views {
        if let Some(t) = view.strip_prefix("object_")
            && schema.object_types.contains_key(t)
        {
            types.insert(t.to_string());
        } else if let Some(l) = view.strip_prefix("link_")
            && let Some(link) = schema.link_types.get(l)
        {
            types.insert(link.from.clone());
        }
    }
    types
}

/// The type OID of a NULL of a declared parameter: `int8` for an integer,
/// timestamp or boolean base, `float8` for a decimal base, else `text`.
fn null_oid(schema: &Schema, ty: &PropertyType) -> u32 {
    let base = match ty {
        PropertyType::Scalar(s) => Some(*s),
        PropertyType::ValueType(v) => schema.value_types.get(&v.value_type).map(|d| d.base),
        _ => None,
    };
    match base {
        Some(ScalarType::Integer | ScalarType::Timestamp | ScalarType::Boolean) => OID_INT8,
        Some(ScalarType::Decimal) => OID_FLOAT8,
        _ => OID_TEXT,
    }
}

/// The parameter `$k` of a SELECT (R25): `now` is the time; a declared
/// parameter's value is bound as SQLite binds it (a string as `text`, an
/// integer or a boolean as `int8`, another number as `float8`, an array or
/// object as its JSON text), and NULL with the type of its declaration.
fn select_param(
    schema: &Schema,
    def: &FunctionDef,
    name: &str,
    args: &BTreeMap<String, Value>,
    now: u64,
) -> Result<PgParam, SelectRefusal> {
    if name == "now" {
        return i64::try_from(now)
            .map(PgParam::int8)
            .map_err(|_| SelectRefusal::Prepare("value_out_of_range".into()));
    }
    let Some(declared) = def.parameters.get(name) else {
        return Err(SelectRefusal::Prepare(cut(&format!(
            "parameter :{name} is not declared"
        ))));
    };
    Ok(match args.get(name) {
        None | Some(Value::Null) => PgParam::null(null_oid(schema, &declared.ty)),
        Some(Value::String(s)) => PgParam::text(s.clone()),
        Some(Value::Bool(b)) => PgParam::int8(i64::from(*b)),
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => match n.as_i64() {
            Some(i) => PgParam::int8(i),
            None => return Err(SelectRefusal::Prepare("value_out_of_range".into())),
        },
        Some(Value::Number(n)) => PgParam::float8(n.as_f64().unwrap_or(f64::NAN)),
        Some(v @ (Value::Array(_) | Value::Object(_))) => PgParam::text(v.to_string()),
    })
}

/// One SELECT under H7 (R25, R26): inside `SAVEPOINT ont_select`,
/// `SET LOCAL statement_timeout` and `SET LOCAL jit = off` (PostgreSQL 17's
/// LLVM JIT triggers falsely on `jsonb_array_elements` SRF cost estimates,
/// adding ~300-400 ms of compile time to fast OLTP queries), then the text
/// executed for at most `MAX_SELECT_ROWS + 1` rows; the savepoint is rolled
/// back to and released on every return, so both settings end with it and a
/// failure leaves the transaction usable. SQLSTATE 57014 is `StepBound`, a row
/// past `MAX_SELECT_ROWS` `RowBound`, an error of class 42 `Prepare`, any
/// other `Step`.
pub fn bounded_select(
    conn: &mut PgConn,
    sql: &str,
    params: &[PgParam],
    timeout_ms: u64,
) -> Result<SelectRows, SelectRefusal> {
    let step = |e: PgError| SelectRefusal::Step(cut(&e.message));
    conn.savepoint(SELECT_SAVEPOINT).map_err(step)?;
    let max = u32::try_from(MAX_SELECT_ROWS + 1).unwrap_or(u32::MAX);
    let answer = conn
        .batch_execute(&format!(
            "SET LOCAL statement_timeout = {timeout_ms}; SET LOCAL jit = off"
        ))
        .and_then(|()| conn.query_bounded_prepared(sql, params, max));
    let restored = conn
        .rollback_to_savepoint(SELECT_SAVEPOINT)
        .and_then(|()| conn.release_savepoint(SELECT_SAVEPOINT));
    let (rows, suspended) = match answer {
        Ok(r) => r,
        Err(e) => {
            return Err(match e.sqlstate.as_deref() {
                Some("57014") => SelectRefusal::StepBound,
                Some(s) if s.starts_with("42") => SelectRefusal::Prepare(cut(&e.message)),
                _ => SelectRefusal::Step(cut(&e.message)),
            });
        }
    };
    restored.map_err(step)?;
    if suspended || rows.rows.len() > MAX_SELECT_ROWS {
        return Err(SelectRefusal::RowBound);
    }
    let columns: Vec<String> = rows.columns.iter().map(|c| c.name.clone()).collect();
    let oids: Vec<u32> = rows.columns.iter().map(|c| c.type_oid).collect();
    let rows = rows
        .rows
        .iter()
        .map(|r| {
            oids.iter()
                .enumerate()
                .map(|(i, oid)| cell(*oid, r.get(i)))
                .collect()
        })
        .collect();
    Ok(SelectRows { columns, rows })
}

/// A JSON value with every object's members in byte order, compact.
pub fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut members: Vec<(&String, &Value)> = map.iter().collect();
            members.sort_by(|a, b| a.0.cmp(b.0));
            let inner: Vec<String> = members
                .iter()
                .map(|(k, v)| format!("{}:{}", Value::String((*k).clone()), canonical_json(v)))
                .collect();
            format!("{{{}}}", inner.join(","))
        }
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", inner.join(","))
        }
        other => other.to_string(),
    }
}

/// The cell of a text value of a column type (R25), as SQLite answers it:
/// `bool` 0 or 1, the integer types `Integer`, `float4`/`float8` `Real`,
/// `numeric` `Integer` when whole and in range else `Real`, `bytea`
/// `Blob`, `json`/`jsonb` its compact text, anything else `Text`.
pub fn cell(oid: u32, value: Option<&str>) -> SqlCell {
    let Some(v) = value else {
        return SqlCell::Null;
    };
    let text = || SqlCell::Text(v.to_string());
    match oid {
        OID_BOOL => SqlCell::Integer(i64::from(v == "t")),
        OID_INT2 | OID_INT4 | OID_INT8 | OID_OID => {
            v.parse().map_or_else(|_| text(), SqlCell::Integer)
        }
        OID_FLOAT4 | OID_FLOAT8 => v.parse().map_or_else(|_| text(), SqlCell::Real),
        OID_NUMERIC => match v.parse::<i64>() {
            Ok(i) => SqlCell::Integer(i),
            Err(_) => v.parse().map_or_else(|_| text(), SqlCell::Real),
        },
        OID_BYTEA => SqlCell::Blob,
        OID_JSON | OID_JSONB => serde_json::from_str::<Value>(v)
            .map_or_else(|_| text(), |j| SqlCell::Text(canonical_json(&j))),
        _ => text(),
    }
}

/// The methods of `DomainRead`, each the same read of [`Reader`].
macro_rules! domain_read_methods {
    () => {
        fn head(&self, object_type: &str, key: &str) -> Result<Option<Head>, Refusal> {
            self.rd().head(object_type, key)
        }
        fn history(&self, object_type: &str, key: &str) -> Result<Vec<HistoryRow>, Refusal> {
            self.rd().history(object_type, key)
        }
        fn head_row(&self, head: &Head) -> Result<HistoryRow, Refusal> {
            self.rd().head_row(head)
        }
        fn heads_by_keys(&self, keys: &[(&str, &str)]) -> Result<Vec<HeadWithRow>, Refusal> {
            self.rd().heads_by_keys(keys)
        }
        fn head_access(&self, object_type: &str, key: &str) -> Result<Option<HeadAccess>, Refusal> {
            self.rd().head_access(object_type, key)
        }
        fn scan_heads(
            &self,
            object_type: &str,
            after_key: Option<&str>,
            limit: usize,
        ) -> Result<Vec<HeadAccess>, Refusal> {
            self.rd().scan_heads(object_type, after_key, limit)
        }
        fn live_keys(&self, object_type: &str, limit: usize) -> Result<Vec<String>, Refusal> {
            self.rd().live_keys(object_type, limit)
        }
        fn object_view_page(
            &self,
            object_type: &str,
            after_key: Option<&str>,
            limit: usize,
        ) -> Result<Vec<ObjectViewRow>, Refusal> {
            self.rd().object_view_page(object_type, after_key, limit)
        }
        fn object_view_projected_page(
            &self,
            object_type: &str,
            after_key: Option<&str>,
            limit: usize,
            props: &[&str],
            pushdown: Option<&CandidatePushdown>,
        ) -> Result<Option<Vec<ObjectViewRow>>, Refusal> {
            self.rd()
                .object_view_projected_page(object_type, after_key, limit, props, pushdown)
        }
        fn latest_install_provenance(&self) -> Result<InstallProvenance, Refusal> {
            self.rd().latest_install_provenance()
        }
        fn history_page(
            &self,
            before_seq: Option<i64>,
            limit: usize,
        ) -> Result<Vec<HistoryRow>, Refusal> {
            self.rd().history_page(before_seq, limit)
        }
        fn action_log_page(
            &self,
            query: &ActionLogQuery,
            limit: usize,
        ) -> Result<Vec<AppliedAction>, Refusal> {
            self.rd().action_log_page(query, limit)
        }
        fn refused_actions_page(
            &self,
            query: &RefusedActionsQuery,
            limit: usize,
        ) -> Result<Vec<RefusedAction>, Refusal> {
            self.rd().refused_actions_page(query, limit)
        }
        fn types_read(
            &self,
            schema: &Schema,
            def: &FunctionDef,
        ) -> Result<BTreeSet<String>, SelectRefusal> {
            self.rd().types_read(schema, def)
        }
        fn run_select(
            &self,
            schema: &Schema,
            def: &FunctionDef,
            args: &BTreeMap<String, Value>,
            now: u64,
        ) -> Result<SelectRows, SelectRefusal> {
            self.rd().run_select(schema, def, args, now)
        }
        fn action_count(&self) -> Result<usize, Refusal> {
            self.rd().action_count()
        }
        fn find_action(&self, action_id: &str) -> Result<Option<LoggedAction>, Refusal> {
            self.rd().find_action(action_id)
        }
        fn last_applied_seq(&self) -> Result<Option<u64>, Refusal> {
            self.rd().last_applied_seq()
        }
    };
}
impl DomainRead for PgSnapshot {
    domain_read_methods!();
}
impl DomainRead for PgWrite<'_> {
    domain_read_methods!();
}

fn check_ref_namespaces(
    set: &SchemaSet,
    ty: &PropertyType,
    value: &Value,
    pointer: &str,
) -> Result<(), Refusal> {
    match ty {
        PropertyType::Ref(r) => {
            let id: Id = serde_json::from_value(value.clone())
                .map_err(|_| violation(codes::WRONG_VALUE_TYPE, pointer))?;
            let Some(target) = set
                .schema_of(&r.target)
                .or_else(|| set.schema_of_interface(&r.target))
            else {
                return Ok(());
            };
            if id.namespace != target.namespace {
                return Err(violation(codes::REF_NAMESPACE_MISMATCH, pointer));
            }
            Ok(())
        }
        PropertyType::Array(a) => {
            if let Value::Array(items) = value {
                for item in items {
                    check_ref_namespaces(set, &a.array, item, pointer)?;
                }
            }
            Ok(())
        }
        PropertyType::Struct(s) => {
            if let Value::Object(map) = value {
                for (name, ty) in &s.struct_ {
                    if let Some(v) = map.get(name) {
                        check_ref_namespaces(set, ty, v, pointer)?;
                    }
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// The change of `next` against `previous`: a new or different property is
/// a member with its knowledge, one removed is the member `null`.
fn changes(
    previous: &BTreeMap<String, Knowledge>,
    next: &BTreeMap<String, Knowledge>,
) -> BTreeMap<String, Option<Knowledge>> {
    let mut out: BTreeMap<String, Option<Knowledge>> = next
        .iter()
        .filter(|(name, k)| previous.get(*name) != Some(*k))
        .map(|(name, k)| (name.clone(), Some(k.clone())))
        .collect();
    for name in previous.keys() {
        if !next.contains_key(name) {
            out.insert(name.clone(), None);
        }
    }
    out
}

impl<'a> PgWrite<'a> {
    fn new(
        conn: &'a RefCell<PgConn>,
        config: &'a PgStoreConfig,
        domain: &'a PgDomain,
        set: &'a SchemaSet,
    ) -> Result<Self, Refusal> {
        let schema = set.schema(&domain.name).ok_or_else(failure)?;
        let pin = set.pin(&domain.name).ok_or_else(failure)?;
        Ok(Self {
            conn,
            config,
            domain: &domain.name,
            pg_schema: &domain.pg_schema,
            schema_q: quoted(&domain.pg_schema),
            set,
            schema,
            pin,
            select_cache: RefCell::new(SelectCache::default()),
            hot_fields_active: Cell::new(None),
            select_timeout_ms: config.select_timeout_ms,
            step: false,
        })
    }

    fn rd(&self) -> Reader<'_> {
        Reader {
            conn: self.conn,
            domain: self.domain,
            pg_schema: self.pg_schema,
            s: &self.schema_q,
            pin: Some(self.pin),
            known_types: KnownTypes::Map(&self.schema.object_types),
            select_cache: &self.select_cache,
            hot_fields_active: &self.hot_fields_active,
            select_timeout_ms: self.select_timeout_ms,
        }
    }

    fn q(&self, sql: &str, params: &[PgParam]) -> Result<PgRows, Refusal> {
        self.rd().q(sql, params)
    }

    fn qp(&self, sql: &str, params: &[PgParam]) -> Result<PgRows, Refusal> {
        self.rd().qp(sql, params)
    }

    fn exists(&self, sql: &str, params: &[PgParam]) -> Result<bool, Refusal> {
        let rows = self.qp(sql, params)?;
        boolean(rows.rows.first().ok_or_else(failure)?, 0)
    }

    fn returning(&self, sql: &str, params: &[PgParam]) -> Result<i64, Refusal> {
        let rows = self.qp(sql, params)?;
        int(rows.rows.first().ok_or_else(failure)?, 0)
    }

    /// Checks (h) to (k) of an append, then its history row and its head.
    fn write_edit(&self, edit: &Edit) -> Result<i64, Refusal> {
        let Edit {
            object_type,
            key,
            scope,
            observation,
            ingested_at,
        } = edit;
        let s = &self.schema_q;
        // (h)
        let duplicate = self.exists(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM {s}.history WHERE type=$1 AND key=$2 AND revision=$3)"
            ),
            &[
                PgParam::text(object_type.clone()),
                PgParam::text(key.clone()),
                PgParam::text(observation.revision.clone()),
            ],
        )?;
        if duplicate {
            return Err(refusal("duplicate_revision"));
        }
        let head = self.rd().head(object_type, key)?;
        // (i)
        if let Some(h) = &head
            && h.scope != *scope
        {
            return Err(refusal("scope_conflict"));
        }
        // (j)
        let live = head.as_ref().filter(|h| !h.retracted);
        let order_ok = match live {
            None => observation.change == Change::Initial,
            Some(h) => {
                observation.change != Change::Initial
                    && observation.supersedes.as_deref() == Some(h.revision.as_str())
            }
        };
        if !order_ok {
            return Err(refusal("revision_conflict"));
        }
        // (k)
        if observation.change == Change::Refresh
            && live.is_some_and(|h| h.fields != observation.fields)
        {
            return Err(violation(codes::REFRESH_FIELDS_DIFFER, "/fields"));
        }
        let empty = BTreeMap::new();
        let previous = live.map_or(&empty, |h| &h.fields);
        let delta = changes(previous, &observation.fields);
        let scope_json = serde_json::to_string(scope)
            .map_err(|_| violation(codes::SCOPE_KEYS_MISMATCH, "/scope/keys"))?;
        let supersedes = match &observation.supersedes {
            Some(v) => PgParam::text(v.clone()),
            None => PgParam::null(OID_TEXT),
        };
        let sequence = self.returning(
            &format!("INSERT INTO {s}.history(type,key,revision,source_revision,observed_at,fresh_until,change,supersedes,coverage,fields,lineage,ingested_at,schema_version) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) RETURNING sequence"),
            &[
                PgParam::text(object_type.clone()),
                PgParam::text(key.clone()),
                PgParam::text(observation.revision.clone()),
                PgParam::text(observation.source_revision.clone()),
                PgParam::int8(to_i64(observation.observed_at)?),
                PgParam::int8(to_i64(observation.fresh_until)?),
                PgParam::text(word!(&observation.change)?),
                supersedes,
                PgParam::text(word!(&observation.coverage)?),
                PgParam::jsonb(json_text!(&delta)?),
                PgParam::text(json_text!(&observation.lineage)?),
                PgParam::int8(to_i64(*ingested_at)?),
                PgParam::int8(to_i64(self.pin.version)?),
            ],
        )?;
        self.qp(
            &format!("INSERT INTO {s}.heads(type,key,fields,revision,sequence,scope,retracted) VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (type,key) DO UPDATE SET fields=excluded.fields,revision=excluded.revision,sequence=excluded.sequence,scope=excluded.scope,retracted=excluded.retracted"),
            &[
                PgParam::text(object_type.clone()),
                PgParam::text(key.clone()),
                PgParam::jsonb(json_text!(&observation.fields)?),
                PgParam::text(observation.revision.clone()),
                PgParam::int8(sequence),
                PgParam::text(scope_json),
                PgParam::bool(observation.change == Change::Retraction),
            ],
        )?;
        Ok(sequence)
    }

    /// Whether `digest` is the `answer_sha256` of the newest earlier
    /// answered `fn_calls` row of the call (`specs/ont/fn.md` R43).
    fn repeats(&self, call: &FnCall, digest: &str) -> Result<bool, Refusal> {
        let rows = self.qp(
            &format!(
                "SELECT answer_sha256 FROM {}.fn_calls WHERE function=$1 AND parameters_sha256=$2 AND outcome='answered' ORDER BY seq DESC LIMIT 1",
                self.schema_q
            ),
            &[
                PgParam::text(call.function.clone()),
                PgParam::text(call.parameters_sha256.clone()),
            ],
        )?;
        Ok(rows.rows.first().and_then(|r| r.get(0)) == Some(digest))
    }
}

impl DomainWrite for PgWrite<'_> {
    type Snapshot = PgSnapshot;

    /// `SAVEPOINT ont_step`; inside an open step `store_failure` (R27).
    fn begin_step(&mut self) -> Result<(), Refusal> {
        if self.step {
            return Err(failure());
        }
        let mut c = self.conn.try_borrow_mut().map_err(|_| failure())?;
        c.savepoint(STEP_SAVEPOINT).map_err(pg)?;
        self.step = true;
        Ok(())
    }

    fn end_step(&mut self, keep: bool) -> Result<(), Refusal> {
        if !self.step {
            return Err(failure());
        }
        self.step = false;
        let mut c = self.conn.try_borrow_mut().map_err(|_| failure())?;
        if !keep {
            c.rollback_to_savepoint(STEP_SAVEPOINT).map_err(pg)?;
        }
        c.release_savepoint(STEP_SAVEPOINT).map_err(pg)
    }

    fn schema_set(&self) -> &SchemaSet {
        self.set
    }

    /// The checks of `ont_sql::Write::append` in its order, then the rows.
    fn append(&mut self, edit: &Edit) -> Result<i64, Refusal> {
        let Edit {
            object_type,
            key,
            scope,
            observation,
            ingested_at: _,
        } = edit;
        let schema = self.schema;
        // (a)
        ont_core::observation_payload(observation).map_err(|e| refusal(e.code()))?;
        // (b)
        let id = Id {
            object_type: object_type.clone(),
            namespace: schema.namespace.clone(),
            native_key: key.clone(),
        };
        id.validate().map_err(|_| refusal("invalid_request"))?;
        // (b2)
        if observation.change == Change::Initial && observation.supersedes.is_some() {
            return Err(violation(codes::INVALID_CHANGE_KIND, "/supersedes"));
        }
        // (c)
        observation
            .validate()
            .map_err(|_| refusal("invalid_evidence"))?;
        // (d)
        if !schema.object_types.contains_key(object_type) {
            return Err(violation(
                codes::UNKNOWN_TYPE,
                format!("/object_types/{}", esc(object_type)),
            ));
        }
        // (e)
        let Scope::Domain {
            namespace,
            domain,
            keys,
        } = scope
        else {
            return Err(violation(codes::SCOPE_DOMAIN_MISMATCH, "/scope"));
        };
        if *domain != schema.domain {
            return Err(violation(codes::SCOPE_DOMAIN_MISMATCH, "/scope/domain"));
        }
        if *namespace != schema.namespace {
            return Err(violation(
                codes::SCOPE_NAMESPACE_MISMATCH,
                "/scope/namespace",
            ));
        }
        let declared: BTreeSet<&str> = schema.scope_keys.iter().map(String::as_str).collect();
        let given: BTreeSet<&str> = keys.keys().map(String::as_str).collect();
        if keys.iter().any(|(k, v)| k.is_empty() || v.is_empty()) || given != declared {
            return Err(violation(codes::SCOPE_KEYS_MISMATCH, "/scope/keys"));
        }
        // (f)
        if observation.change == Change::Backfill {
            return Err(violation(codes::INVALID_CHANGE_KIND, "/change"));
        }
        // (g)
        if observation.change != Change::Retraction {
            self.set
                .validate_fields(object_type, &observation.fields)
                .map_err(|v| schema_refusal(vec![v]))?;
            if let Some(props) = schema.object_types.get(object_type).map(|t| &t.properties) {
                for (name, prop) in props {
                    if let Some(Knowledge::Value(v)) = observation.fields.get(name) {
                        check_ref_namespaces(
                            self.set,
                            &prop.ty,
                            v,
                            &format!("/fields/{}", esc(name)),
                        )?;
                    }
                }
            }
        }
        self.write_edit(edit)
    }

    fn renew(
        &mut self,
        object_type: &str,
        key: &str,
        observed_at: u64,
        fresh_until: u64,
    ) -> Result<(), Refusal> {
        let rd = self.rd();
        let head = rd
            .head(object_type, key)?
            .filter(|h| !h.retracted)
            .ok_or_else(|| refusal("revision_conflict"))?;
        let row = rd.head_row(&head)?;
        if observed_at < row.observed_at {
            return Err(refusal("renewal_goes_back"));
        }
        let observation = Observation {
            revision: row.revision,
            source_revision: row.source_revision,
            observed_at,
            fresh_until,
            change: row.change,
            supersedes: row.supersedes,
            coverage: row.coverage,
            fields: head.fields,
            lineage: row.lineage,
        };
        observation
            .validate()
            .map_err(|_| refusal("invalid_evidence"))?;
        ont_core::observation_payload(&observation).map_err(|e| refusal(e.code()))?;
        let changed = self
            .q(
                &format!(
                    "UPDATE {}.history SET observed_at=$1, fresh_until=$2 WHERE sequence=$3",
                    self.schema_q
                ),
                &[
                    PgParam::int8(to_i64(observed_at)?),
                    PgParam::int8(to_i64(fresh_until)?),
                    PgParam::int8(head.sequence),
                ],
            )?
            .rows_affected();
        if changed != 1 {
            return Err(failure());
        }
        Ok(())
    }

    fn log_action(&mut self, row: &ActionRow) -> Result<i64, Refusal> {
        let shape = match row.outcome.as_str() {
            "applied" => row.action_id.is_some() && row.code.is_none() && row.failed.is_none(),
            "refused" => row.action_id.is_none() && row.code.is_some() && row.edits.is_empty(),
            _ => false,
        };
        if !shape {
            return Err(refusal("invalid_action_row"));
        }
        let s = self.schema_q.clone();
        let mut seen = BTreeSet::new();
        let mut edits = Vec::new();
        for sequence in &row.edits {
            if !seen.insert(*sequence) {
                return Err(refusal("unknown_edit"));
            }
            let found = self.qp(
                &format!("SELECT type,key,revision,change FROM {s}.history WHERE sequence=$1"),
                &[PgParam::int8(*sequence)],
            )?;
            let Some(r) = found.rows.first() else {
                return Err(refusal("unknown_edit"));
            };
            let (object_type, native_key, revision, change) =
                (txt(r, 0)?, txt(r, 1)?, txt(r, 2)?, txt(r, 3)?);
            let logged = self.exists(
                &format!("SELECT EXISTS(SELECT 1 FROM {s}.action_edits WHERE history_sequence=$1)"),
                &[PgParam::int8(*sequence)],
            )?;
            if logged {
                return Err(refusal("unknown_edit"));
            }
            let change: Change = decode_word!(change)?;
            let id = Id {
                object_type,
                namespace: self.schema.namespace.clone(),
                native_key,
            };
            edits.push(json!({"id": id, "revision": revision, "change": change}));
        }
        if let Some(action_id) = &row.action_id {
            let duplicate = self.exists(
                &format!("SELECT EXISTS(SELECT 1 FROM {s}.action_log WHERE action_id=$1)"),
                &[PgParam::text(action_id.clone())],
            )?;
            if duplicate {
                return Err(refusal("duplicate_action_id"));
            }
        }
        let text = |v: Option<String>| match v {
            Some(t) => PgParam::text(t),
            None => PgParam::null(OID_TEXT),
        };
        let failed = row.failed.as_ref().map(|v| json_text!(v)).transpose()?;
        let elapsed = match row.elapsed_ms {
            Some(ms) => PgParam::int8(to_i64(ms)?),
            None => PgParam::null(OID_INT8),
        };
        let seq = self.returning(
            &format!("INSERT INTO {s}.action_log(action_id,action_type,domain,schema_domain,schema_version,actor,submitted_at,parameters,basis,edits,outcome,code,failed,request_id,elapsed_ms,functions) VALUES ($1,$2,$3,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15) RETURNING seq"),
            &[
                text(row.action_id.clone()),
                PgParam::text(row.action_type.clone()),
                PgParam::text(self.domain),
                PgParam::int8(to_i64(self.pin.version)?),
                PgParam::text(json_text!(&row.actor)?),
                PgParam::int8(to_i64(row.submitted_at)?),
                PgParam::text(json_text!(&row.parameters)?),
                PgParam::text(json_text!(&row.basis)?),
                PgParam::text(json_text!(&edits)?),
                PgParam::text(row.outcome.clone()),
                text(row.code.clone()),
                text(failed),
                text(row.request_id.clone()),
                elapsed,
                PgParam::text(json_text!(&row.functions)?),
            ],
        )?;
        for (ordinal, sequence) in row.edits.iter().enumerate() {
            let ordinal = i64::try_from(ordinal).map_err(|_| refusal("value_out_of_range"))?;
            self.qp(
                &format!("INSERT INTO {s}.action_edits(action_seq,ordinal,history_sequence) VALUES ($1,$2,$3)"),
                &[
                    PgParam::int8(seq),
                    PgParam::int8(ordinal),
                    PgParam::int8(*sequence),
                ],
            )?;
        }
        Ok(seq)
    }

    fn log_fn_call(&mut self, call: &FnCall) -> Result<i64, Refusal> {
        let Some(def) = self.schema.functions.get(&call.function) else {
            return Err(refusal("unknown_function"));
        };
        if call.kind != def.kind.as_str()
            || !valid_digest(&call.text_sha256)
            || !valid_digest(&call.parameters_sha256)
        {
            return Err(refusal("invalid_fn_call"));
        }
        let (outcome, code, answer, answer_sha256) = match &call.answer {
            Ok(v) => {
                let text = json_text!(v)?;
                let digest = sha256_hex(text.as_bytes());
                let kept = (text.len() <= MAX_LOGGED_ANSWER_BYTES).then_some(text);
                let kept = match kept {
                    Some(text) if !self.repeats(call, &digest)? => Some(text),
                    _ => None,
                };
                ("answered", None, kept, Some(digest))
            }
            Err(c) => ("refused", Some(c.clone()), None, None),
        };
        let text = |v: Option<String>| match v {
            Some(t) => PgParam::text(t),
            None => PgParam::null(OID_TEXT),
        };
        let action_seq = match call.action_seq {
            Some(seq) => PgParam::int8(to_i64(seq)?),
            None => PgParam::null(OID_INT8),
        };
        self.returning(
            &format!("INSERT INTO {}.fn_calls(function,kind,schema_version,schema_sha256,text_sha256,actor,called_at,parameters_sha256,outcome,code,answer,answer_sha256,elapsed_ms,action_seq) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14) RETURNING seq", self.schema_q),
            &[
                PgParam::text(call.function.clone()),
                PgParam::text(call.kind.clone()),
                PgParam::int8(to_i64(self.pin.version)?),
                PgParam::text(self.pin.sha256.clone()),
                PgParam::text(call.text_sha256.clone()),
                PgParam::text(json_text!(&call.actor)?),
                PgParam::int8(to_i64(call.called_at)?),
                PgParam::text(call.parameters_sha256.clone()),
                PgParam::text(outcome),
                text(code),
                text(answer),
                text(answer_sha256),
                PgParam::int8(to_i64(call.elapsed_ms)?),
                action_seq,
            ],
        )
    }

    /// A read snapshot of another configured domain at this transaction's
    /// pin of it, on its own connection (R34); this transaction's own
    /// domain, or a domain its set has no pin for, is `unknown_domain`.
    fn snapshot_of(&self, domain: &str) -> Result<PgSnapshot, Refusal> {
        let Some(pin) = self.set.pin(domain).filter(|_| domain != self.domain) else {
            return Err(refusal("unknown_domain"));
        };
        let Some(configured) = self.config.domain(domain) else {
            return Err(refusal("unknown_domain"));
        };
        let schema = self.set.schema(domain);
        let object_types = schema
            .map(|s| s.object_types.keys().cloned().collect())
            .unwrap_or_default();
        PgSnapshot::begin(self.config, configured, Some(pin), schema, object_types)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(sha: &str, version: u64, pg_schema: &str, sql: &str, params: &[&str]) -> SelectCacheKey {
        SelectCacheKey {
            schema_sha256: sha.into(),
            schema_version: version,
            pg_schema: pg_schema.into(),
            sql: sql.into(),
            param_order: params.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    fn entry(sql: &str) -> (TranslatedSql, BTreeSet<String>) {
        (
            TranslatedSql {
                sql: sql.into(),
                params: Vec::new(),
            },
            BTreeSet::from(["object_unit".to_string()]),
        )
    }

    // spec: specs/ont/store-pg.md#R25
    #[test]
    fn select_cache_keys_on_schema_and_sql_and_evicts_lru() {
        let mut cache = SelectCache::default();
        let k1 = key("aaa", 1, "work", "SELECT 1", &["a"]);
        let (t1, v1) = entry("PG1");
        cache.insert(k1.clone(), t1.clone(), v1.clone());

        assert_eq!(cache.get(&k1), Some((t1, v1)));
        // Any change in schema sha256, version, pg_schema, SQL, or parameter order misses.
        assert_eq!(cache.get(&key("bbb", 1, "work", "SELECT 1", &["a"])), None);
        assert_eq!(cache.get(&key("aaa", 2, "work", "SELECT 1", &["a"])), None);
        assert_eq!(cache.get(&key("aaa", 1, "other", "SELECT 1", &["a"])), None);
        assert_eq!(cache.get(&key("aaa", 1, "work", "SELECT 2", &["a"])), None);
        assert_eq!(cache.get(&key("aaa", 1, "work", "SELECT 1", &["b"])), None);

        // Fill to capacity, touch k1 so k2 becomes the oldest, then insert one more.
        let k2 = key("aaa", 1, "work", "SELECT 100", &[]);
        let (t2, v2) = entry("PG100");
        cache.insert(k2.clone(), t2, v2);
        for i in 2..MAX_TRANSLATED_SELECTS {
            let k = key("aaa", 1, "work", &format!("SELECT {i}"), &[]);
            let (t, v) = entry(&format!("PG{i}"));
            cache.insert(k, t, v);
        }
        assert_eq!(cache.entries.len(), MAX_TRANSLATED_SELECTS);
        assert!(cache.get(&k1).is_some());
        let overflow = key("aaa", 1, "work", "SELECT overflow", &[]);
        let (to, vo) = entry("PG_OVER");
        cache.insert(overflow.clone(), to, vo);
        assert_eq!(cache.entries.len(), MAX_TRANSLATED_SELECTS);
        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&overflow).is_some());
        assert_eq!(cache.get(&k2), None);
    }

    // spec: specs/ont/store-pg.md#R25
    #[test]
    fn pg_snapshot_stays_compact_for_backend_enum() {
        let size = std::mem::size_of::<PgSnapshot>();
        assert!(size <= 240, "PgSnapshot grew to {size} bytes");
    }

    // spec: specs/ont/read-sql.md#R46
    #[test]
    fn pushdown_expr_matches_ddl_hot_and_legacy_byte_for_byte() {
        let schema = Schema::parse(
            br#"{
                "format": "ontology-schema/v1",
                "domain": "desk",
                "version": 1,
                "namespace": {"instance": "test", "account": "root"},
                "object_types": {
                    "intent": {
                        "owner": "ontology",
                        "primary_key": {"from": "$action_id"},
                        "properties": {"title": {"type": "string", "required": true}}
                    },
                    "request": {
                        "owner": "ontology",
                        "primary_key": {"from": "$action_id"},
                        "properties": {
                            "intent": {"type": {"ref": "intent"}, "required": false},
                            "status": {"type": "string", "required": false},
                            "due": {"type": "timestamp", "required": false},
                            "flag": {"type": "boolean", "required": false}
                        }
                    }
                }
            }"#,
        )
        .unwrap();
        for is_hot in [false, true] {
            let specs = crate::ddl::leaf_index_specs(&schema, "desk", is_hot).unwrap();
            for (index, property, form) in [
                ("idx_ont_request_intent_nk", "intent", PushdownForm::Ref),
                ("idx_ont_request_status", "status", PushdownForm::Text),
                ("idx_ont_request_due", "due", PushdownForm::Integer),
                ("idx_ont_request_flag", "flag", PushdownForm::Boolean),
            ] {
                let spec = specs
                    .iter()
                    .find(|s| s.canonical_name == index)
                    .expect("expected index spec");
                assert_eq!(
                    pushdown_expr("", property, form, is_hot).unwrap(),
                    spec.expr
                );
            }
            let qualified = pushdown_expr("hd.", "intent", PushdownForm::Ref, is_hot).unwrap();
            assert!(!qualified.contains("ARRAY[$"));
            if is_hot {
                assert!(qualified.contains("hd.hot_fields"));
                assert!(qualified.contains("hd.fields"));
                assert!(qualified.contains("ARRAY['intent', 'value']"));
                assert!(qualified.ends_with("COLLATE \"C\""));
            } else {
                assert_eq!(
                    qualified,
                    "(hd.fields #> '{intent,value}') #>> '{native_key}'"
                );
            }
        }
        for form in [PushdownForm::Ref, PushdownForm::Text] {
            assert!(pushdown_expr("hd.", "bad;name", form, false).is_err());
        }
        assert!(value_type_expr("hd.", "bad;name", false).is_err());
    }
}
