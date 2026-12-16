//! `ont-pg-corpus sync-and-bench` (`specs/ont/store-pg.md` R30): copy one
//! domain (`--domain`, `corpus` by default) of a SQLite store directory
//! into a PostgreSQL schema, reconcile both, answer every function of kind
//! sql and the head and object-view reads on both and compare them, check
//! the reader role's rights (a domain with a reader role only) and the
//! derived indexes and statistics, and print one JSON summary with the
//! median times of each side. `ont-pg-corpus bench-reads` (R32) only reads:
//! it times the per-key head loop against `heads_by_keys` over every head
//! of the domain on both stores and compares the four answers. Both
//! connect as `--user` (`postgres` by default) on `--host`, a host name or
//! a socket directory (R35); over a socket directory a role other than
//! `postgres` needs no password (peer), and `--secrets-json` is then read
//! by the reader check only. Passwords come only from `--secrets-json` and
//! appear in no argument, output or error.
use ont_core::schema::{FunctionKind, PropertyType, ScalarType, Schema};
use ont_pg::ddl::{derived_names, pg_ident, quoted};
use ont_pg::store::{DEFAULT_READER_ROLE, DOMAIN};
use ont_pg::sync::{Reconciled, copy_domain, reconcile_pg, reconcile_sqlite};
use ont_pg::{Password, PgConfig, PgConn, PgDomain, PgParam, PgStore, PgStoreConfig};
use ont_sql::{
    DomainRead, HEADS_BY_KEYS_MAX, Head, HeadWithRow, ObjectViewRow, Refusal, SelectRefusal,
    SelectRows, SqlCell, StoreBackend,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

const USAGE: &str = "usage: ont-pg-corpus sync-and-bench --sqlite-dir <dir> [--secrets-json <path>] [--user postgres] [--domain corpus] [--schema <domain>] [--host 127.0.0.1] [--port 5432] [--database corpus] [--runs 5]
       ont-pg-corpus bench-reads --sqlite-dir <dir> [--secrets-json <path>] [--user postgres] [--domain corpus] [--schema <domain>] [--host 127.0.0.1] [--port 5432] [--database corpus] [--runs 5]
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

/// The verb of the command line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Verb {
    /// R30: copy, reconcile, compare and time.
    SyncAndBench,
    /// R32: time and compare the head reads only; nothing is written.
    BenchReads,
}

struct Args {
    verb: Verb,
    sqlite_dir: PathBuf,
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

fn parse(argv: &[String]) -> Result<Args, String> {
    let mut it = argv.iter();
    let verb = match it.next().map(String::as_str) {
        Some("sync-and-bench") => Verb::SyncAndBench,
        Some("bench-reads") => Verb::BenchReads,
        _ => return Err(USAGE.to_string()),
    };
    let mut args = Args {
        verb,
        sqlite_dir: PathBuf::new(),
        secrets_json: None,
        user: "postgres".to_string(),
        domain: DOMAIN.to_string(),
        schema: String::new(),
        host: "127.0.0.1".to_string(),
        port: 5432,
        database: "corpus".to_string(),
        runs: 5,
    };
    let (mut dir, mut schema) = (false, false);
    while let Some(flag) = it.next() {
        let value = it
            .next()
            .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--sqlite-dir" => (args.sqlite_dir, dir) = (PathBuf::from(value), true),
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
    if !dir || (args.secrets_json.is_none() && args.password_user().is_some()) {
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

fn same_rows(a: &Result<SelectRows, SelectRefusal>, b: &Result<SelectRows, SelectRefusal>) -> bool {
    match (a, b) {
        (Ok(a), Ok(b)) => {
            a.columns == b.columns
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
    let mut ok = lite == pg;
    let tables: Map<String, Value> = lite
        .tables
        .keys()
        .chain(pg.tables.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|t| {
            let (a, b) = (side(lite, t), side(pg, t));
            (t.clone(), json!({"sqlite": a, "pg": b, "equal": a == b}))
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
                json!({"sqlite": show(a), "pg": show(b), "equal": a == b}),
            )
        })
        .collect();
    ok &= lite.history_sha256 == pg.history_sha256;
    (
        json!({
            "tables": tables,
            "heads": heads,
            "history_sha256": {"sqlite": lite.history_sha256, "pg": pg.history_sha256, "equal": lite.history_sha256 == pg.history_sha256},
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
    let missing = |want: &[String], have: &BTreeSet<String>| -> Vec<String> {
        want.iter()
            .filter(|n| !have.contains(*n))
            .cloned()
            .collect()
    };
    let (mi, mst) = (
        missing(&indexes, &have_indexes),
        missing(&stats, &have_stats),
    );
    let ok = mi.is_empty() && mst.is_empty();
    Ok((
        json!({
            "idx_ont": {"expected": indexes.len(), "present": have_indexes.len(), "missing": mi},
            "stat_ont": {"expected": stats.len(), "present": have_stats.len(), "missing": mst},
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
                    if !same_rows(x, y) {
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
/// of `wire` with no read or write timeout on the socket, since the
/// `ANALYZE` after the copy's `COMMIT` may take minutes. The store's
/// connections and the reader's keep their timeout.
fn copy_wire(wire: &PgConfig) -> PgConfig {
    let mut copy = wire.clone();
    copy.io_timeout = None;
    copy
}

/// `bench-reads` (R32): no DDL, `TRUNCATE`, `INSERT` or `COPY`; both
/// stores are only read, PostgreSQL in a read-only snapshot.
fn run_bench_reads(args: &Args) -> Result<bool, String> {
    let (password, _) = secrets(args, false)?;
    let lite_store = ont_sql::Store::open_read_only(&args.sqlite_dir)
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

fn run(argv: &[String]) -> Result<bool, String> {
    let args = parse(argv)?;
    if args.verb == Verb::BenchReads {
        return run_bench_reads(&args);
    }
    let reader_role = args.reader_role();
    let (password, reader) = secrets(&args, reader_role.is_some())?;
    let lite_store = ont_sql::Store::open_read_only(&args.sqlite_dir)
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
    let mut conn = PgConn::connect(&copy_wire(&wire))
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
    let lite_sums = reconcile_sqlite(lite.connection()).map_err(|e| format!("SQLite sums: {e}"))?;
    let pg_sums =
        reconcile_pg(&mut conn, &args.schema).map_err(|e| format!("PostgreSQL sums: {e}"))?;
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
    use std::time::Duration;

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
        let copy = copy_wire(&wire);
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
}
