//! `ont pg check-ddl | refresh-ddl | rollback-ddl` CLI adapter and FD-pinned
//! backup trust verifier (`MF3-4`, `N4-6`, zero `unsafe`, zero new crates).
use crate::{Answer, Failure, Refusal};
use ont_pg::{
    CheckOptions, DdlError, DdlTarget, PgConfig, ReconcileOptions, RefreshOptions, RollbackOptions,
    RollbackReason, check_ddl, reconcile_engine_indexes_online, refresh_ddl, rollback_ddl,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Re-exported FD-pinned backup verifier from `ont_pg` (`MF3-4`, `N4-6`).
pub use ont_pg::{DEFAULT_BACKUP_ROOT, load_verified_backup};

/// Parsed CLI options shared across `ont pg` subcommands.
#[derive(Clone, Debug, Default)]
pub(crate) struct PgDdlArgs {
    pub sql_store: Option<PathBuf>,
    pub domain: Option<String>,
    pub all_domains: bool,
    pub pg_socket_dir: Option<String>,
    pub pg_port: Option<u16>,
    pub pg_database: Option<String>,
    pub pg_user: Option<String>,
    pub pg_schema: Option<String>,
    pub reader_role: Option<String>,
    pub expect_legacy: bool,
    pub mode: Option<String>,
    pub batch_size: Option<usize>,
    pub batch_sleep_ms: Option<u64>,
    pub verified_backup: Option<PathBuf>,
    pub allow_unverified_restore: bool,
    pub clear_rollback_hold: bool,
    pub lock_timeout_ms: Option<u64>,
    pub dry_run: bool,
    pub target: Option<String>,
    pub reason: Option<RollbackReason>,
    pub drop_column: bool,
}

fn ddl_failure(err: DdlError) -> Failure {
    Refusal::new(err.code)
        .with("message", json!(err.message))
        .into()
}

fn resolve_targets(args: &PgDdlArgs) -> Result<Vec<DdlTarget>, Failure> {
    if let Some(ref sock) = args.pg_socket_dir {
        let port = args.pg_port.unwrap_or(5432);
        let db = args.pg_database.as_deref().ok_or_else(|| {
            Refusal::input(
                "invalid_argument",
                "--pg-database",
                "required with --pg-socket-dir",
            )
        })?;
        let user = args.pg_user.as_deref().ok_or_else(|| {
            Refusal::input(
                "invalid_argument",
                "--pg-user",
                "required with --pg-socket-dir",
            )
        })?;
        let pg_schema = args.pg_schema.as_deref().ok_or_else(|| {
            Refusal::input(
                "invalid_argument",
                "--pg-schema",
                "required with --pg-socket-dir",
            )
        })?;
        let domain = args.domain.as_deref().unwrap_or(pg_schema);
        return Ok(vec![DdlTarget {
            config: PgConfig::new(sock, port, user, db),
            domain: domain.to_string(),
            pg_schema: pg_schema.to_string(),
            reader_role: args.reader_role.clone(),
        }]);
    }
    let dir = args
        .sql_store
        .as_deref()
        .unwrap_or_else(|| Path::new(crate::DEFAULT_STORE));
    let marker_path = dir.join("backend.json");
    if !marker_path.exists() {
        return Err(Refusal::new("store_failure")
            .with(
                "message",
                json!("pg DDL commands require a PostgreSQL backend"),
            )
            .into());
    }
    let bytes = std::fs::read(&marker_path).map_err(|_| {
        Refusal::new("store_failure").with("message", json!("backend.json unreadable"))
    })?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| {
        Refusal::new("store_failure").with("message", json!("backend.json invalid JSON"))
    })?;
    if v.get("backend").and_then(Value::as_str) != Some("postgresql") {
        return Err(Refusal::new("store_failure")
            .with(
                "message",
                json!("pg DDL commands require a PostgreSQL backend"),
            )
            .into());
    }
    let sock = v.get("socket_dir").and_then(Value::as_str).ok_or_else(|| {
        Refusal::new("store_failure").with("message", json!("missing socket_dir"))
    })?;
    let port = v
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .ok_or_else(|| Refusal::new("store_failure").with("message", json!("missing port")))?;
    let db = v
        .get("database")
        .and_then(Value::as_str)
        .ok_or_else(|| Refusal::new("store_failure").with("message", json!("missing database")))?;
    let user = v
        .get("user")
        .and_then(Value::as_str)
        .ok_or_else(|| Refusal::new("store_failure").with("message", json!("missing user")))?;
    let domains = v
        .get("domains")
        .and_then(Value::as_array)
        .ok_or_else(|| Refusal::new("store_failure").with("message", json!("missing domains")))?;
    let mut out = Vec::new();
    for entry in domains {
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let pg_schema = entry
            .get("pg_schema")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let reader_role = entry
            .get("reader_role")
            .and_then(Value::as_str)
            .map(str::to_string);
        if args.all_domains || args.domain.as_deref().is_none_or(|d| d == name) {
            out.push(DdlTarget {
                config: PgConfig::new(sock, port, user, db),
                domain: name.to_string(),
                pg_schema: pg_schema.to_string(),
                reader_role: args.reader_role.clone().or(reader_role),
            });
        }
    }
    if out.is_empty() {
        return Err(Refusal::new("unknown_domain")
            .with("message", json!("no matching PostgreSQL domain"))
            .into());
    }
    Ok(out)
}

pub(crate) fn run_check(args: &PgDdlArgs) -> Result<Answer, Failure> {
    let targets = resolve_targets(args)?;
    let opts = CheckOptions {
        expect_legacy: args.expect_legacy,
    };
    let mut results = Vec::new();
    let mut all_ok = true;
    for t in &targets {
        let r = check_ddl(t, &opts).map_err(ddl_failure)?;
        if r.get("ok").and_then(Value::as_bool) != Some(true) {
            all_ok = false;
        }
        results.push(r);
    }
    let payload = if results.len() == 1 {
        results.pop().unwrap_or(Value::Null)
    } else {
        json!({
            "status": if all_ok { "ok" } else { "drift" },
            "ok": all_ok,
            "domains": results,
        })
    };
    Ok(Answer::Plain(payload))
}

pub(crate) fn run_refresh(args: &PgDdlArgs) -> Result<Answer, Failure> {
    let targets = resolve_targets(args)?;
    let backup = match args.verified_backup.as_deref() {
        Some(p) => Some(load_verified_backup(p).map_err(ddl_failure)?),
        None => None,
    };
    let opts = RefreshOptions {
        mode: args.mode.clone().unwrap_or_else(|| "phased".to_string()),
        batch_size: args.batch_size.unwrap_or(200),
        batch_sleep_ms: args.batch_sleep_ms.unwrap_or(0),
        lock_timeout_ms: args.lock_timeout_ms.unwrap_or(5_000),
        allow_unverified_restore: args.allow_unverified_restore,
        clear_rollback_hold: args.clear_rollback_hold,
        dry_run: args.dry_run,
        now_epoch_secs: None,
    };
    let mut results = Vec::new();
    for t in &targets {
        results.push(refresh_ddl(t, &opts, backup.as_ref()).map_err(ddl_failure)?);
    }
    let payload = if results.len() == 1 {
        results.pop().unwrap_or(Value::Null)
    } else {
        json!({ "status": "ok", "domains": results })
    };
    Ok(Answer::Plain(payload))
}

pub(crate) fn run_rollback(args: &PgDdlArgs) -> Result<Answer, Failure> {
    let reason = args.reason.unwrap_or_default();
    if reason == RollbackReason::Operator && args.verified_backup.is_some() {
        return Err(Refusal::input(
            "invalid_argument",
            "--verified-backup",
            "only valid with --reason pack-upgrade on rollback-ddl",
        )
        .into());
    }
    let targets = resolve_targets(args)?;
    let backup = match args.verified_backup.as_deref() {
        Some(p) => Some(load_verified_backup(p).map_err(ddl_failure)?),
        None => None,
    };
    let opts = RollbackOptions {
        target: args
            .target
            .clone()
            .unwrap_or_else(|| "legacy-fields-v0".to_string()),
        reason,
        drop_column: args.drop_column,
        lock_timeout_ms: args.lock_timeout_ms.unwrap_or(5_000),
        dry_run: args.dry_run,
        now_epoch_secs: None,
    };
    let mut results = Vec::new();
    for t in &targets {
        results.push(rollback_ddl(t, &opts, backup.as_ref()).map_err(ddl_failure)?);
    }
    let payload = if results.len() == 1 {
        results.pop().unwrap_or(Value::Null)
    } else {
        json!({ "status": "ok", "domains": results })
    };
    Ok(Answer::Plain(payload))
}

pub(crate) fn run_reconcile_indexes(args: &PgDdlArgs) -> Result<Answer, Failure> {
    let targets = resolve_targets(args)?;
    let opts = ReconcileOptions::from_env();
    let mut results = Vec::new();
    for t in &targets {
        results.push(reconcile_engine_indexes_online(t, opts).map_err(ddl_failure)?);
    }
    let payload = if results.len() == 1 {
        results.pop().unwrap_or(Value::Null)
    } else {
        json!({ "status": "ok", "domains": results })
    };
    Ok(Answer::Plain(payload))
}
