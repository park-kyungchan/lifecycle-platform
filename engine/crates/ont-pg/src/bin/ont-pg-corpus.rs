//! `ont-pg-corpus sync-and-bench` (`specs/ont/store-pg.md` R30): copy one
//! domain (`--domain`, `corpus` by default) of a SQLite store directory
//! into a PostgreSQL schema, reconcile both, answer every function of kind
//! sql and the head and object-view reads on both and compare them, check
//! the reader role's rights (a domain with a reader role only) and the
//! derived indexes and statistics, and print one JSON summary with the
//! median times of each side. `ont-pg-corpus bench-reads` (R32) only reads:
//! it times the per-key head loop against `heads_by_keys` over every head
//! of the domain on both stores and compares the four answers.
//! `ont-pg-corpus install-ddl` (R42) times the domain's DDL into a schema
//! that does not exist yet, and `ont-pg-corpus export` (R41) writes the six
//! tables of a schema, read in one `REPEATABLE READ READ ONLY` transaction,
//! into a new SQLite file and reconciles it. `ont-pg-corpus bench-gate` (R43)
//! is a pure offline gate over the JSON output of `sync-and-bench`. All
//! database verbs connect as `--user` (`postgres` by default) on `--host`, a
//! host name or
//! a socket directory (R35); over a socket directory a role other than
//! `postgres` needs no password (peer), and `--secrets-json` is then read
//! by the reader check only. Passwords come only from `--secrets-json` and
//! appear in no argument, output or error.
use ont_core::schema::{FunctionKind, PropertyType, ScalarType, Schema};
use ont_pg::ddl::{derived_names, pg_ident, quoted};
use ont_pg::install_ddl;
use ont_pg::store::{DEFAULT_READER_ROLE, DOMAIN, LOCK_TIMEOUT_MS};
use ont_pg::sync::{Reconciled, copy_domain, export_domain, reconcile_pg, reconcile_sqlite};
use ont_pg::{Password, PgConfig, PgConn, PgDomain, PgParam, PgStore, PgStoreConfig};
use ont_sql::{
    DomainRead, HEADS_BY_KEYS_MAX, Head, HeadWithRow, ObjectViewRow, Refusal, SelectRefusal,
    SelectRows, SqlCell, StoreBackend,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

const USAGE: &str = "usage: ont-pg-corpus sync-and-bench --sqlite-dir <dir> [--secrets-json <path>] [--user postgres] [--domain corpus] [--schema <domain>] [--host 127.0.0.1] [--port 5432] [--database corpus] [--runs 5]
       ont-pg-corpus bench-reads --sqlite-dir <dir> [--secrets-json <path>] [--user postgres] [--domain corpus] [--schema <domain>] [--host 127.0.0.1] [--port 5432] [--database corpus] [--runs 5]
       ont-pg-corpus install-ddl --sqlite-dir <dir> [--io-timeout-ms <n>] and the connection options above
       ont-pg-corpus export --to <new.sqlite> [--sqlite-dir <dir>] [--io-timeout-ms <n>] and the connection options above
       ont-pg-corpus bench-gate --input <path|-> [--factor 1.5] [--floor-ms 15.0] [--include-reads]
       ont-pg-corpus check-ddl|refresh-ddl|rollback-ddl --pg-socket-dir <dir> --pg-port <port> --pg-database <db> --pg-user <user> --pg-schema <schema> [--domain <name>] [--reader-role <role>] [--expect-legacy] [--verified-backup <path>] [--mode phased|atomic] [--batch-size <n>] [--batch-sleep-ms <n>] [--lock-timeout-ms <n>] [--allow-unverified-restore] [--clear-rollback-hold] [--target legacy-fields-v0] [--reason operator|pack-upgrade] [--drop-column] [--dry-run]
       ont-pg-corpus reconcile-indexes --pg-socket-dir <dir> --pg-port <port> --pg-database <db> --pg-user <user> --pg-schema <schema> [--domain <name>] [--reader-role <role>]
sync-and-bench also takes [--io-timeout-ms <n>] (its copy connection; none by default)
--secrets-json is required unless --host is a socket directory (beginning with /) and --user is not postgres";
/// The one reader role, of the domain `corpus` only; no other domain has one.
const READER_ROLE: &str = DEFAULT_READER_ROLE;
/// The reader must be refused these base tables with SQLSTATE 42501.
const READER_DENIED: [&str; 3] = ["heads", "history", "action_log"];
/// The view the reader must read.
const READER_VIEW: &str = "object_publication";
/// The keys a page of the reads asks for.
const PAGE: usize = 1000;
/// A native key no object has, asked of every reference parameter.
const ABSENT_KEY: &str = "ont-pg-corpus-absent";
/// The largest `--io-timeout-ms`: one day.
const MAX_IO_TIMEOUT_MS: u64 = 86_400_000;
/// The sidecars of a SQLite file, which `export` refuses as it refuses the file.
const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

/// The verb of the command line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Verb {
    /// R30: copy, reconcile, compare and time.
    SyncAndBench,
    /// R32: time and compare the head reads only; nothing is written.
    BenchReads,
    /// R42: the domain's DDL into a schema that does not exist, timed.
    InstallDdl,
    /// R41: a schema read in one snapshot into a new SQLite file.
    Export,
}

struct GateArgs {
    input: String,
    factor: f64,
    floor_ms: f64,
    include_reads: bool,
}

enum Parsed {
    Db(Args),
    Gate(GateArgs),
}

const DEFAULT_GATE_FACTOR: f64 = 1.5;
const DEFAULT_GATE_FLOOR_MS: f64 = 15.0;

struct Args {
    verb: Verb,
    /// Required but by `export`, where it names the source to compare.
    sqlite_dir: Option<PathBuf>,
    /// The new SQLite file of `export` (required there, refused elsewhere).
    to: Option<PathBuf>,
    /// The socket timeout of the copy connection of `sync-and-bench` and of
    /// the connection of `install-ddl` and `export` (refused by `bench-reads`).
    io_timeout_ms: Option<u64>,
    /// Required unless the connection needs no password (`password_user`).
    secrets_json: Option<PathBuf>,
    /// The role of the copy and the store's connections.
    user: String,
    domain: String,
    schema: String,
    host: String,
    port: u16,
    database: String,
    runs: usize,
}

fn parse_cli(argv: &[String]) -> Result<Parsed, String> {
    if argv.first().map(String::as_str) == Some("bench-gate") {
        return parse_gate(&argv[1..]).map(Parsed::Gate);
    }
    parse(argv).map(Parsed::Db)
}

fn parse_gate(rest: &[String]) -> Result<GateArgs, String> {
    let mut input: Option<String> = None;
    let mut factor = DEFAULT_GATE_FACTOR;
    let mut floor_ms = DEFAULT_GATE_FLOOR_MS;
    let mut include_reads = false;
    let mut it = rest.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--include-reads" => include_reads = true,
            "--input" => {
                let value = it.next().ok_or("--input needs a value")?;
                input = Some(value.clone());
            }
            "--factor" => {
                let value = it.next().ok_or("--factor needs a value")?;
                let v: f64 = value.parse().map_err(|_| "--factor is not a number")?;
                if !v.is_finite() || v < 1.0 {
                    return Err("--factor must be a finite number >= 1.0".to_string());
                }
                factor = v;
            }
            "--floor-ms" => {
                let value = it.next().ok_or("--floor-ms needs a value")?;
                let v: f64 = value.parse().map_err(|_| "--floor-ms is not a number")?;
                if !v.is_finite() || v < 0.0 {
                    return Err("--floor-ms must be a finite number >= 0.0".to_string());
                }
                floor_ms = v;
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let input = input.ok_or("--input is required")?;
    Ok(GateArgs {
        input,
        factor,
        floor_ms,
        include_reads,
    })
}

fn parse(argv: &[String]) -> Result<Args, String> {
    let mut it = argv.iter();
    let verb = match it.next().map(String::as_str) {
        Some("sync-and-bench") => Verb::SyncAndBench,
        Some("bench-reads") => Verb::BenchReads,
        Some("install-ddl") => Verb::InstallDdl,
        Some("export") => Verb::Export,
        _ => return Err(USAGE.to_string()),
    };
    let mut args = Args {
        verb,
        sqlite_dir: None,
        to: None,
        io_timeout_ms: None,
        secrets_json: None,
        user: "postgres".to_string(),
        domain: DOMAIN.to_string(),
        schema: String::new(),
        host: "127.0.0.1".to_string(),
        port: 5432,
        database: "corpus".to_string(),
        runs: 5,
    };
    let mut schema = false;
    while let Some(flag) = it.next() {
        let value = it
            .next()
            .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--sqlite-dir" => args.sqlite_dir = Some(PathBuf::from(value)),
            "--to" if verb == Verb::Export => args.to = Some(PathBuf::from(value)),
            "--io-timeout-ms" if verb != Verb::BenchReads => {
                args.io_timeout_ms = Some(
                    value
                        .parse()
                        .ok()
                        .filter(|n| (1..=MAX_IO_TIMEOUT_MS).contains(n))
                        .ok_or("--io-timeout-ms is not 1 to 86400000")?,
                );
            }
            "--secrets-json" => args.secrets_json = Some(PathBuf::from(value)),
            "--user" => args.user = value.clone(),
            "--domain" => args.domain = value.clone(),
            "--schema" => (args.schema, schema) = (value.clone(), true),
            "--host" => args.host = value.clone(),
            "--port" => args.port = value.parse().map_err(|_| "--port is not a port")?,
            "--database" => args.database = value.clone(),
            "--runs" => {
                args.runs = value
                    .parse()
                    .ok()
                    .filter(|n| (1..=100).contains(n))
                    .ok_or("--runs is not 1 to 100")?;
            }
            _ => return Err(format!("unknown argument {flag}\n{USAGE}")),
        }
    }
    let needed = match verb {
        Verb::Export => args.to.is_some(),
        _ => args.sqlite_dir.is_some(),
    };
    if !needed || (args.secrets_json.is_none() && args.password_user().is_some()) {
        return Err(USAGE.to_string());
    }
    if !ont_core::schema::valid_name(&args.user) {
        return Err("--user is not a role name".to_string());
    }
    if !ont_core::schema::valid_name(&args.domain) {
        return Err("--domain is not a domain name".to_string());
    }
    if !schema {
        args.schema = args.domain.clone();
    }
    if !ont_core::schema::valid_name(&args.schema) {
        return Err("--schema is not a schema name".to_string());
    }
    Ok(args)
}

impl Args {
    /// The SQLite store directory (`parse` makes sure of it where required).
    fn dir(&self) -> Result<&Path, String> {
        self.sqlite_dir.as_deref().ok_or_else(|| USAGE.to_string())
    }

    /// Whether `--host` is a socket directory (R35).
    fn socket(&self) -> bool {
        self.host.starts_with('/')
    }

    /// The role whose password the connection needs: `--user`, unless the
    /// host is a socket directory and the role is not `postgres`, which the
    /// server authenticates by peer.
    fn password_user(&self) -> Option<&str> {
        (!self.socket() || self.user == "postgres").then_some(self.user.as_str())
    }

    /// The reader role of the domain: `corpus_reader` for `corpus`, else none.
    fn reader_role(&self) -> Option<&'static str> {
        (self.domain == DOMAIN).then_some(READER_ROLE)
    }

    /// The store configuration of the one domain in its schema.
    fn store_config(&self, wire: PgConfig) -> Result<PgStoreConfig, String> {
        let domain = PgDomain {
            name: self.domain.clone(),
            pg_schema: self.schema.clone(),
            reader_role: self.reader_role().map(str::to_string),
        };
        PgStoreConfig::with_domains(wire, vec![domain])
            .map_err(|e| format!("the store configuration: {e}"))
    }
}

/// The passwords of `args.password_user()` (when there is one) and, when
/// `reader`, of the reader from the secrets file, which is read only when
/// one of them is asked for; no error names a password.
fn secrets(args: &Args, reader: bool) -> Result<(Option<Password>, Option<Password>), String> {
    let user = args.password_user();
    if user.is_none() && !reader {
        return Ok((None, None));
    }
    let path = args
        .secrets_json
        .as_ref()
        .ok_or_else(|| format!("the reader check of {READER_ROLE} needs --secrets-json"))?;
    let mut bytes = std::fs::read(path).map_err(|_| "the secrets file is unreadable")?;
    let parsed: Result<Value, _> = serde_json::from_slice(&bytes);
    bytes.iter_mut().for_each(|b| *b = 0);
    let value = parsed.map_err(|_| "the secrets file is not JSON")?;
    let get = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
            .map(Password::new)
            .ok_or_else(|| format!("the secrets file has no password of {name}"))
    };
    Ok((
        user.map(&get).transpose()?,
        if reader {
            Some(get(READER_ROLE)?)
        } else {
            None
        },
    ))
}

fn ms(start: Instant) -> f64 {
    (start.elapsed().as_secs_f64() * 1_000_000.0).round() / 1000.0
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    match v.len() {
        0 => 0.0,
        n if n % 2 == 1 => v[n / 2],
        n => ((v[n / 2 - 1] + v[n / 2]) / 2.0 * 1000.0).round() / 1000.0,
    }
}

fn same_cell(a: &SqlCell, b: &SqlCell) -> bool {
    match (a, b) {
        (SqlCell::Real(x), SqlCell::Real(y)) => {
            x == y || (x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1.0)
        }
        _ => a == b,
    }
}

/// Whether `returns` is a single-column scalar value whose column name
/// `ont::function::row_value` ignores (`Scalar` or `ValueType`).
fn is_scalar_return(returns: Option<&PropertyType>) -> bool {
    matches!(
        returns,
        Some(PropertyType::Scalar(_) | PropertyType::ValueType(_))
    )
}

fn same_rows(
    a: &Result<SelectRows, SelectRefusal>,
    b: &Result<SelectRows, SelectRefusal>,
    scalar_return: bool,
) -> bool {
    match (a, b) {
        (Ok(a), Ok(b)) => {
            let cols_ok = if scalar_return {
                a.columns.len() == 1 && b.columns.len() == 1
            } else {
                a.columns == b.columns
            };
            cols_ok
                && a.rows.len() == b.rows.len()
                && a.rows.iter().zip(&b.rows).all(|(x, y)| {
                    x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same_cell(p, q))
                })
        }
        (Err(a), Err(b)) => std::mem::discriminant(a) == std::mem::discriminant(b),
        _ => false,
    }
}

/// The values asked of one parameter: each live key of a referenced type
/// and one absent key, else one value of its base.
fn candidates(
    schema: &Schema,
    ty: &PropertyType,
    lite: &ont_sql::Snapshot,
) -> Result<Vec<Value>, String> {
    let base = match ty {
        PropertyType::Ref(r) => {
            if !schema.object_types.contains_key(&r.target) {
                return Ok(Vec::new());
            }
            let keys = lite
                .live_keys(&r.target, usize::MAX)
                .map_err(|e| format!("live keys of {}: {e}", r.target))?;
            return Ok(keys
                .iter()
                .map(String::as_str)
                .chain([ABSENT_KEY])
                .map(|k| json!({"object_type": r.target, "namespace": schema.namespace, "native_key": k}))
                .collect());
        }
        PropertyType::Scalar(s) => Some(*s),
        PropertyType::ValueType(v) => schema.value_types.get(&v.value_type).map(|d| d.base),
        _ => None,
    };
    Ok(match base {
        Some(ScalarType::Integer | ScalarType::Timestamp) => vec![json!(0)],
        Some(ScalarType::Boolean) => vec![json!(false)],
        Some(ScalarType::String | ScalarType::Date | ScalarType::Decimal) => vec![json!("")],
        None => Vec::new(),
    })
}

/// The argument maps of a function: none when no parameter is required,
/// then each candidate of each parameter with every other required one at
/// its first candidate.
fn argument_sets(
    schema: &Schema,
    def: &ont_core::schema::FunctionDef,
    lite: &ont_sql::Snapshot,
) -> Result<Vec<BTreeMap<String, Value>>, String> {
    let mut values = BTreeMap::new();
    for (name, p) in &def.parameters {
        values.insert(name.clone(), candidates(schema, &p.ty, lite)?);
    }
    let required: Vec<&String> = def
        .parameters
        .iter()
        .filter(|(_, p)| p.required)
        .map(|(n, _)| n)
        .collect();
    let mut sets = Vec::new();
    if required.is_empty() {
        sets.push(BTreeMap::new());
    }
    for (name, list) in &values {
        for v in list {
            let mut set = BTreeMap::new();
            for other in &required {
                if *other != name
                    && let Some(first) = values.get(*other).and_then(|l| l.first())
                {
                    set.insert((*other).clone(), first.clone());
                }
            }
            set.insert(name.clone(), v.clone());
            sets.push(set);
        }
    }
    Ok(sets)
}

fn side(r: &Reconciled, table: &str) -> u64 {
    r.tables.get(table).copied().unwrap_or(0)
}

fn reconcile_json(lite: &Reconciled, pg: &Reconciled) -> (Value, bool) {
    compared(lite, pg, "sqlite", "pg")
}

/// Both reconciliations side by side under the names `la` and `lb`, each
/// table, highest key and head digest with whether they are equal.
fn compared(lite: &Reconciled, pg: &Reconciled, la: &str, lb: &str) -> (Value, bool) {
    let mut ok = lite == pg;
    let tables: Map<String, Value> = lite
        .tables
        .keys()
        .chain(pg.tables.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|t| {
            let (a, b) = (side(lite, t), side(pg, t));
            (t.clone(), json!({la: a, lb: b, "equal": a == b}))
        })
        .collect();
    let sequences: Map<String, Value> = lite
        .sequences
        .keys()
        .chain(pg.sequences.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|c| {
            let (a, b) = (lite.sequences.get(c), pg.sequences.get(c));
            (c.clone(), json!({la: a, lb: b, "equal": a == b}))
        })
        .collect();
    let heads: Map<String, Value> = lite
        .heads
        .keys()
        .chain(pg.heads.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|t| {
            let a = lite.heads.get(t);
            let b = pg.heads.get(t);
            let show = |x: Option<&(u64, String)>| {
                x.map_or(Value::Null, |(n, d)| json!({"count": n, "sha256": d}))
            };
            (
                t.clone(),
                json!({la: show(a), lb: show(b), "equal": a == b}),
            )
        })
        .collect();
    ok &= lite.history_sha256 == pg.history_sha256;
    (
        json!({
            "tables": tables,
            "sequences": sequences,
            "heads": heads,
            "history_sha256": {la: lite.history_sha256, lb: pg.history_sha256, "equal": lite.history_sha256 == pg.history_sha256},
        }),
        ok,
    )
}

/// The reader's connection: SCRAM over TCP, on `127.0.0.1` and the same
/// port when `--host` is a socket directory, since the socket admits no
/// reader.
fn reader_wire(args: &Args, password: Password) -> PgConfig {
    let host = if args.socket() {
        "127.0.0.1"
    } else {
        args.host.as_str()
    };
    let mut config = PgConfig::new(host, args.port, READER_ROLE, &args.database);
    config.password = Some(password);
    config.application_name = "ont-pg-corpus".to_string();
    config
}

/// The reader's rights: the view answers, each base table is SQLSTATE 42501.
fn reader_check(args: &Args, password: Password) -> (Value, bool) {
    let config = reader_wire(args, password);
    let mut conn = match PgConn::connect(&config) {
        Ok(c) => c,
        Err(e) => {
            return (
                json!({"role": READER_ROLE, "connect": e.to_string()}),
                false,
            );
        }
    };
    let s = quoted(&args.schema);
    let view = quoted(&pg_ident(READER_VIEW));
    let mut out = Map::new();
    out.insert("role".into(), json!(READER_ROLE));
    let read = conn.query(&format!("SELECT count(*) FROM {s}.{view}"), &[]);
    let mut ok = read.is_ok();
    out.insert(
        READER_VIEW.into(),
        match read {
            Ok(_) => json!("ok"),
            Err(e) => json!(e.sqlstate.unwrap_or_else(|| e.code.to_string())),
        },
    );
    for table in READER_DENIED {
        let answer = match conn.query(&format!("SELECT 1 FROM {s}.{table} LIMIT 1"), &[]) {
            Ok(_) => "readable".to_string(),
            Err(e) => e.sqlstate.unwrap_or_else(|| e.code.to_string()),
        };
        ok &= answer == "42501";
        out.insert(table.into(), json!(answer));
    }
    (Value::Object(out), ok)
}

/// The derived indexes and statistics objects the catalog holds.
fn derived_check(
    conn: &mut PgConn,
    schema: &Schema,
    pg_schema: &str,
) -> Result<(Value, bool), String> {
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

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn load_1m() -> Value {
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|t| {
            t.split_whitespace()
                .next()
                .and_then(|v| v.parse::<f64>().ok())
        })
        .map_or(Value::Null, |v| json!(v))
}

/// Run each function's argument sets on both sides `runs` times: equal
/// answers on the first run, the median of each side's total time.
fn bench_functions(
    schema: &Schema,
    lite: &ont_sql::Snapshot,
    pg: &ont_pg::PgSnapshot,
    runs: usize,
) -> Result<(Value, bool), String> {
    let now = now_secs();
    let mut out = Map::new();
    let mut ok = true;
    for (name, def) in &schema.functions {
        if def.kind != FunctionKind::Sql {
            continue;
        }
        let sets = argument_sets(schema, def, lite)?;
        let scalar_return = is_scalar_return(def.returns.as_ref());
        let (mut tl, mut tp) = (Vec::new(), Vec::new());
        let mut mismatches = 0usize;
        let mut first: Option<String> = None;
        for run in 0..runs {
            let start = Instant::now();
            let a: Vec<_> = sets
                .iter()
                .map(|s| lite.run_select(schema, def, s, now))
                .collect();
            tl.push(ms(start));
            let start = Instant::now();
            let b: Vec<_> = sets
                .iter()
                .map(|s| pg.run_select(schema, def, s, now))
                .collect();
            tp.push(ms(start));
            if run == 0 {
                for (i, (x, y)) in a.iter().zip(&b).enumerate() {
                    if !same_rows(x, y, scalar_return) {
                        mismatches += 1;
                        if first.is_none() {
                            first = Some(format!(
                                "arguments {}: sqlite {:?} pg {:?}",
                                Value::Object(sets[i].clone().into_iter().collect()),
                                x.as_ref().map(|r| r.rows.len()),
                                y.as_ref().map(|r| r.rows.len())
                            ));
                        }
                    }
                }
            }
        }
        ok &= mismatches == 0;
        out.insert(
            name.clone(),
            json!({
                "calls": sets.len(),
                "equal": mismatches == 0,
                "mismatches": mismatches,
                "first_mismatch": first,
                "sqlite_median_ms": median(tl),
                "pg_median_ms": median(tp),
            }),
        );
    }
    Ok((Value::Object(out), ok))
}

/// `read` on both sides `runs` times: equal answers on the first run and
/// the median of each side's time.
fn both<T: PartialEq>(
    runs: usize,
    lite: &ont_sql::Snapshot,
    pg: &ont_pg::PgSnapshot,
    read: impl Fn(&dyn DomainRead) -> T,
) -> (bool, f64, f64) {
    let (mut tl, mut tp) = (Vec::new(), Vec::new());
    let mut equal = true;
    for run in 0..runs {
        let start = Instant::now();
        let a = read(lite);
        tl.push(ms(start));
        let start = Instant::now();
        let b = read(pg);
        tp.push(ms(start));
        if run == 0 {
            equal = a == b;
        }
    }
    (equal, median(tl), median(tp))
}

/// Every head key (a retracted one too) of every object type of the SQLite
/// snapshot, in type then key order.
fn head_keys(schema: &Schema, lite: &ont_sql::Snapshot) -> Result<Vec<(String, String)>, String> {
    let mut keys: Vec<(String, String)> = Vec::new();
    for t in schema.object_types.keys() {
        let mut after: Option<String> = None;
        loop {
            let page = lite
                .scan_heads(t, after.as_deref(), PAGE)
                .map_err(|e| format!("scan heads of {t}: {e}"))?;
            let Some(last) = page.last() else { break };
            after = Some(last.key.clone());
            keys.extend(page.iter().map(|h| (t.clone(), h.key.clone())));
            if page.len() < PAGE {
                break;
            }
        }
    }
    Ok(keys)
}

/// `head` of every key of every type, and every page of every
/// `object_<type>`, on both sides `runs` times.
fn bench_reads(
    schema: &Schema,
    lite: &ont_sql::Snapshot,
    pg: &ont_pg::PgSnapshot,
    runs: usize,
) -> Result<(Value, bool), String> {
    let keys = head_keys(schema, lite)?;
    let heads = |snap: &dyn DomainRead| -> Vec<Result<Option<Head>, Refusal>> {
        keys.iter().map(|(t, k)| snap.head(t, k)).collect()
    };
    let pages = |snap: &dyn DomainRead| -> Vec<Result<Vec<ObjectViewRow>, Refusal>> {
        let mut out = Vec::new();
        for t in schema.object_types.keys() {
            let mut after: Option<String> = None;
            loop {
                let page = snap.object_view_page(t, after.as_deref(), PAGE);
                let next = match &page {
                    Ok(rows) if rows.len() == PAGE => rows.last().map(|r| r.key.clone()),
                    _ => None,
                };
                out.push(page);
                match next {
                    Some(key) => after = Some(key),
                    None => break,
                }
            }
        }
        out
    };
    let mut out = Map::new();
    let (equal, tl, tp) = both(runs, lite, pg, heads);
    out.insert(
        "head".to_string(),
        json!({"calls": keys.len(), "equal": equal, "sqlite_median_ms": tl, "pg_median_ms": tp}),
    );
    let mut ok = equal;
    let (equal, tl, tp) = both(runs, lite, pg, pages);
    out.insert(
        "object_view_page".to_string(),
        json!({"calls": schema.object_types.len(), "equal": equal, "sqlite_median_ms": tl, "pg_median_ms": tp}),
    );
    ok &= equal;
    Ok((Value::Object(out), ok))
}

/// The head and history row of each key by `head` then `head_row`: two
/// reads a key.
fn heads_by_loop(snap: &dyn DomainRead, keys: &[(String, String)]) -> Vec<HeadWithRow> {
    keys.iter()
        .map(|(t, k)| match snap.head(t, k) {
            Ok(Some(head)) => snap.head_row(&head).map(|row| Some((head, row))),
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        })
        .collect()
}

/// The same answers by `heads_by_keys`, `HEADS_BY_KEYS_MAX` keys a call; a
/// refused call answers its refusal in each of its slots.
fn heads_by_batch(snap: &dyn DomainRead, keys: &[(String, String)]) -> Vec<HeadWithRow> {
    let mut out = Vec::with_capacity(keys.len());
    for chunk in keys.chunks(HEADS_BY_KEYS_MAX) {
        let pairs: Vec<(&str, &str)> = chunk
            .iter()
            .map(|(t, k)| (t.as_str(), k.as_str()))
            .collect();
        match snap.heads_by_keys(&pairs) {
            Ok(answers) => out.extend(answers),
            Err(e) => out.extend(chunk.iter().map(|_| Err(e.clone()))),
        }
    }
    out
}

/// The median time of `runs` calls of `read` and the first call's answer.
fn timed<T>(runs: usize, read: impl Fn() -> T) -> (f64, T) {
    let start = Instant::now();
    let first = read();
    let mut times = vec![ms(start)];
    for _ in 1..runs {
        let start = Instant::now();
        drop(std::hint::black_box(read()));
        times.push(ms(start));
    }
    (median(times), first)
}

/// The connection settings of `--user` on the arguments' server; no
/// password over a socket directory as a role other than `postgres`.
fn wire(args: &Args, password: Option<Password>) -> PgConfig {
    let mut wire = PgConfig::new(&args.host, args.port, &args.user, &args.database);
    wire.password = password;
    wire.application_name = "ont-pg-corpus".to_string();
    wire
}

/// The settings of the copy connection of `sync-and-bench` (R30): those
/// of `wire` with the socket timeout of `--io-timeout-ms`, else none, since
/// the `ANALYZE` after the copy's `COMMIT` may take minutes. The store's
/// connections and the reader's keep their timeout.
fn copy_wire(wire: &PgConfig, io_timeout_ms: Option<u64>) -> PgConfig {
    let mut copy = wire.clone();
    copy.io_timeout = io_timeout_ms.map(Duration::from_millis);
    copy
}

/// The settings of the one connection of `install-ddl` and `export` (R41,
/// R42): those of `wire` with the socket timeout of `--io-timeout-ms`, else
/// the default of `PgConfig::new`.
fn own_wire(wire: &PgConfig, io_timeout_ms: Option<u64>) -> PgConfig {
    let mut own = wire.clone();
    if let Some(ms) = io_timeout_ms {
        own.io_timeout = Some(Duration::from_millis(ms));
    }
    own
}

/// `install-ddl` (R42): the statements of `install_ddl` of the domain's
/// schema (of the SQLite store) into `--schema`, which must not exist, in
/// one transaction under `lock_timeout`, timed.
fn run_install_ddl(args: &Args) -> Result<bool, String> {
    let (password, _) = secrets(args, false)?;
    let lite_store = ont_sql::Store::open_read_only(args.dir()?)
        .map_err(|e| format!("cannot open the SQLite store: {e}"))?;
    let schema = lite_store
        .schema_set()
        .schema(&args.domain)
        .cloned()
        .ok_or_else(|| format!("the SQLite store has no domain {}", args.domain))?;
    let ddl = install_ddl(&schema, &args.schema, args.reader_role())
        .map_err(|e| format!("the DDL: {e}"))?;
    let mut conn = PgConn::connect(&own_wire(&wire(args, password), args.io_timeout_ms))
        .map_err(|e| format!("cannot connect to PostgreSQL: {e}"))?;
    let start = Instant::now();
    let installed = (|| {
        conn.batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")
            .map_err(|e| format!("install: {e}"))?;
        conn.batch_execute(&format!("SET LOCAL lock_timeout = {LOCK_TIMEOUT_MS}"))
            .map_err(|e| format!("install: {e}"))?;
        let rows = conn
            .query(
                "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = $1",
                &[PgParam::text(&args.schema)],
            )
            .map_err(|e| format!("install: {e}"))?;
        if rows.rows.first().and_then(|r| r.get(0)) != Some("0") {
            return Err(format!("the schema {} exists", args.schema));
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
    let summary = json!({
        "ok": true,
        "domain": args.domain,
        "schema": args.schema,
        "statements": ddl.len(),
        "ms": ms(start),
        "load_1m": load_1m(),
    });
    println!("{summary}");
    Ok(true)
}

/// The path of a sidecar of `path`.
fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn remove_with_sidecars(path: &Path) {
    let _ = std::fs::remove_file(path);
    for s in SIDECARS {
        let _ = std::fs::remove_file(sidecar(path, s));
    }
}

/// The read-write connection of the new file, in WAL mode as `ont_sql`
/// keeps a domain file.
fn open_export(path: &Path) -> Result<ont_sql::rusqlite::Connection, String> {
    use ont_sql::rusqlite::{Connection, OpenFlags};
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let conn =
        Connection::open_with_flags(path, flags).map_err(|e| format!("the new file: {e}"))?;
    conn.execute_batch("PRAGMA page_size=16384;")
        .map_err(|e| format!("the new file: {e}"))?;
    let mode: String = conn
        .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
        .map_err(|e| format!("the new file: {e}"))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err("the new file is not in WAL mode".to_string());
    }
    conn.execute_batch("PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;")
        .map_err(|e| format!("the new file: {e}"))?;
    Ok(conn)
}

/// The pin of the latest install of the new file, its bytes checked as
/// installed bytes.
fn own_pin(path: &Path) -> Result<ont_core::schema::SchemaPin, String> {
    let conn = open_export(path)?;
    let bytes: Vec<u8> = conn
        .query_row(
            "SELECT bytes FROM schema_installs ORDER BY version DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .map_err(|_| "the export has no schema install".to_string())?;
    Schema::check_installed_bytes(&bytes, &BTreeSet::new())
        .map(|c| c.pin().clone())
        .map_err(|_| "the export's schema install does not check".to_string())
}

/// `export` (R41): `--to` must not exist (nor a sidecar of it); it is made
/// with mode 0600, filled by `export_domain` from `--schema` in one
/// `REPEATABLE READ READ ONLY` transaction, opened as `ont_sql` opens a
/// copy (`verify_copy`, with the pin of `--sqlite-dir`'s domain when given,
/// else of its own latest install) and reconciled against the PostgreSQL
/// side and, with `--sqlite-dir`, against the source file. A failure
/// removes the file; a difference keeps it and exits 1.
fn run_export(args: &Args) -> Result<bool, String> {
    let to = args.to.clone().ok_or_else(|| USAGE.to_string())?;
    if std::fs::symlink_metadata(&to).is_ok()
        || SIDECARS
            .iter()
            .any(|s| std::fs::symlink_metadata(sidecar(&to, s)).is_ok())
    {
        return Err(format!("--to {} exists", to.display()));
    }
    let (password, _) = secrets(args, false)?;
    let source = match &args.sqlite_dir {
        Some(dir) => {
            let store = ont_sql::Store::open_read_only(dir)
                .map_err(|e| format!("cannot open the SQLite store: {e}"))?;
            let pin = store
                .schema_set()
                .pin(&args.domain)
                .cloned()
                .ok_or_else(|| format!("the SQLite store has no domain {}", args.domain))?;
            let snapshot = store
                .snapshot(&args.domain)
                .map_err(|e| format!("SQLite snapshot: {e}"))?;
            let sums =
                reconcile_sqlite(snapshot.connection()).map_err(|e| format!("SQLite sums: {e}"))?;
            Some((pin, sums))
        }
        None => None,
    };
    let mut conn = PgConn::connect(&own_wire(&wire(args, password), args.io_timeout_ms))
        .map_err(|e| format!("cannot connect to PostgreSQL: {e}"))?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&to)
        .map_err(|e| format!("cannot make --to {}: {e}", to.display()))?;
    let start = Instant::now();
    let exported = (|| {
        let mut lite = open_export(&to)?;
        let (rows, pg_sums) = export_domain(&mut conn, &args.schema, &mut lite)
            .map_err(|e| format!("export: {e}"))?;
        lite.close()
            .map_err(|_| "the new file does not close".to_string())?;
        let export_ms = ms(start);
        let start = Instant::now();
        let pin = match &source {
            Some((pin, _)) => pin.clone(),
            None => own_pin(&to)?,
        };
        let pin_ok = match ont_sql::verify_copy(&to, &pin) {
            Ok(()) => true,
            Err(e) if e.code == "backup_pin_mismatch" => false,
            Err(e) => return Err(format!("the export does not open as a domain file: {e}")),
        };
        let lite = open_export(&to)?;
        let sums = reconcile_sqlite(&lite).map_err(|e| format!("export sums: {e}"))?;
        drop(lite);
        Ok((rows, pg_sums, export_ms, ms(start), pin, pin_ok, sums))
    })();
    let (rows, pg_sums, export_ms, verify_ms, pin, pin_ok, sums) = match exported {
        Ok(v) => v,
        Err(e) => {
            remove_with_sidecars(&to);
            return Err(e);
        }
    };
    let (reconcile, reconcile_ok) = compared(&sums, &pg_sums, "sqlite", "pg");
    let (from_source, source_ok) = match &source {
        Some((_, source_sums)) => {
            let (v, ok) = compared(source_sums, &sums, "source", "export");
            (v, ok)
        }
        None => (Value::Null, true),
    };
    let ok = pin_ok && reconcile_ok && source_ok;
    let summary = json!({
        "ok": ok,
        "domain": args.domain,
        "schema": args.schema,
        "to": to.display().to_string(),
        "pin": {"domain": pin.domain, "version": pin.version, "sha256": pin.sha256, "equal": pin_ok},
        "rows": rows,
        "export_ms": export_ms,
        "verify_ms": verify_ms,
        "reconcile": reconcile,
        "source": from_source,
        "load_1m": load_1m(),
    });
    println!("{summary}");
    Ok(ok)
}

/// `bench-reads` (R32): no DDL, `TRUNCATE`, `INSERT` or `COPY`; both
/// stores are only read, PostgreSQL in a read-only snapshot.
fn run_bench_reads(args: &Args) -> Result<bool, String> {
    let (password, _) = secrets(args, false)?;
    let lite_store = ont_sql::Store::open_read_only(args.dir()?)
        .map_err(|e| format!("cannot open the SQLite store: {e}"))?;
    let schema = lite_store
        .schema_set()
        .schema(&args.domain)
        .cloned()
        .ok_or_else(|| format!("the SQLite store has no domain {}", args.domain))?;
    let lite = lite_store
        .snapshot(&args.domain)
        .map_err(|e| format!("SQLite snapshot: {e}"))?;
    let keys = head_keys(&schema, &lite)?;
    let config = args.store_config(wire(args, password))?;
    let store =
        PgStore::open(config).map_err(|e| format!("cannot open the PostgreSQL store: {e}"))?;
    let pg = store
        .snapshot(&args.domain)
        .map_err(|e| format!("PostgreSQL snapshot: {e}"))?;
    let (lite_loop_ms, lite_loop) = timed(args.runs, || heads_by_loop(&lite, &keys));
    let (lite_batch_ms, lite_batch) = timed(args.runs, || heads_by_batch(&lite, &keys));
    let (pg_loop_ms, pg_loop) = timed(args.runs, || heads_by_loop(&pg, &keys));
    let (pg_batch_ms, pg_batch) = timed(args.runs, || heads_by_batch(&pg, &keys));
    let equal = [&lite_batch, &pg_loop, &pg_batch]
        .iter()
        .all(|answer| **answer == lite_loop);
    if !equal {
        // The first key whose answers differ, named on standard error.
        let at = (0..keys.len()).find(|&i| {
            let a = lite_loop.get(i);
            a != lite_batch.get(i) || a != pg_loop.get(i) || a != pg_batch.get(i)
        });
        if let Some((t, k)) = at.and_then(|i| keys.get(i)) {
            eprintln!("ont-pg-corpus: the answers of {t} {k} differ");
        }
    }
    let summary = json!({
        "domain": args.domain,
        "sqlite": {"loop_ms": lite_loop_ms, "batch_ms": lite_batch_ms},
        "pg": {"loop_ms": pg_loop_ms, "batch_ms": pg_batch_ms},
        "keys": keys.len(),
        "equal": equal,
        "load_1m": load_1m(),
    });
    println!("{summary}");
    Ok(equal)
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{v:.1}")
    } else {
        format!("{v}")
    }
}

fn finite_non_neg(obj: &Map<String, Value>, field: &str, entry_label: &str) -> Result<f64, String> {
    let val = obj
        .get(field)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("{entry_label}: missing or non-numeric {field}"))?;
    if !val.is_finite() || val < 0.0 {
        return Err(format!("{entry_label}: {field} must be finite and >= 0"));
    }
    Ok(val)
}

fn eval_gate_group(
    group: &Map<String, Value>,
    kind: &str,
    factor: f64,
    floor_ms: f64,
    results: &mut Vec<Value>,
    failures: &mut Vec<Value>,
) -> Result<(usize, usize), String> {
    let mut names: Vec<&String> = group.keys().collect();
    names.sort();
    let (mut passed, mut failed) = (0usize, 0usize);
    for name in names {
        let label = format!("{kind}.{name}");
        let entry = group[name]
            .as_object()
            .ok_or_else(|| format!("{label}: entry must be an object"))?;
        let equal = entry
            .get("equal")
            .and_then(Value::as_bool)
            .ok_or_else(|| format!("{label}: missing or non-boolean equal"))?;
        let sqlite_median_ms = finite_non_neg(entry, "sqlite_median_ms", &label)?;
        let pg_median_ms = finite_non_neg(entry, "pg_median_ms", &label)?;
        let calls = match entry.get("calls") {
            None => None,
            Some(v) => Some(
                v.as_u64()
                    .ok_or_else(|| format!("{label}: calls must be an integer"))?,
            ),
        };
        let threshold_ms = (factor * sqlite_median_ms).max(sqlite_median_ms + floor_ms);
        let ok = equal && pg_median_ms <= threshold_ms;
        let reason = if !equal {
            json!("not_equal")
        } else if pg_median_ms > threshold_ms {
            json!("over_threshold")
        } else {
            Value::Null
        };
        let mut rec = Map::new();
        rec.insert("name".into(), json!(name));
        rec.insert("kind".into(), json!(kind));
        if let Some(c) = calls {
            rec.insert("calls".into(), json!(c));
        }
        rec.insert("ok".into(), json!(ok));
        rec.insert("equal".into(), json!(equal));
        rec.insert("sqlite_median_ms".into(), json!(sqlite_median_ms));
        rec.insert("pg_median_ms".into(), json!(pg_median_ms));
        rec.insert("threshold_ms".into(), json!(threshold_ms));
        rec.insert("reason".into(), reason);
        let rec = Value::Object(rec);
        if ok {
            passed += 1;
        } else {
            failed += 1;
            failures.push(rec.clone());
        }
        results.push(rec);
    }
    Ok((passed, failed))
}

fn eval_bench_gate(raw: &str, args: &GateArgs) -> Result<(Value, bool), String> {
    let doc: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid JSON: {e}").replace('\n', " "))?;
    let root = doc
        .as_object()
        .ok_or("input JSON must be an object".to_string())?;
    let functions = root
        .get("functions")
        .and_then(Value::as_object)
        .ok_or("input JSON missing object field functions".to_string())?;
    if functions.is_empty() {
        return Err("input JSON functions object is empty".to_string());
    }
    let mut results = Vec::new();
    let mut failures = Vec::new();
    let (mut passed, mut failed) = eval_gate_group(
        functions,
        "function",
        args.factor,
        args.floor_ms,
        &mut results,
        &mut failures,
    )?;
    if args.include_reads {
        let reads = root
            .get("reads")
            .and_then(Value::as_object)
            .ok_or("input JSON missing object field reads".to_string())?;
        for required in ["head", "object_view_page"] {
            if !reads.contains_key(required) {
                return Err(format!("input JSON reads missing required key {required}"));
            }
        }
        let (rp, rf) = eval_gate_group(
            reads,
            "read",
            args.factor,
            args.floor_ms,
            &mut results,
            &mut failures,
        )?;
        passed += rp;
        failed += rf;
    }
    let ok = failed == 0;
    let formula = format!(
        "pg_median_ms <= max({} * sqlite_median_ms, sqlite_median_ms + {})",
        fmt_num(args.factor),
        fmt_num(args.floor_ms)
    );
    Ok((
        json!({
            "ok": ok,
            "formula": formula,
            "factor": args.factor,
            "floor_ms": args.floor_ms,
            "include_reads": args.include_reads,
            "checked": passed + failed,
            "passed": passed,
            "failed": failed,
            "failures": failures,
            "results": results,
        }),
        ok,
    ))
}

fn run_bench_gate(args: &GateArgs) -> Result<bool, String> {
    let raw = if args.input == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("cannot read stdin: {}", e.kind()))?;
        buf
    } else {
        std::fs::read_to_string(&args.input)
            .map_err(|e| format!("cannot read {}: {}", args.input, e.kind()))?
    };
    let (summary, ok) = eval_bench_gate(&raw, args)?;
    println!("{summary}");
    Ok(ok)
}

fn run_ddl_verb(argv: &[String]) -> Option<Result<bool, String>> {
    let verb = argv.first()?.as_str();
    if matches!(verb, "help" | "--help" | "-h") {
        println!("{USAGE}");
        return Some(Ok(true));
    }
    if !matches!(
        verb,
        "check-ddl" | "refresh-ddl" | "rollback-ddl" | "reconcile-indexes"
    ) {
        return None;
    }
    Some(run_ddl_verb_inner(verb, &argv[1..]))
}

fn run_ddl_verb_inner(verb: &str, rest: &[String]) -> Result<bool, String> {
    use ont_pg::{
        CheckOptions, DdlTarget, ReconcileOptions, RefreshOptions, RollbackOptions, RollbackReason,
        check_ddl, load_verified_backup, reconcile_engine_indexes_online, refresh_ddl,
        rollback_ddl,
    };
    let mut sock: Option<String> = None;
    let mut port: u16 = 5432;
    let mut db: Option<String> = None;
    let mut user: Option<String> = None;
    let mut pg_schema: Option<String> = None;
    let mut domain: Option<String> = None;
    let mut reader_role: Option<String> = None;
    let mut expect_legacy = false;
    let mut verified_backup: Option<PathBuf> = None;
    let mut mode = "phased".to_string();
    let mut batch_size: usize = 200;
    let mut batch_sleep_ms: u64 = 0;
    let mut lock_timeout_ms: u64 = 5_000;
    let mut allow_unverified_restore = false;
    let mut clear_rollback_hold = false;
    let mut target_name = "legacy-fields-v0".to_string();
    let mut reason: Option<RollbackReason> = None;
    let mut drop_column = false;
    let mut dry_run = false;

    let mut i = 0;
    let inv_arg = |msg: String| -> String {
        println!(
            "{}",
            json!({"status":"refused","code":"invalid_argument","message":msg})
        );
        format!("invalid_argument: {msg}")
    };
    let next_val = |i: &mut usize, flag: &str| -> Result<String, String> {
        *i += 1;
        let v = rest
            .get(*i)
            .ok_or_else(|| inv_arg(format!("missing value for {flag}")))?;
        if v.starts_with("--") {
            return Err(inv_arg(format!("missing value for {flag}")));
        }
        Ok(v.clone())
    };
    while i < rest.len() {
        match rest[i].as_str() {
            "--pg-socket-dir" => sock = Some(next_val(&mut i, "--pg-socket-dir")?),
            "--pg-port" => {
                let v = next_val(&mut i, "--pg-port")?;
                port = v
                    .parse::<u16>()
                    .ok()
                    .filter(|p| *p >= 1)
                    .ok_or_else(|| inv_arg(format!("invalid --pg-port: {v}")))?;
            }
            "--pg-database" => db = Some(next_val(&mut i, "--pg-database")?),
            "--pg-user" => user = Some(next_val(&mut i, "--pg-user")?),
            "--pg-schema" => pg_schema = Some(next_val(&mut i, "--pg-schema")?),
            "--domain" => domain = Some(next_val(&mut i, "--domain")?),
            "--reader-role" => reader_role = Some(next_val(&mut i, "--reader-role")?),
            "--expect-legacy" => {
                if verb != "check-ddl" {
                    return Err(inv_arg(format!(
                        "--expect-legacy is only valid for check-ddl, not {verb}"
                    )));
                }
                expect_legacy = true;
            }
            "--verified-backup" => {
                if matches!(verb, "check-ddl" | "reconcile-indexes") {
                    return Err(inv_arg(format!(
                        "--verified-backup is not valid for {verb}"
                    )));
                }
                verified_backup = Some(PathBuf::from(next_val(&mut i, "--verified-backup")?))
            }
            "--mode" => {
                if verb != "refresh-ddl" {
                    return Err(inv_arg(format!(
                        "--mode is only valid for refresh-ddl, not {verb}"
                    )));
                }
                mode = next_val(&mut i, "--mode")?;
            }
            "--batch-size" => {
                if verb != "refresh-ddl" {
                    return Err(inv_arg(format!(
                        "--batch-size is only valid for refresh-ddl, not {verb}"
                    )));
                }
                let v = next_val(&mut i, "--batch-size")?;
                batch_size = v
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=5_000).contains(n))
                    .ok_or_else(|| inv_arg(format!("invalid --batch-size: {v}")))?;
            }
            "--batch-sleep-ms" => {
                if verb != "refresh-ddl" {
                    return Err(inv_arg(format!(
                        "--batch-sleep-ms is only valid for refresh-ddl, not {verb}"
                    )));
                }
                let v = next_val(&mut i, "--batch-sleep-ms")?;
                batch_sleep_ms = v
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n <= 5_000)
                    .ok_or_else(|| inv_arg(format!("invalid --batch-sleep-ms: {v}")))?;
            }
            "--lock-timeout-ms" => {
                if matches!(verb, "check-ddl" | "reconcile-indexes") {
                    return Err(inv_arg(format!(
                        "--lock-timeout-ms is not valid for {verb}"
                    )));
                }
                let v = next_val(&mut i, "--lock-timeout-ms")?;
                lock_timeout_ms = v
                    .parse::<u64>()
                    .ok()
                    .filter(|n| (100..=60_000).contains(n))
                    .ok_or_else(|| inv_arg(format!("invalid --lock-timeout-ms: {v}")))?;
            }
            "--allow-unverified-restore" => {
                if verb != "refresh-ddl" {
                    return Err(inv_arg(format!(
                        "--allow-unverified-restore is only valid for refresh-ddl, not {verb}"
                    )));
                }
                allow_unverified_restore = true;
            }
            "--clear-rollback-hold" => {
                if verb != "refresh-ddl" {
                    return Err(inv_arg(format!(
                        "--clear-rollback-hold is only valid for refresh-ddl, not {verb}"
                    )));
                }
                clear_rollback_hold = true;
            }
            "--target" => {
                if verb != "rollback-ddl" {
                    return Err(inv_arg(format!(
                        "--target is only valid for rollback-ddl, not {verb}"
                    )));
                }
                target_name = next_val(&mut i, "--target")?;
            }
            "--reason" => {
                if verb != "rollback-ddl" {
                    return Err(inv_arg(format!(
                        "--reason is only valid for rollback-ddl, not {verb}"
                    )));
                }
                let v = next_val(&mut i, "--reason")?;
                reason = Some(RollbackReason::parse_cli(&v).ok_or_else(|| {
                    inv_arg(format!(
                        "invalid --reason: {v} (expected operator or pack-upgrade)"
                    ))
                })?);
            }
            "--drop-column" => {
                if verb != "rollback-ddl" {
                    return Err(inv_arg(format!(
                        "--drop-column is only valid for rollback-ddl, not {verb}"
                    )));
                }
                drop_column = true;
            }
            "--dry-run" => {
                if matches!(verb, "check-ddl" | "reconcile-indexes") {
                    return Err(inv_arg(format!("--dry-run is not valid for {verb}")));
                }
                dry_run = true;
            }
            other => return Err(inv_arg(format!("unknown option for {verb}: {other}"))),
        }
        i += 1;
    }
    if verb == "rollback-ddl"
        && reason.unwrap_or_default() == RollbackReason::Operator
        && verified_backup.is_some()
    {
        return Err(inv_arg(
            "--verified-backup is only valid with --reason pack-upgrade on rollback-ddl"
                .to_string(),
        ));
    }
    let sock = sock.ok_or_else(|| inv_arg("missing --pg-socket-dir".to_string()))?;
    let db = db.ok_or_else(|| inv_arg("missing --pg-database".to_string()))?;
    let user = user.ok_or_else(|| inv_arg("missing --pg-user".to_string()))?;
    let pg_schema = pg_schema.ok_or_else(|| inv_arg("missing --pg-schema".to_string()))?;
    let domain = domain.unwrap_or_else(|| pg_schema.clone());
    let target = DdlTarget {
        config: PgConfig::new(&sock, port, &user, &db),
        domain,
        pg_schema,
        reader_role,
    };
    let res = match verb {
        "check-ddl" => check_ddl(&target, &CheckOptions { expect_legacy }),
        "reconcile-indexes" => {
            reconcile_engine_indexes_online(&target, ReconcileOptions::from_env())
        }
        "refresh-ddl" => {
            let backup = match verified_backup.as_deref() {
                Some(p) => Some(load_verified_backup(p).map_err(|e| {
                    println!(
                        "{}",
                        json!({"status":"refused","code":e.code,"message":e.message})
                    );
                    format!("{}: {}", e.code, e.message)
                })?),
                None => None,
            };
            refresh_ddl(
                &target,
                &RefreshOptions {
                    mode,
                    batch_size,
                    batch_sleep_ms,
                    lock_timeout_ms,
                    allow_unverified_restore,
                    clear_rollback_hold,
                    dry_run,
                    now_epoch_secs: None,
                },
                backup.as_ref(),
            )
        }
        "rollback-ddl" => {
            let reason = reason.unwrap_or_default();
            if reason == RollbackReason::Operator && verified_backup.is_some() {
                return Err(
                    "--verified-backup is only valid with --reason pack-upgrade on rollback-ddl"
                        .to_string(),
                );
            }
            let backup = match verified_backup.as_deref() {
                Some(p) => Some(load_verified_backup(p).map_err(|e| {
                    println!(
                        "{}",
                        json!({"status":"refused","code":e.code,"message":e.message})
                    );
                    format!("{}: {}", e.code, e.message)
                })?),
                None => None,
            };
            rollback_ddl(
                &target,
                &RollbackOptions {
                    target: target_name,
                    reason,
                    drop_column,
                    lock_timeout_ms,
                    dry_run,
                    now_epoch_secs: None,
                },
                backup.as_ref(),
            )
        }
        _ => return Err(format!("unknown verb: {verb}")),
    };
    match res {
        Ok(payload) => {
            println!("{payload}");
            Ok(true)
        }
        Err(e) => {
            println!(
                "{}",
                json!({"status":"refused","code":e.code,"message":e.message})
            );
            Err(format!("{}: {}", e.code, e.message))
        }
    }
}

fn run(argv: &[String]) -> Result<bool, String> {
    if let Some(res) = run_ddl_verb(argv) {
        return res;
    }
    let args = match parse_cli(argv)? {
        Parsed::Gate(gate) => return run_bench_gate(&gate),
        Parsed::Db(args) => args,
    };
    match args.verb {
        Verb::BenchReads => return run_bench_reads(&args),
        Verb::InstallDdl => return run_install_ddl(&args),
        Verb::Export => return run_export(&args),
        Verb::SyncAndBench => {}
    }
    let reader_role = args.reader_role();
    let (password, reader) = secrets(&args, reader_role.is_some())?;
    let lite_store = ont_sql::Store::open_read_only(args.dir()?)
        .map_err(|e| format!("cannot open the SQLite store: {e}"))?;
    let set = lite_store.schema_set();
    let pin = set
        .pin(&args.domain)
        .cloned()
        .ok_or_else(|| format!("the SQLite store has no domain {}", args.domain))?;
    let schema = set
        .schema(&args.domain)
        .cloned()
        .ok_or_else(|| format!("no schema of the domain {}", args.domain))?;
    let lite = lite_store
        .snapshot(&args.domain)
        .map_err(|e| format!("SQLite snapshot: {e}"))?;

    let wire = wire(&args, password);
    let mut conn = PgConn::connect(&copy_wire(&wire, args.io_timeout_ms))
        .map_err(|e| format!("cannot connect to PostgreSQL: {e}"))?;
    let start = Instant::now();
    let copied = copy_domain(
        &mut conn,
        lite.connection(),
        &schema,
        &args.schema,
        reader_role,
    )
    .map_err(|e| format!("copy: {e}"))?;
    let copy_ms = ms(start);
    let start = Instant::now();
    let lite_sums = reconcile_sqlite(lite.connection()).map_err(|e| format!("SQLite sums: {e}"))?;
    let pg_sums =
        reconcile_pg(&mut conn, &args.schema).map_err(|e| format!("PostgreSQL sums: {e}"))?;
    let reconcile_ms = ms(start);
    let (sums, sums_ok) = reconcile_json(&lite_sums, &pg_sums);

    let config = args.store_config(wire)?;
    let store =
        PgStore::open(config).map_err(|e| format!("cannot open the PostgreSQL store: {e}"))?;
    let pin_ok = store.schema_set().pin(&args.domain) == Some(&pin);
    let pg = store
        .snapshot(&args.domain)
        .map_err(|e| format!("PostgreSQL snapshot: {e}"))?;
    let (functions, functions_ok) = bench_functions(&schema, &lite, &pg, args.runs)?;
    let (reads, reads_ok) = bench_reads(&schema, &lite, &pg, args.runs)?;
    drop(pg);
    // A domain without a reader role has no reader to check: `reader: null`.
    let (reader_rights, reader_ok) = match reader {
        Some(password) => reader_check(&args, password),
        None => (Value::Null, true),
    };
    let (derived, derived_ok) = derived_check(&mut conn, &schema, &args.schema)?;
    let ok = sums_ok && pin_ok && functions_ok && reads_ok && reader_ok && derived_ok;
    let summary = json!({
        "ok": ok,
        "domain": args.domain,
        "schema": args.schema,
        "pin": {"domain": pin.domain, "version": pin.version, "sha256": pin.sha256, "equal": pin_ok},
        "runs": args.runs,
        "load_1m": load_1m(),
        "copy": {"ms": copy_ms, "rows": copied},
        "reconcile": sums,
        "reconcile_ms": reconcile_ms,
        "functions": functions,
        "reads": reads,
        "reader": reader_rights,
        "derived": derived,
    });
    println!("{summary}");
    Ok(ok)
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match run(&argv) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(message) => {
            eprintln!("ont-pg-corpus: {message}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: specs/ont/store-pg.md#R30
    #[test]
    fn the_copy_connection_has_no_io_timeout() {
        let argv: Vec<String> = [
            "sync-and-bench",
            "--sqlite-dir",
            "d",
            "--secrets-json",
            "s",
            "--domain",
            "work",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        let Ok(args) = parse(&argv) else {
            panic!("the arguments parse");
        };
        let wire = wire(&args, Some(Password::new("synthetic")));
        let sixty = Some(Duration::from_secs(60));
        assert_eq!(wire.io_timeout, sixty);
        let copy = copy_wire(&wire, args.io_timeout_ms);
        assert_eq!(copy.io_timeout, None);
        assert_eq!(
            (copy.host.as_str(), copy.port, copy.user.as_str()),
            (wire.host.as_str(), wire.port, wire.user.as_str())
        );
        assert_eq!(
            (copy.database.as_str(), copy.application_name.as_str()),
            (wire.database.as_str(), wire.application_name.as_str())
        );
        assert_eq!(copy.statement_timeout_ms, wire.statement_timeout_ms);
        assert!(copy.password.is_some());
        let Ok(store) = args.store_config(wire) else {
            panic!("the store configuration");
        };
        assert_eq!(store.wire.io_timeout, sixty);
    }

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(ToString::to_string).collect()
    }

    // spec: specs/ont/store-pg.md#R32
    // spec: specs/ont/store-pg.md#R35
    #[test]
    fn a_socket_role_other_than_postgres_needs_no_secrets() {
        let socket = ["bench-reads", "--sqlite-dir", "d", "--host", "/run/pg"];
        let Ok(args) = parse(&argv(&[&socket[..], &["--user", "ont_engine"]].concat())) else {
            panic!("a socket role without --secrets-json parses");
        };
        assert_eq!(args.password_user(), None);
        assert!(matches!(secrets(&args, false), Ok((None, None))));
        let wire = wire(&args, None);
        assert_eq!(
            (wire.host.as_str(), wire.port, wire.user.as_str()),
            ("/run/pg", 5432, "ont_engine")
        );
        assert!(wire.password.is_none());
        // Only the reader check reads the secrets file; without one it refuses.
        let Err(e) = secrets(&args, true) else {
            panic!("the reader needs the secrets file");
        };
        assert!(e.contains("--secrets-json"), "{e}");
        // The reader connects over TCP on the same port.
        let reader = reader_wire(&args, Password::new("synthetic"));
        assert_eq!(
            (reader.host.as_str(), reader.port, reader.user.as_str()),
            ("127.0.0.1", 5432, READER_ROLE)
        );
        // `postgres`, or any role over TCP, still needs the secrets file.
        for words in [
            &socket[..],
            &["bench-reads", "--sqlite-dir", "d", "--user", "ont_engine"][..],
            &["sync-and-bench", "--sqlite-dir", "d"][..],
        ] {
            assert!(parse(&argv(words)).is_err(), "{words:?}");
        }
        let Ok(args) = parse(&argv(&[&socket[..], &["--secrets-json", "s"]].concat())) else {
            panic!("postgres over a socket with --secrets-json parses");
        };
        assert_eq!(args.password_user(), Some("postgres"));
        assert!(parse(&argv(&[&socket[..], &["--user", "Bad role"]].concat())).is_err());
    }

    // spec: specs/ont/store-pg.md#R30
    // spec: specs/ont/store-pg.md#R41
    // spec: specs/ont/store-pg.md#R42
    #[test]
    fn io_timeout_ms_bounds_the_copy_and_export_connections() {
        let ten = Some(Duration::from_millis(600_000));
        for verb in ["sync-and-bench", "install-ddl"] {
            let Ok(args) = parse(&argv(&[
                verb,
                "--sqlite-dir",
                "d",
                "--host",
                "/run/pg",
                "--user",
                "ont_engine",
                "--io-timeout-ms",
                "600000",
            ])) else {
                panic!("{verb} with --io-timeout-ms parses");
            };
            let wire = wire(&args, None);
            assert_eq!(wire.io_timeout, Some(Duration::from_secs(60)));
            assert_eq!(copy_wire(&wire, args.io_timeout_ms).io_timeout, ten);
            assert_eq!(own_wire(&wire, args.io_timeout_ms).io_timeout, ten);
        }
        let export = [
            "export",
            "--to",
            "/tmp/x/work.sqlite",
            "--host",
            "/run/pg",
            "--user",
            "ont_engine",
            "--domain",
            "work",
        ];
        let Ok(args) = parse(&argv(&export)) else {
            panic!("export without --sqlite-dir parses");
        };
        assert!(args.sqlite_dir.is_none());
        let wire = wire(&args, None);
        assert_eq!(
            own_wire(&wire, None).io_timeout,
            Some(Duration::from_secs(60))
        );
        let Ok(args) = parse(&argv(
            &[&export[..], &["--io-timeout-ms", "600000"]].concat(),
        )) else {
            panic!("export with --io-timeout-ms parses");
        };
        assert_eq!(own_wire(&wire, args.io_timeout_ms).io_timeout, ten);
        // export needs --to; --to and --io-timeout-ms belong to their verbs;
        // the timeout is bounded.
        for words in [
            &["export", "--host", "/run/pg", "--user", "ont_engine"][..],
            &[
                "sync-and-bench",
                "--sqlite-dir",
                "d",
                "--secrets-json",
                "s",
                "--to",
                "x",
            ][..],
            &[
                "bench-reads",
                "--sqlite-dir",
                "d",
                "--secrets-json",
                "s",
                "--io-timeout-ms",
                "5",
            ][..],
            &[
                "install-ddl",
                "--sqlite-dir",
                "d",
                "--secrets-json",
                "s",
                "--io-timeout-ms",
                "0",
            ][..],
            &[
                "export",
                "--to",
                "x",
                "--secrets-json",
                "s",
                "--io-timeout-ms",
                "86400001",
            ][..],
        ] {
            assert!(parse(&argv(words)).is_err(), "{words:?}");
        }
    }

    // spec: specs/ont/store-pg.md#R43
    #[test]
    fn bench_gate_parses_offline_and_rejects_db_flags() {
        let Parsed::Gate(g) = parse_cli(&argv(&["bench-gate", "--input", "-"])).unwrap() else {
            panic!("expected Gate");
        };
        assert_eq!(g.input, "-");
        assert!((g.factor - 1.5).abs() < f64::EPSILON);
        assert!((g.floor_ms - 15.0).abs() < f64::EPSILON);
        assert!(!g.include_reads);

        let Parsed::Gate(g) = parse_cli(&argv(&[
            "bench-gate",
            "--input",
            "out.json",
            "--factor",
            "2.0",
            "--floor-ms",
            "5",
            "--include-reads",
        ]))
        .unwrap() else {
            panic!("expected Gate");
        };
        assert_eq!(g.input, "out.json");
        assert!((g.factor - 2.0).abs() < f64::EPSILON);
        assert!((g.floor_ms - 5.0).abs() < f64::EPSILON);
        assert!(g.include_reads);

        for bad in [
            &["bench-gate"][..],
            &["bench-gate", "--input", "-", "--factor", "0.9"][..],
            &["bench-gate", "--input", "-", "--factor", "NaN"][..],
            &["bench-gate", "--input", "-", "--factor", "inf"][..],
            &["bench-gate", "--input", "-", "--floor-ms", "-1"][..],
            &["bench-gate", "--input", "-", "--floor-ms", "NaN"][..],
            &["bench-gate", "--input", "-", "--sqlite-dir", "d"][..],
            &["bench-gate", "--input", "-", "--secrets-json", "s"][..],
            &["bench-gate", "--input", "-", "--user", "u"][..],
            &["bench-gate", "--input", "-", "--domain", "corpus"][..],
            &["bench-gate", "--input", "-", "--schema", "corpus"][..],
            &["bench-gate", "--input", "-", "--host", "127.0.0.1"][..],
            &["bench-gate", "--input", "-", "--port", "5432"][..],
            &["bench-gate", "--input", "-", "--database", "corpus"][..],
            &["bench-gate", "--input", "-", "--runs", "5"][..],
            &["bench-gate", "--input", "-", "--to", "x"][..],
            &["bench-gate", "--input", "-", "--io-timeout-ms", "100"][..],
            &["sync-and-bench", "--sqlite-dir", "d", "--input", "-"][..],
        ] {
            assert!(parse_cli(&argv(bad)).is_err(), "{bad:?}");
        }
    }

    // spec: specs/ont/store-pg.md#R43
    #[test]
    fn bench_gate_evaluates_formula_reasons_and_errors() {
        let default = GateArgs {
            input: "-".into(),
            factor: 1.5,
            floor_ms: 15.0,
            include_reads: false,
        };
        let passing = json!({
            "functions": {
                "fast_fn": {"calls": 3, "equal": true, "sqlite_median_ms": 2.0, "pg_median_ms": 17.0},
                "slow_fn": {"calls": 1, "equal": true, "sqlite_median_ms": 40.0, "pg_median_ms": 60.0}
            },
            "reads": {
                "head": {"equal": false, "sqlite_median_ms": 1.0, "pg_median_ms": 99.0},
                "object_view_page": {"equal": true, "sqlite_median_ms": 2.0, "pg_median_ms": 3.0}
            }
        })
        .to_string();
        let (out, ok) = eval_bench_gate(&passing, &default).unwrap();
        assert!(ok);
        assert_eq!(out["checked"], 2);
        assert_eq!(out["passed"], 2);
        assert_eq!(out["failed"], 0);
        assert_eq!(
            out["formula"],
            "pg_median_ms <= max(1.5 * sqlite_median_ms, sqlite_median_ms + 15.0)"
        );

        let with_reads = GateArgs {
            input: "-".into(),
            factor: 1.5,
            floor_ms: 15.0,
            include_reads: true,
        };
        let (out, ok) = eval_bench_gate(&passing, &with_reads).unwrap();
        assert!(!ok);
        assert_eq!(out["checked"], 4);
        assert_eq!(out["failed"], 1);
        assert_eq!(out["failures"][0]["name"], "head");
        assert_eq!(out["failures"][0]["kind"], "read");
        assert_eq!(out["failures"][0]["reason"], "not_equal");

        let mixed_fail = json!({
            "functions": {
                "over": {"calls": 2, "equal": true, "sqlite_median_ms": 7.4, "pg_median_ms": 22.5},
                "wrong": {"calls": 1, "equal": false, "sqlite_median_ms": 5.0, "pg_median_ms": 100.0}
            }
        })
        .to_string();
        let (out, ok) = eval_bench_gate(&mixed_fail, &default).unwrap();
        assert!(!ok);
        assert_eq!(out["failed"], 2);
        assert_eq!(out["failures"][0]["name"], "over");
        assert_eq!(out["failures"][0]["reason"], "over_threshold");
        assert_eq!(out["failures"][0]["calls"], 2);
        assert_eq!(out["failures"][1]["name"], "wrong");
        assert_eq!(out["failures"][1]["reason"], "not_equal");

        for bad in [
            "not json",
            "[]",
            "{}",
            r#"{"functions":{}}"#,
            r#"{"functions":{"a":{"equal":"true","sqlite_median_ms":1.0,"pg_median_ms":1.0}}}"#,
            r#"{"functions":{"a":{"equal":true,"sqlite_median_ms":-1.0,"pg_median_ms":1.0}}}"#,
            r#"{"functions":{"a":{"equal":true,"sqlite_median_ms":1.0,"pg_median_ms":-0.1}}}"#,
            r#"{"functions":{"a":{"equal":true,"sqlite_median_ms":1.0,"pg_median_ms":1.0,"calls":"x"}}}"#,
        ] {
            assert!(eval_bench_gate(bad, &default).is_err(), "{bad}");
        }
        for bad in [
            r#"{"functions":{"a":{"equal":true,"sqlite_median_ms":1.0,"pg_median_ms":1.0}}}"#,
            r#"{"functions":{"a":{"equal":true,"sqlite_median_ms":1.0,"pg_median_ms":1.0}},"reads":{}}"#,
            r#"{"functions":{"a":{"equal":true,"sqlite_median_ms":1.0,"pg_median_ms":1.0}},"reads":{"head":{"equal":true,"sqlite_median_ms":1.0,"pg_median_ms":1.0}}}"#,
            r#"{"functions":{"a":{"equal":true,"sqlite_median_ms":1.0,"pg_median_ms":1.0}},"reads":{"object_view_page":{"equal":true,"sqlite_median_ms":1.0,"pg_median_ms":1.0}}}"#,
        ] {
            assert!(eval_bench_gate(bad, &with_reads).is_err(), "{bad}");
        }
    }

    // spec: specs/ont/store-pg.md#R30
    #[test]
    fn same_rows_ignores_column_name_only_for_scalar_returns() {
        let rows = |col: &str, val: SqlCell| -> Result<SelectRows, SelectRefusal> {
            Ok(SelectRows {
                columns: vec![col.to_string()],
                rows: vec![vec![val]],
            })
        };
        let long_expr = "coalesce((SELECT 1 FROM object_wave), 0)".repeat(40);
        let pg_trunc = long_expr[..63].to_string();

        // Scalar returns ignore mismatched column names (PG 63-byte truncation)
        // while still requiring column count == 1, equal row count, and equal cells.
        assert!(is_scalar_return(Some(&PropertyType::Scalar(
            ScalarType::Integer
        ))));
        assert!(is_scalar_return(Some(&PropertyType::Scalar(
            ScalarType::String
        ))));
        assert!(is_scalar_return(Some(&PropertyType::Scalar(
            ScalarType::Boolean
        ))));
        assert!(is_scalar_return(Some(&PropertyType::Scalar(
            ScalarType::Decimal
        ))));
        assert!(same_rows(
            &rows(&long_expr, SqlCell::Integer(7)),
            &rows(&pg_trunc, SqlCell::Integer(7)),
            true,
        ));
        assert!(!same_rows(
            &rows(&long_expr, SqlCell::Integer(7)),
            &rows(&pg_trunc, SqlCell::Integer(8)),
            true,
        ));
        assert!(!same_rows(
            &Ok(SelectRows {
                columns: vec!["a".into(), "b".into()],
                rows: vec![vec![SqlCell::Integer(1), SqlCell::Integer(2)]],
            }),
            &Ok(SelectRows {
                columns: vec!["a".into(), "b".into()],
                rows: vec![vec![SqlCell::Integer(1), SqlCell::Integer(2)]],
            }),
            true,
        ));

        // Struct, array, and unknown returns keep exact column-name comparison.
        let struct_ty = PropertyType::Struct(ont_core::schema::StructType {
            struct_: BTreeMap::from([("x".into(), PropertyType::Scalar(ScalarType::Integer))]),
        });
        let array_ty = PropertyType::Array(ont_core::schema::ArrayType {
            array: Box::new(struct_ty.clone()),
        });
        assert!(!is_scalar_return(Some(&struct_ty)));
        assert!(!is_scalar_return(Some(&array_ty)));
        assert!(!is_scalar_return(None));
        assert!(!same_rows(
            &rows("x", SqlCell::Integer(7)),
            &rows("y", SqlCell::Integer(7)),
            false,
        ));
        assert!(same_rows(
            &rows("x", SqlCell::Integer(7)),
            &rows("x", SqlCell::Integer(7)),
            false,
        ));
    }
}
