//! The PostgreSQL 17 store of the engine (`specs/ont/store-pg.md`): a
//! synchronous protocol 3.0 client with SCRAM-SHA-256 (`wire`, `scram`),
//! the DDL of one domain (`ddl`), the rewrite of a function of kind sql
//! from SQLite's dialect to PostgreSQL's (`dialect`), the store backend of
//! the configured domains, one PostgreSQL schema each (`store`: `PgStore`,
//! `PgDomain`, `PgSnapshot`, `PgWrite`) and the
//! copy of a domain's SQLite file into its PostgreSQL schema with the
//! reconciliation of both (`sync`, used by `ont-pg-corpus`).
pub mod ddl;
pub mod dialect;
pub mod scram;
pub mod store;
pub mod sync;
pub mod wire;

pub use ddl::install_ddl;
pub use dialect::{TranslatedSql, translate_select, translate_select_views};
pub use store::{PgDomain, PgSnapshot, PgStore, PgStoreConfig, PgWrite};
pub use wire::{Password, PgColumn, PgConfig, PgConn, PgError, PgParam, PgRow, PgRows, code_of};
