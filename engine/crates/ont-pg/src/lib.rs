//! The PostgreSQL 17 building blocks of the store (`specs/ont/store-pg.md`):
//! a synchronous protocol 3.0 client with SCRAM-SHA-256 (`wire`, `scram`),
//! the DDL of one domain (`ddl`) and the rewrite of a function of kind sql
//! from SQLite's dialect to PostgreSQL's (`dialect`). No store backend yet.
pub mod ddl;
pub mod dialect;
pub mod scram;
pub mod wire;

pub use ddl::install_ddl;
pub use dialect::{TranslatedSql, translate_select};
pub use wire::{Password, PgColumn, PgConfig, PgConn, PgError, PgParam, PgRow, PgRows, code_of};
