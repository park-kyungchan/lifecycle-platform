//! The PostgreSQL 17 store of the engine (`specs/ont/store-pg.md`): a
//! synchronous protocol 3.0 client with SCRAM-SHA-256 (`wire`, `scram`),
//! the DDL of one domain (`ddl`), the rewrite of a function of kind sql
//! from SQLite's dialect to PostgreSQL's (`dialect`), the store backend of
//! the configured domains, one PostgreSQL schema each (`store`: `PgStore`,
//! `PgDomain`, `PgSnapshot`, `PgWrite`) and the
//! copy of a domain's SQLite file into its PostgreSQL schema with the
//! reconciliation of both (`sync`, used by `ont-pg-corpus`).
pub mod backup_trust;
pub mod ddl;
pub mod ddl_ops;
pub mod dialect;
pub mod engine_indexes;
pub mod scram;
pub mod store;
pub mod sync;
#[cfg(not(feature = "test-wire"))]
pub(crate) mod wire;
#[cfg(feature = "test-wire")]
pub mod wire;

pub use backup_trust::{DEFAULT_BACKUP_ROOT, load_verified_backup, load_verified_backup_with_root};

pub use ddl::{
    DDL_STATE_FORMAT, DdlMode, DdlState, HOT_ENVELOPE_MAX_BYTES, HOT_PACK_VERSION,
    HOT_PREFIX_MARGIN_BYTES, HOT_SINGLE_VAL_MAX_BYTES, HOT_TIER0_REF_MAX_BYTES,
    HOT_TIER0_STR_MAX_BYTES, ddl_digest, install_ddl, install_ddl_with_mode,
};
pub use ddl_ops::{
    CheckOptions, DdlError, DdlTarget, RefreshOptions, RollbackOptions, RollbackReason,
    VerifiedBackup, check_ddl, is_scratch_db_name, refresh_ddl, rollback_ddl,
};
pub use dialect::{TranslatedSql, translate_select, translate_select_views};
pub use engine_indexes::{
    DEFAULT_MIN_XACT_AGE_SECS, DEFAULT_RECONCILE_BUDGET_SECS, ENGINE_ACTION_LOG_INDEXES,
    ENGINE_INDEX_LOCK_NS, EngineIndexSpec, ReconcileOptions, SKIP_RECONCILE_ENV,
    reconcile_engine_indexes_online,
};
#[cfg(feature = "test-wire")]
pub use engine_indexes::{probe_engine_indexes, reconcile_engine_indexes_on_conn};
pub use store::{PgDomain, PgSnapshot, PgStore, PgStoreConfig, PgWrite};
pub use wire::{
    Password, PgColumn, PgConfig, PgError, PgParam, PgRow, PgRows, PrivateDatabase,
    check_pg_connection_policy, code_of, private_database,
};
#[cfg(feature = "test-wire")]
pub use wire::{PgConn, PgConnectionScope};
