//! A synchronous client of the PostgreSQL protocol 3.0 over
//! `std::net::TcpStream`, or `std::os::unix::net::UnixStream` for a host
//! that is a socket directory (`specs/ont/store-pg.md` R1 to R8, R35): startup,
//! SCRAM-SHA-256, the simple and the extended query with text parameters,
//! transactions and the mapping of SQLSTATE to the store's codes.
use crate::scram::{ScramClient, base64_encode};
use crate::store::PgDomain;
use ont_core::schema::{PiiClassification, Schema, valid_name};
use ont_sql::Refusal;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::io::{BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

const PROTOCOL_3: i32 = 196_608;
/// The largest backend message read; a longer one breaks the connection.
pub const MAX_MESSAGE_BYTES: usize = 1 << 30;
/// The most named prepared statements cached on one connection (LRU).
pub const MAX_PREPARED_STATEMENTS: usize = 64;
const MAX_ERROR_BYTES: usize = 200;
const SCRAM: &str = "SCRAM-SHA-256";

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct StmtKey {
    sql: String,
    param_oids: Vec<u32>,
}

#[derive(Debug, Clone)]
struct PreparedStmt {
    name: String,
    last_used: u64,
}

pub const OID_UNKNOWN: u32 = 0;
pub const OID_BOOL: u32 = 16;
pub const OID_BYTEA: u32 = 17;
pub const OID_INT8: u32 = 20;
pub const OID_INT2: u32 = 21;
pub const OID_INT4: u32 = 23;
pub const OID_TEXT: u32 = 25;
pub const OID_OID: u32 = 26;
pub const OID_JSON: u32 = 114;
pub const OID_FLOAT4: u32 = 700;
pub const OID_FLOAT8: u32 = 701;
pub const OID_NUMERIC: u32 = 1700;
pub const OID_JSONB: u32 = 3802;
pub const OID_TEXT_ARRAY: u32 = 1009;

/// A password: its bytes are zeroed on drop and never shown by `Debug`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Password(Vec<u8>);
impl Password {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into().into_bytes())
    }
    /// The first line of a file (without its line end); the error names
    /// neither the content nor the path.
    pub fn from_file(path: &std::path::Path) -> Result<Self, PgError> {
        let mut bytes =
            std::fs::read(path).map_err(|_| PgError::client("password file is unreadable"))?;
        let line = bytes.split(|b| *b == b'\n').next().unwrap_or_default();
        let password = Self(line.strip_suffix(b"\r").unwrap_or(line).to_vec());
        bytes.iter_mut().for_each(|b| *b = 0);
        std::hint::black_box(&bytes);
        Ok(password)
    }
}
impl Drop for Password {
    fn drop(&mut self) {
        self.0.iter_mut().for_each(|b| *b = 0);
        std::hint::black_box(&self.0);
    }
}
impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(<redacted>)")
    }
}

/// Where and as whom to connect. `Debug` shows no password.
#[derive(Debug, Clone)]
pub struct PgConfig {
    /// A host name or address for TCP, or a directory (beginning with `/`)
    /// holding the server's socket `.s.PGSQL.<port>` (R35).
    pub host: String,
    pub port: u16,
    pub user: String,
    pub database: String,
    pub password: Option<Password>,
    pub application_name: String,
    pub connect_timeout: Duration,
    /// The read and write timeout of the socket; `None` waits forever.
    pub io_timeout: Option<Duration>,
    /// Sent as the startup parameter `statement_timeout` when not 0.
    pub statement_timeout_ms: u64,
}
impl PgConfig {
    pub fn new(host: &str, port: u16, user: &str, database: &str) -> Self {
        Self {
            host: host.to_string(),
            port,
            user: user.to_string(),
            database: database.to_string(),
            password: None,
            application_name: "ont-pg".to_string(),
            connect_timeout: Duration::from_secs(10),
            io_timeout: Some(Duration::from_secs(60)),
            statement_timeout_ms: 0,
        }
    }
}

/// A failure: `code` is the store's code (R7), `sqlstate` the server's
/// when it sent one, `message` at most 200 bytes and never a password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgError {
    pub code: &'static str,
    pub sqlstate: Option<String>,
    pub message: String,
}
impl PgError {
    pub fn server(sqlstate: &str, message: &str) -> Self {
        Self {
            code: code_of(sqlstate),
            sqlstate: Some(sqlstate.to_string()),
            message: cut(message),
        }
    }
    pub fn client(message: &str) -> Self {
        Self {
            code: "store_failure",
            sqlstate: None,
            message: cut(message),
        }
    }
    /// The store refusal of this failure (no violations).
    pub fn refusal(&self) -> Refusal {
        Refusal {
            code: self.code,
            violations: Vec::new(),
        }
    }
}
impl fmt::Display for PgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.sqlstate {
            Some(s) => write!(f, "{} (sqlstate {s}): {}", self.code, self.message),
            None => write!(f, "{}: {}", self.code, self.message),
        }
    }
}
impl std::error::Error for PgError {}

/// The store's code of a SQLSTATE (R7).
pub fn code_of(sqlstate: &str) -> &'static str {
    match sqlstate {
        "40001" | "55P03" | "57014" => "store_busy",
        "23505" => "conflict",
        _ => "store_failure",
    }
}

fn cut(text: &str) -> String {
    let mut end = text.len().min(MAX_ERROR_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default().to_string()
}

/// One parameter of the extended query, sent in text form: its type OID
/// (`OID_UNKNOWN` lets the server infer it) and its text, `None` for NULL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgParam {
    pub type_oid: u32,
    pub value: Option<String>,
}
impl PgParam {
    pub fn null(type_oid: u32) -> Self {
        Self {
            type_oid,
            value: None,
        }
    }
    pub fn text(value: impl Into<String>) -> Self {
        Self {
            type_oid: OID_TEXT,
            value: Some(value.into()),
        }
    }
    /// A `text[]` of `values` in the array's text form: each element
    /// double-quoted, a backslash and `"` escaped by a backslash, so no element is
    /// read as NULL or split (`specs/ont/store-pg.md` R31).
    pub fn text_array<S: AsRef<str>>(values: &[S]) -> Self {
        let mut literal = String::from("{");
        for (i, v) in values.iter().enumerate() {
            if i > 0 {
                literal.push(',');
            }
            literal.push('"');
            for c in v.as_ref().chars() {
                if c == '\\' || c == '"' {
                    literal.push('\\');
                }
                literal.push(c);
            }
            literal.push('"');
        }
        literal.push('}');
        Self {
            type_oid: OID_TEXT_ARRAY,
            value: Some(literal),
        }
    }
    pub fn untyped(value: impl Into<String>) -> Self {
        Self {
            type_oid: OID_UNKNOWN,
            value: Some(value.into()),
        }
    }
    pub fn int8(value: i64) -> Self {
        Self {
            type_oid: OID_INT8,
            value: Some(value.to_string()),
        }
    }
    pub fn bool(value: bool) -> Self {
        Self {
            type_oid: OID_BOOL,
            value: Some(if value { "t" } else { "f" }.to_string()),
        }
    }
    pub fn float8(value: f64) -> Self {
        let text = if value.is_nan() {
            "NaN".to_string()
        } else if value.is_infinite() {
            if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
        } else {
            format!("{value:?}")
        };
        Self {
            type_oid: OID_FLOAT8,
            value: Some(text),
        }
    }
    pub fn jsonb(value: impl Into<String>) -> Self {
        Self {
            type_oid: OID_JSONB,
            value: Some(value.into()),
        }
    }
    /// A `bytea` in its hex text form (`\x` and two digits a byte).
    pub fn bytea(bytes: &[u8]) -> Self {
        let mut text = String::with_capacity(2 + 2 * bytes.len());
        text.push_str("\\x");
        for b in bytes {
            text.push_str(&format!("{b:02x}"));
        }
        Self {
            type_oid: OID_BYTEA,
            value: Some(text),
        }
    }
}

/// The bytes of a `bytea` in its hex text form (`\x...`); else `None`.
pub fn bytea_bytes(text: &str) -> Option<Vec<u8>> {
    let hex = text.strip_prefix("\\x")?.as_bytes();
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for &[hi_b, lo_b] in hex.as_chunks::<2>().0 {
        let hi = hex_nibble(hi_b)?;
        let lo = hex_nibble(lo_b)?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

#[inline]
const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Raw rows of an extended query with explicit per-column result formats
/// (`0` = text, `1` = binary).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(not(feature = "test-wire"), allow(dead_code))]
pub struct PgRawRows {
    pub columns: Vec<PgColumn>,
    pub format_codes: Vec<i16>,
    pub rows: Vec<Vec<Option<Vec<u8>>>>,
    pub command: String,
}

/// A column of a result: its name and type OID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgColumn {
    pub name: String,
    pub type_oid: u32,
}

/// A row in text form; `None` is NULL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgRow(pub Vec<Option<String>>);
impl PgRow {
    pub fn get(&self, i: usize) -> Option<&str> {
        self.0.get(i).and_then(|v| v.as_deref())
    }
}

/// The answer of one statement: columns, rows and the command tag.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PgRows {
    pub columns: Vec<PgColumn>,
    pub rows: Vec<PgRow>,
    pub command: String,
}
impl PgRows {
    /// The count at the end of the command tag (`INSERT 0 3` is 3), else 0.
    pub fn rows_affected(&self) -> u64 {
        self.command
            .rsplit(' ')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    }
}

/// A reader of one message body.
struct Body<'a>(&'a [u8]);
impl<'a> Body<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], PgError> {
        let (head, rest) = self.0.split_at_checked(n).ok_or_else(short)?;
        self.0 = rest;
        Ok(head)
    }
    fn i16(&mut self) -> Result<i16, PgError> {
        let b = self.take(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }
    fn i32(&mut self) -> Result<i32, PgError> {
        let b = self.take(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn cstr(&mut self) -> Result<String, PgError> {
        let end = self.0.iter().position(|b| *b == 0).ok_or_else(short)?;
        let text = utf8(self.take(end)?)?;
        self.take(1)?;
        Ok(text)
    }
}
fn short() -> PgError {
    PgError::client("protocol violation: short message")
}
fn utf8(b: &[u8]) -> Result<String, PgError> {
    String::from_utf8(b.to_vec()).map_err(|_| PgError::client("protocol violation: not UTF-8"))
}

/// One frame: the tag (none for the startup message), the length, the body.
fn frame(out: &mut Vec<u8>, tag: Option<u8>, body: &[u8]) -> Result<(), PgError> {
    let len = i32::try_from(body.len() + 4).map_err(|_| PgError::client("message too long"))?;
    out.extend(tag);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(body);
    Ok(())
}
fn cstr(out: &mut Vec<u8>, text: &str) -> Result<(), PgError> {
    if text.contains('\0') {
        return Err(PgError::client("text holds a NUL byte"));
    }
    out.extend_from_slice(text.as_bytes());
    out.push(0);
    Ok(())
}

fn parse_error(body: &[u8]) -> PgError {
    parse_error_with_severity(body).0
}

fn parse_error_with_severity(body: &[u8]) -> (PgError, bool) {
    let (mut code, mut message) = (String::new(), String::new());
    let (mut non_local, mut local) = (None, None);
    let mut fields = Body(body);
    while let Some((&kind, _)) = fields.0.split_first() {
        if kind == 0 || fields.take(1).is_err() {
            break;
        }
        let Ok(value) = fields.cstr() else { break };
        match kind {
            b'C' => code = value,
            b'M' => message = value,
            b'V' if !value.is_empty() => non_local = Some(value),
            b'S' if !value.is_empty() => local = Some(value),
            _ => {}
        }
    }
    let nonfatal = non_local.as_deref().or(local.as_deref()) == Some("ERROR");
    (PgError::server(&code, &message), nonfatal)
}

/// The socket of a connection: TCP (R2) or a Unix socket (R35).
enum Stream {
    Tcp(TcpStream),
    Unix(UnixStream),
}

impl Stream {
    fn try_clone(&self) -> std::io::Result<Self> {
        match self {
            Self::Tcp(s) => s.try_clone().map(Self::Tcp),
            Self::Unix(s) => s.try_clone().map(Self::Unix),
        }
    }

    fn set_timeouts(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => {
                s.set_read_timeout(timeout)?;
                s.set_write_timeout(timeout)
            }
            Self::Unix(s) => {
                s.set_read_timeout(timeout)?;
                s.set_write_timeout(timeout)
            }
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(s) => s.read(buf),
            Self::Unix(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(s) => s.write(buf),
            Self::Unix(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.flush(),
            Self::Unix(s) => s.flush(),
        }
    }
}

/// The socket of a configuration: `<host>/.s.PGSQL.<port>` for a host that
/// begins with `/` (R35), else TCP to the first address of `host:port` that
/// answers within `connect_timeout` (R2). Both fail with the same codes.
fn open_stream(config: &PgConfig) -> Result<Stream, PgError> {
    if config.host.starts_with('/') {
        let path = Path::new(&config.host).join(format!(".s.PGSQL.{}", config.port));
        return unix_connect(path, config.connect_timeout).map(Stream::Unix);
    }
    let addrs = (config.host.as_str(), config.port)
        .to_socket_addrs()
        .map_err(|_| PgError::client("cannot resolve the store host"))?;
    let stream = addrs
        .into_iter()
        .find_map(|a| TcpStream::connect_timeout(&a, config.connect_timeout).ok())
        .ok_or_else(|| PgError::client("cannot connect to the store"))?;
    stream
        .set_nodelay(true)
        .map_err(|_| PgError::client("cannot set up the socket"))?;
    Ok(Stream::Tcp(stream))
}

/// A Unix socket connect bounded by `timeout`: `std` has no
/// `connect_timeout` for it, so a helper thread connects and this one waits
/// at most `timeout` for its answer (a late stream is dropped by the thread).
fn unix_connect(path: std::path::PathBuf, timeout: Duration) -> Result<UnixStream, PgError> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("ont-pg-connect".to_string())
        .spawn(move || {
            let _ = tx.send(UnixStream::connect(path));
        })
        .map_err(|_| PgError::client("cannot connect to the store"))?;
    match rx.recv_timeout(timeout) {
        Ok(Ok(stream)) => Ok(stream),
        _ => Err(PgError::client("cannot connect to the store")),
    }
}

/// The one database that may hold personal data, and the prefix of the domains
/// that live there and nowhere else (R49).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateDatabase {
    pub database: String,
    pub domain_prefix: String,
}

/// The private database of `private-database.json`: the only place that names
/// it, read by `scripts/ap-pg` too, and compiled in so that no flag, variable
/// or host file moves the boundary at run time. `None` when the file does not
/// have its form, which [`check_pg_connection_policy`] refuses.
pub fn private_database() -> Option<&'static PrivateDatabase> {
    static PRIVATE: OnceLock<Option<PrivateDatabase>> = OnceLock::new();
    PRIVATE
        .get_or_init(|| {
            let raw: Value = serde_json::from_str(include_str!("../private-database.json")).ok()?;
            let name = |key: &str| {
                raw.get(key)
                    .and_then(Value::as_str)
                    .filter(|n| valid_name(n))
                    .map(str::to_string)
            };
            Some(PrivateDatabase {
                database: name("database")?,
                domain_prefix: name("domain_prefix")?,
            })
        })
        .as_ref()
}

/// Enforce the isolation of personal data for PostgreSQL connections and DDL
/// (R48, R49).
///
/// - A domain, `pg_schema` or `schema.domain` with the private prefix (ASCII
///   case-insensitive) is refused in every database but the private one, and
///   the private database refuses every other domain, so that neither one's
///   dump can hold a row of the other.
/// - A schema declaring [`PiiClassification::Restricted`] is refused in every
///   database but the private one (first install, upgrade, open and write
///   alike; no runtime override exists).
/// - On the `corpus` database, when a [`Schema`] is provided, requires
///   `schema.is_zero_pii()` (`"work"` and `"corpus"` default to `"none"` when
///   omitted; all other domains require explicit `"pii_classification": "none"`).
pub fn check_pg_connection_policy(
    database: &str,
    domain: &str,
    pg_schema: &str,
    schema: Option<&Schema>,
) -> Result<(), PgError> {
    let Some(private) = private_database() else {
        return Err(PgError::client(
            "pii policy violation: private-database.json is not valid",
        ));
    };
    // The names as given: PostgreSQL's database names differ by case, so
    // `Academy` is another database than `academy` and not a private one.
    let in_private = database == private.database;
    let prefix = private.domain_prefix.as_str();
    let is_private = |name: &str| {
        name.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    let mut names = [domain, pg_schema]
        .into_iter()
        .chain(schema.map(|s| s.domain.as_str()));
    if in_private {
        if !names.all(is_private) {
            return Err(PgError::client(
                "pii policy violation: the private database holds only its own domains",
            ));
        }
    } else if names.any(is_private) {
        return Err(PgError::client(
            "pii policy violation: a private domain or schema is forbidden outside the private database",
        ));
    }
    if let Some(s) = schema {
        if s.pii_classification == Some(PiiClassification::Restricted) && !in_private {
            return Err(PgError::client(
                "pii policy violation: a restricted schema is forbidden outside the private database",
            ));
        }
        if database.eq_ignore_ascii_case("corpus") && !s.is_zero_pii() {
            return Err(PgError::client(
                "pii policy violation: non-legacy domain requires explicit pii_classification=\"none\" on corpus database",
            ));
        }
    }
    Ok(())
}

/// Connection scope validated pre-socket and post-connect on every production
/// PostgreSQL connection.
#[derive(Debug, Clone, Copy)]
pub enum PgConnectionScope<'a> {
    /// A single domain and its PostgreSQL schema, optionally bound to a schema.
    Domain {
        domain: &'a str,
        pg_schema: &'a str,
        schema: Option<&'a Schema>,
    },
    /// A non-empty slice of configured store domains.
    StoreDomains { domains: &'a [PgDomain] },
}

impl PgConnectionScope<'_> {
    fn validate(&self, database: &str) -> Result<BTreeSet<String>, PgError> {
        let mut allowed = BTreeSet::new();
        match self {
            Self::Domain {
                domain,
                pg_schema,
                schema,
            } => {
                if !valid_name(domain) || !valid_name(pg_schema) {
                    return Err(PgError::client("invalid domain or schema name"));
                }
                check_pg_connection_policy(database, domain, pg_schema, *schema)?;
                allowed.insert((*pg_schema).to_string());
            }
            Self::StoreDomains { domains } => {
                if domains.is_empty() {
                    return Err(PgError::client(
                        "store connection scope requires at least one configured domain",
                    ));
                }
                for d in *domains {
                    if !valid_name(&d.name) || !valid_name(&d.pg_schema) {
                        return Err(PgError::client("invalid domain or schema name"));
                    }
                    check_pg_connection_policy(database, &d.name, &d.pg_schema, None)?;
                    allowed.insert(d.pg_schema.clone());
                }
            }
        }
        Ok(allowed)
    }
}

/// A connection. A socket or protocol failure breaks it: every later call
/// answers `store_failure` (R8).
pub struct PgConn {
    reader: BufReader<Stream>,
    writer: Stream,
    status: u8,
    broken: bool,
    last_error_nonfatal: bool,
    suspended: bool,
    parameters: Vec<(String, String)>,
    prepared: HashMap<StmtKey, PreparedStmt>,
    pending_close: Vec<String>,
    in_flight_close: VecDeque<String>,
    pending_parse: Option<(StmtKey, String)>,
    next_stmt_id: u64,
    stmt_clock: u64,
    database: String,
    allowed_schemas: BTreeSet<String>,
}

impl fmt::Debug for PgConn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgConn")
            .field("status", &char::from(self.status))
            .field("broken", &self.broken)
            .field("database", &self.database)
            .field("allowed_schemas", &self.allowed_schemas)
            .finish_non_exhaustive()
    }
}

impl Drop for PgConn {
    fn drop(&mut self) {
        if !self.broken {
            let _ = self.writer.write_all(&[b'X', 0, 0, 0, 4]);
        }
    }
}

impl PgConn {
    /// Raw connect, authenticate and wait for the first ReadyForQuery (R2, R3);
    /// a host beginning with `/` is a socket directory (R35). Private so every
    /// production connection must pass through [`Self::connect_checked`].
    fn connect_raw(config: &PgConfig) -> Result<Self, PgError> {
        let stream = open_stream(config)?;
        let setup = |s: &Stream| -> std::io::Result<Stream> {
            s.set_timeouts(config.io_timeout)?;
            s.try_clone()
        };
        let writer = setup(&stream).map_err(|_| PgError::client("cannot set up the socket"))?;
        let mut conn = Self {
            reader: BufReader::with_capacity(64 * 1024, stream),
            writer,
            status: b'I',
            broken: false,
            last_error_nonfatal: false,
            suspended: false,
            parameters: Vec::new(),
            prepared: HashMap::new(),
            pending_close: Vec::new(),
            in_flight_close: VecDeque::new(),
            pending_parse: None,
            next_stmt_id: 0,
            stmt_clock: 0,
            database: config.database.clone(),
            allowed_schemas: BTreeSet::new(),
        };
        conn.startup(config).inspect_err(|_| conn.mark_broken())?;
        Ok(conn)
    }

    /// Connect with pre-socket and post-connect zero-PII isolation enforcement,
    /// `SET search_path = ''`, `SELECT current_database()`, and explicit
    /// `allowed_schemas` pinning.
    #[cfg(feature = "test-wire")]
    pub fn connect_checked(
        config: &PgConfig,
        scope: PgConnectionScope<'_>,
    ) -> Result<Self, PgError> {
        Self::connect_checked_inner(config, scope)
    }

    /// Connect with pre-socket and post-connect zero-PII isolation enforcement,
    /// `SET search_path = ''`, `SELECT current_database()`, and explicit
    /// `allowed_schemas` pinning.
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn connect_checked(
        config: &PgConfig,
        scope: PgConnectionScope<'_>,
    ) -> Result<Self, PgError> {
        Self::connect_checked_inner(config, scope)
    }

    fn connect_checked_inner(
        config: &PgConfig,
        scope: PgConnectionScope<'_>,
    ) -> Result<Self, PgError> {
        let allowed_schemas = scope.validate(&config.database)?;
        let mut conn = Self::connect_raw(config)?;
        conn.batch_execute_inner("SET search_path = ''")?;
        let db_rows = conn.query_inner("SELECT current_database()", &[])?;
        let actual_db = db_rows
            .rows
            .first()
            .and_then(|r| r.get(0))
            .filter(|db| !db.is_empty())
            .ok_or_else(|| PgError::client("cannot determine current_database()"))?
            .to_string();
        scope.validate(&actual_db)?;
        conn.database = actual_db;
        conn.allowed_schemas = allowed_schemas;
        Ok(conn)
    }

    /// Test-only raw connect bypassing `connect_checked` (available only with
    /// the dev-only `test-wire` feature).
    #[cfg(feature = "test-wire")]
    pub fn connect_for_test(config: &PgConfig) -> Result<Self, PgError> {
        Self::connect_raw(config)
    }

    /// The validated PostgreSQL database name of this connection.
    #[cfg(feature = "test-wire")]
    pub fn database(&self) -> &str {
        &self.database
    }

    /// The validated PostgreSQL database name of this connection.
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn database(&self) -> &str {
        &self.database
    }

    /// The PostgreSQL schemas allowed on this connection.
    #[cfg(feature = "test-wire")]
    pub fn allowed_schemas(&self) -> &BTreeSet<String> {
        &self.allowed_schemas
    }

    /// Refuse access to any PostgreSQL schema outside this connection's
    /// validated `allowed_schemas` set.
    #[cfg(feature = "test-wire")]
    pub fn assert_schema_allowed(&self, pg_schema: &str) -> Result<(), PgError> {
        self.assert_schema_allowed_inner(pg_schema)
    }

    /// Refuse access to any PostgreSQL schema outside this connection's
    /// validated `allowed_schemas` set.
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn assert_schema_allowed(&self, pg_schema: &str) -> Result<(), PgError> {
        self.assert_schema_allowed_inner(pg_schema)
    }

    fn assert_schema_allowed_inner(&self, pg_schema: &str) -> Result<(), PgError> {
        if !valid_name(pg_schema) || !self.allowed_schemas.contains(pg_schema) {
            return Err(PgError::client(
                "schema access denied: schema not in connection allowed_schemas",
            ));
        }
        Ok(())
    }

    /// The status of the last ReadyForQuery: `I` idle, `T` in a
    /// transaction, `E` in a failed transaction.
    pub fn transaction_status(&self) -> u8 {
        self.status
    }

    /// Whether a socket or protocol failure broke the connection (R8).
    pub fn is_broken(&self) -> bool {
        self.broken
    }

    /// A run-time parameter the server reported (`server_version`, ...).
    #[cfg_attr(not(feature = "test-wire"), allow(dead_code))]
    pub fn server_parameter(&self, name: &str) -> Option<&str> {
        self.parameters
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn startup(&mut self, config: &PgConfig) -> Result<(), PgError> {
        let mut body = PROTOCOL_3.to_be_bytes().to_vec();
        let timeout = config.statement_timeout_ms.to_string();
        let mut pairs = vec![
            ("user", config.user.as_str()),
            ("database", config.database.as_str()),
            ("application_name", config.application_name.as_str()),
            ("client_encoding", "UTF8"),
            ("DateStyle", "ISO"),
        ];
        if config.statement_timeout_ms > 0 {
            pairs.push(("statement_timeout", timeout.as_str()));
        }
        for (k, v) in pairs {
            cstr(&mut body, k)?;
            cstr(&mut body, v)?;
        }
        body.push(0);
        let mut out = Vec::new();
        frame(&mut out, None, &body)?;
        self.send(&out)?;
        let mut scram: Option<ScramClient> = None;
        let mut verified = false;
        loop {
            let (tag, body) = self.read()?;
            let mut b = Body(&body);
            match tag {
                b'R' => match b.i32()? {
                    0 if scram.is_none() || verified => break,
                    0 => return Err(PgError::client("server ended SCRAM without its signature")),
                    10 => {
                        let mut offered = false;
                        loop {
                            let m = b.cstr()?;
                            if m.is_empty() {
                                break;
                            }
                            offered |= m == SCRAM;
                        }
                        if !offered {
                            return Err(PgError::client("server offers no SCRAM-SHA-256"));
                        }
                        let password = config
                            .password
                            .as_ref()
                            .ok_or_else(|| PgError::client("the store asks for a password"))?;
                        let client = ScramClient::new("", &password.0, &nonce()?);
                        let first = client.client_first();
                        let mut msg = Vec::new();
                        cstr(&mut msg, SCRAM)?;
                        let len = i32::try_from(first.len()).map_err(|_| short())?;
                        msg.extend_from_slice(&len.to_be_bytes());
                        msg.extend_from_slice(first.as_bytes());
                        self.send_frame(b'p', &msg)?;
                        scram = Some(client);
                    }
                    11 => {
                        let client = scram.as_mut().ok_or_else(short)?;
                        let text = utf8(b.0)?;
                        let reply = client.client_final(&text).map_err(PgError::client)?;
                        self.send_frame(b'p', reply.as_bytes())?;
                    }
                    12 => {
                        let client = scram.as_ref().ok_or_else(short)?;
                        client
                            .verify_server_final(&utf8(b.0)?)
                            .map_err(PgError::client)?;
                        verified = true;
                    }
                    3 | 5 => {
                        return Err(PgError::client(
                            "server asks for a cleartext or MD5 password; only SCRAM-SHA-256 is accepted",
                        ));
                    }
                    _ => return Err(PgError::client("unsupported authentication request")),
                },
                b'E' => return Err(parse_error(&body)),
                b'N' => {}
                _ => return Err(PgError::client("protocol violation during authentication")),
            }
        }
        self.collect().map(|_| ())
    }

    /// Run one or more statements with the simple query protocol; one
    /// answer per statement (R4).
    #[cfg(feature = "test-wire")]
    pub fn simple_query(&mut self, sql: &str) -> Result<Vec<PgRows>, PgError> {
        self.simple_query_inner(sql)
    }

    /// Run one or more statements with the simple query protocol; one
    /// answer per statement (R4).
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn simple_query(&mut self, sql: &str) -> Result<Vec<PgRows>, PgError> {
        self.simple_query_inner(sql)
    }

    fn simple_query_inner(&mut self, sql: &str) -> Result<Vec<PgRows>, PgError> {
        let mut body = Vec::new();
        cstr(&mut body, sql)?;
        self.send_frame(b'Q', &body)?;
        self.collect()
    }

    /// [`Self::simple_query`] without its answers.
    #[cfg(feature = "test-wire")]
    pub fn batch_execute(&mut self, sql: &str) -> Result<(), PgError> {
        self.batch_execute_inner(sql)
    }

    /// [`Self::simple_query`] without its answers.
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn batch_execute(&mut self, sql: &str) -> Result<(), PgError> {
        self.batch_execute_inner(sql)
    }

    fn batch_execute_inner(&mut self, sql: &str) -> Result<(), PgError> {
        self.simple_query_inner(sql).map(|_| ())
    }

    /// One statement with `$1..$n` bound to `params` in text form, by
    /// Parse, Bind, Describe, Execute and Sync (R5).
    #[cfg(feature = "test-wire")]
    pub fn query(&mut self, sql: &str, params: &[PgParam]) -> Result<PgRows, PgError> {
        self.query_inner(sql, params)
    }

    /// One statement with `$1..$n` bound to `params` in text form, by
    /// Parse, Bind, Describe, Execute and Sync (R5).
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn query(&mut self, sql: &str, params: &[PgParam]) -> Result<PgRows, PgError> {
        self.query_inner(sql, params)
    }

    fn query_inner(&mut self, sql: &str, params: &[PgParam]) -> Result<PgRows, PgError> {
        self.extended(sql, params, 0).map(|(rows, _)| rows)
    }

    /// [`Self::query`] whose Execute asks for at most `max_rows` rows (0 is
    /// no limit); the flag answers whether the server suspended the portal
    /// with rows left (PortalSuspended), the rest then dropped by Sync.
    #[cfg(feature = "test-wire")]
    pub fn query_bounded(
        &mut self,
        sql: &str,
        params: &[PgParam],
        max_rows: u32,
    ) -> Result<(PgRows, bool), PgError> {
        self.extended(sql, params, max_rows)
    }

    /// [`Self::query`] whose Execute asks for at most `max_rows` rows (0 is
    /// no limit); the flag answers whether the server suspended the portal
    /// with rows left (PortalSuspended), the rest then dropped by Sync.
    #[cfg(not(feature = "test-wire"))]
    #[allow(dead_code)]
    pub(crate) fn query_bounded(
        &mut self,
        sql: &str,
        params: &[PgParam],
        max_rows: u32,
    ) -> Result<(PgRows, bool), PgError> {
        self.extended(sql, params, max_rows)
    }

    /// [`Self::query`] using a per-connection LRU cache of named prepared
    /// statements (keyed by SQL text and parameter type OIDs).
    #[cfg(feature = "test-wire")]
    pub fn query_prepared(&mut self, sql: &str, params: &[PgParam]) -> Result<PgRows, PgError> {
        self.extended_prepared(sql, params, 0).map(|(rows, _)| rows)
    }

    /// [`Self::query`] using a per-connection LRU cache of named prepared
    /// statements (keyed by SQL text and parameter type OIDs).
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn query_prepared(
        &mut self,
        sql: &str,
        params: &[PgParam],
    ) -> Result<PgRows, PgError> {
        self.extended_prepared(sql, params, 0).map(|(rows, _)| rows)
    }

    /// [`Self::query_bounded`] using a per-connection LRU cache of named
    /// prepared statements (keyed by SQL text and parameter type OIDs).
    #[cfg(feature = "test-wire")]
    pub fn query_bounded_prepared(
        &mut self,
        sql: &str,
        params: &[PgParam],
        max_rows: u32,
    ) -> Result<(PgRows, bool), PgError> {
        self.extended_prepared(sql, params, max_rows)
    }

    /// [`Self::query_bounded`] using a per-connection LRU cache of named
    /// prepared statements (keyed by SQL text and parameter type OIDs).
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn query_bounded_prepared(
        &mut self,
        sql: &str,
        params: &[PgParam],
        max_rows: u32,
    ) -> Result<(PgRows, bool), PgError> {
        self.extended_prepared(sql, params, max_rows)
    }

    /// Drop every cached prepared statement on this connection and queue
    /// pipelined `Close` messages to send with the next prepared query.
    #[cfg(feature = "test-wire")]
    pub fn clear_prepared(&mut self) {
        self.clear_prepared_inner();
    }

    /// Drop every cached prepared statement on this connection and queue
    /// pipelined `Close` messages to send with the next prepared query.
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn clear_prepared(&mut self) {
        self.clear_prepared_inner();
    }

    fn clear_prepared_inner(&mut self) {
        for (_, stmt) in self.prepared.drain() {
            self.pending_close.push(stmt.name);
        }
    }

    /// One statement with `$1..$n` bound to `params` in text form and
    /// explicit per-column result format codes (`0` = text, `1` = binary).
    #[cfg(feature = "test-wire")]
    pub fn query_raw_formats(
        &mut self,
        sql: &str,
        params: &[PgParam],
        result_formats: &[i16],
    ) -> Result<PgRawRows, PgError> {
        self.query_raw_formats_inner(sql, params, result_formats)
    }

    /// One statement with `$1..$n` bound to `params` in text form and
    /// explicit per-column result format codes (`0` = text, `1` = binary).
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn query_raw_formats(
        &mut self,
        sql: &str,
        params: &[PgParam],
        result_formats: &[i16],
    ) -> Result<PgRawRows, PgError> {
        self.query_raw_formats_inner(sql, params, result_formats)
    }

    fn query_raw_formats_inner(
        &mut self,
        sql: &str,
        params: &[PgParam],
        result_formats: &[i16],
    ) -> Result<PgRawRows, PgError> {
        let out = build_extended_with_formats("", Some(sql), params, 0, &[], result_formats)?;
        self.send(&out)?;
        self.suspended = false;
        let rows = self.collect_raw()?.pop().unwrap_or_default();
        Ok(rows)
    }

    fn extended(
        &mut self,
        sql: &str,
        params: &[PgParam],
        max_rows: u32,
    ) -> Result<(PgRows, bool), PgError> {
        let out = build_extended("", Some(sql), params, max_rows, &[])?;
        self.send(&out)?;
        self.suspended = false;
        let rows = self.collect()?.pop().unwrap_or_default();
        Ok((rows, std::mem::take(&mut self.suspended)))
    }

    fn extended_prepared(
        &mut self,
        sql: &str,
        params: &[PgParam],
        max_rows: u32,
    ) -> Result<(PgRows, bool), PgError> {
        validate_extended(sql, params)?;
        let key = StmtKey {
            sql: sql.to_string(),
            param_oids: params.iter().map(|p| p.type_oid).collect(),
        };
        if let Some(entry) = self.prepared.get_mut(&key) {
            self.stmt_clock += 1;
            entry.last_used = self.stmt_clock;
            let name = entry.name.clone();
            match self.send_prepared(&name, None, params, max_rows) {
                Ok(ans) => return Ok(ans),
                Err(e) if matches!(e.sqlstate.as_deref(), Some("26000" | "0A000")) => {
                    let is_plan_change = e.sqlstate.as_deref() == Some("0A000");
                    self.prepared.remove(&key);
                    if is_plan_change {
                        self.pending_close.push(name);
                    }
                    // Inside a failed transaction (status 'E'), retrying would
                    // fail with 25P02 and mask the original error.
                    if self.broken || self.status == b'E' {
                        return Err(e);
                    }
                    // Retry once via the cache-miss path below.
                }
                Err(e) => return Err(e),
            }
        }
        if self.prepared.len() >= MAX_PREPARED_STATEMENTS
            && let Some(evict_key) = self
                .prepared
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
            && let Some(evicted) = self.prepared.remove(&evict_key)
        {
            self.pending_close.push(evicted.name);
        }
        self.next_stmt_id += 1;
        let name = format!("ont_s{}", self.next_stmt_id);
        self.send_prepared(&name, Some((key, sql)), params, max_rows)
    }

    fn send_prepared(
        &mut self,
        stmt_name: &str,
        parse: Option<(StmtKey, &str)>,
        params: &[PgParam],
        max_rows: u32,
    ) -> Result<(PgRows, bool), PgError> {
        let parse_sql = parse.as_ref().map(|(_, sql)| *sql);
        let out = build_extended(stmt_name, parse_sql, params, max_rows, &self.pending_close)?;
        self.in_flight_close.extend(self.pending_close.drain(..));
        self.send(&out)?;
        // PostgreSQL prepared statements survive ROLLBACK; track the pending
        // Parse so handle_message inserts it immediately upon ParseComplete.
        self.pending_parse = parse.map(|(key, _)| (key, stmt_name.to_string()));
        self.suspended = false;
        let res = self.collect();
        self.pending_parse = None;
        let rows = res?.pop().unwrap_or_default();
        Ok((rows, std::mem::take(&mut self.suspended)))
    }

    /// [`Self::query`]'s count of rows affected.
    #[cfg(feature = "test-wire")]
    pub fn execute(&mut self, sql: &str, params: &[PgParam]) -> Result<u64, PgError> {
        self.query_inner(sql, params).map(|r| r.rows_affected())
    }

    /// [`Self::query`]'s count of rows affected.
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn execute(&mut self, sql: &str, params: &[PgParam]) -> Result<u64, PgError> {
        self.query_inner(sql, params).map(|r| r.rows_affected())
    }

    #[cfg(feature = "test-wire")]
    pub fn begin(&mut self) -> Result<(), PgError> {
        self.batch_execute_inner("BEGIN")
    }
    #[cfg(not(feature = "test-wire"))]
    #[allow(dead_code)]
    pub(crate) fn begin(&mut self) -> Result<(), PgError> {
        self.batch_execute_inner("BEGIN")
    }

    #[cfg(feature = "test-wire")]
    pub fn commit(&mut self) -> Result<(), PgError> {
        self.commit_inner()
    }
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn commit(&mut self) -> Result<(), PgError> {
        self.commit_inner()
    }

    fn commit_inner(&mut self) -> Result<(), PgError> {
        if self.broken {
            return Err(PgError::client("connection is broken"));
        }
        self.last_error_nonfatal = false;
        match self.simple_query_inner("COMMIT") {
            Ok(sets) => match sets.last().map(|r| r.command.as_str()) {
                Some("COMMIT") if self.status == b'I' => Ok(()),
                Some("COMMIT") => Err(PgError {
                    code: "store_commit_unknown",
                    sqlstate: None,
                    message: cut("connection did not return to idle at commit"),
                }),
                _ => Err(PgError::client("transaction was rolled back at commit")),
            },
            Err(mut e) => {
                if self.broken && !self.last_error_nonfatal {
                    e.code = "store_commit_unknown";
                }
                Err(e)
            }
        }
    }

    #[cfg(feature = "test-wire")]
    pub fn rollback(&mut self) -> Result<(), PgError> {
        self.batch_execute_inner("ROLLBACK")
    }
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn rollback(&mut self) -> Result<(), PgError> {
        self.batch_execute_inner("ROLLBACK")
    }

    /// `SAVEPOINT <name>`; a name that is not a schema name is refused.
    #[cfg(feature = "test-wire")]
    pub fn savepoint(&mut self, name: &str) -> Result<(), PgError> {
        self.batch_execute_inner(&format!("SAVEPOINT {}", savepoint_name(name)?))
    }
    /// `SAVEPOINT <name>`; a name that is not a schema name is refused.
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn savepoint(&mut self, name: &str) -> Result<(), PgError> {
        self.batch_execute_inner(&format!("SAVEPOINT {}", savepoint_name(name)?))
    }

    #[cfg(feature = "test-wire")]
    pub fn release_savepoint(&mut self, name: &str) -> Result<(), PgError> {
        self.batch_execute_inner(&format!("RELEASE SAVEPOINT {}", savepoint_name(name)?))
    }
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn release_savepoint(&mut self, name: &str) -> Result<(), PgError> {
        self.batch_execute_inner(&format!("RELEASE SAVEPOINT {}", savepoint_name(name)?))
    }

    #[cfg(feature = "test-wire")]
    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), PgError> {
        self.batch_execute_inner(&format!("ROLLBACK TO SAVEPOINT {}", savepoint_name(name)?))
    }
    #[cfg(not(feature = "test-wire"))]
    pub(crate) fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), PgError> {
        self.batch_execute_inner(&format!("ROLLBACK TO SAVEPOINT {}", savepoint_name(name)?))
    }

    /// Read to ReadyForQuery; the first ErrorResponse is the answer (R5).
    fn collect(&mut self) -> Result<Vec<PgRows>, PgError> {
        let mut sets = Vec::new();
        let mut current = PgRows::default();
        let mut error = None;
        self.last_error_nonfatal = false;
        loop {
            let (tag, body) = match self.read() {
                Ok(frame) => frame,
                Err(e) => return Err(error.unwrap_or(e)),
            };
            if tag == b'Z' {
                let Some(&status) = body.first() else {
                    self.mark_broken();
                    return Err(error.unwrap_or_else(short));
                };
                self.status = status;
                // Re-queue any Close frames the server skipped (e.g. an error
                // earlier in the pipeline made PG discard until Sync).
                if !self.in_flight_close.is_empty() {
                    let mut retry: Vec<String> = self.in_flight_close.drain(..).collect();
                    retry.append(&mut self.pending_close);
                    self.pending_close = retry;
                }
                return error.map_or(Ok(sets), Err);
            }
            if let Err(e) = self.handle_message(tag, &body, &mut sets, &mut current, &mut error) {
                self.mark_broken();
                return Err(error.unwrap_or(e));
            }
        }
    }

    fn collect_raw(&mut self) -> Result<Vec<PgRawRows>, PgError> {
        let mut sets = Vec::new();
        let mut current = PgRawRows::default();
        let mut error = None;
        loop {
            let (tag, body) = match self.read() {
                Ok(frame) => frame,
                Err(e) => return Err(error.unwrap_or(e)),
            };
            if tag == b'Z' {
                let Some(&status) = body.first() else {
                    self.mark_broken();
                    return Err(short());
                };
                self.status = status;
                return error.map_or(Ok(sets), Err);
            }
            let mut b = Body(&body);
            let res = (|| -> Result<(), PgError> {
                match tag {
                    b'1' | b'2' | b'3' | b'n' | b't' | b'N' | b'A' | b'K' => {}
                    b's' => {
                        self.suspended = true;
                        sets.push(std::mem::take(&mut current));
                    }
                    b'S' => {
                        let (k, v) = (b.cstr()?, b.cstr()?);
                        self.parameters.push((k, v));
                    }
                    b'T' => {
                        current.columns.clear();
                        current.format_codes.clear();
                        let count = usize::try_from(b.i16()?).map_err(|_| short())?;
                        for _ in 0..count {
                            let name = b.cstr()?;
                            b.take(6)?;
                            let type_oid = b.i32()? as u32;
                            b.take(6)?;
                            let format_code = b.i16()?;
                            current.columns.push(PgColumn { name, type_oid });
                            current.format_codes.push(format_code);
                        }
                    }
                    b'D' => {
                        let count = usize::try_from(b.i16()?).map_err(|_| short())?;
                        let mut row = Vec::with_capacity(count);
                        for _ in 0..count {
                            let len = b.i32()?;
                            row.push(if len == -1 {
                                None
                            } else {
                                let len = usize::try_from(len).map_err(|_| short())?;
                                Some(b.take(len)?.to_vec())
                            });
                        }
                        current.rows.push(row);
                    }
                    b'C' => {
                        current.command = b.cstr()?;
                        sets.push(std::mem::take(&mut current));
                    }
                    b'I' => sets.push(std::mem::take(&mut current)),
                    b'E' => {
                        error.get_or_insert_with(|| parse_error(&body));
                    }
                    _ => return Err(PgError::client("protocol violation: unexpected message")),
                }
                Ok(())
            })();
            if let Err(e) = res {
                self.mark_broken();
                return Err(e);
            }
        }
    }

    fn handle_message(
        &mut self,
        tag: u8,
        body: &[u8],
        sets: &mut Vec<PgRows>,
        current: &mut PgRows,
        error: &mut Option<PgError>,
    ) -> Result<(), PgError> {
        let mut b = Body(body);
        match tag {
            b'1' => {
                if let Some((key, name)) = self.pending_parse.take() {
                    self.stmt_clock += 1;
                    self.prepared.insert(
                        key,
                        PreparedStmt {
                            name,
                            last_used: self.stmt_clock,
                        },
                    );
                }
            }
            b'3' => {
                self.in_flight_close.pop_front();
            }
            b'2' | b'n' | b't' | b'N' | b'A' | b'K' => {}
            b's' => {
                self.suspended = true;
                sets.push(std::mem::take(current));
            }
            b'S' => {
                let (k, v) = (b.cstr()?, b.cstr()?);
                self.parameters.push((k, v));
            }
            b'T' => {
                current.columns.clear();
                let count = usize::try_from(b.i16()?).map_err(|_| short())?;
                for _ in 0..count {
                    let name = b.cstr()?;
                    b.take(6)?;
                    let type_oid = b.i32()? as u32;
                    b.take(8)?;
                    current.columns.push(PgColumn { name, type_oid });
                }
            }
            b'D' => {
                let count = usize::try_from(b.i16()?).map_err(|_| short())?;
                let mut row = Vec::with_capacity(count);
                for _ in 0..count {
                    let len = b.i32()?;
                    row.push(if len == -1 {
                        None
                    } else {
                        let len = usize::try_from(len).map_err(|_| short())?;
                        Some(utf8(b.take(len)?)?)
                    });
                }
                current.rows.push(PgRow(row));
            }
            b'C' => {
                current.command = b.cstr()?;
                sets.push(std::mem::take(current));
            }
            b'I' => sets.push(std::mem::take(current)),
            b'E' => {
                if error.is_none() {
                    let (err, nonfatal) = parse_error_with_severity(body);
                    self.last_error_nonfatal = nonfatal;
                    *error = Some(err);
                }
            }
            _ => return Err(PgError::client("protocol violation: unexpected message")),
        }
        Ok(())
    }

    fn send_frame(&mut self, tag: u8, body: &[u8]) -> Result<(), PgError> {
        let mut out = Vec::new();
        frame(&mut out, Some(tag), body)?;
        self.send(&out)
    }

    fn send(&mut self, bytes: &[u8]) -> Result<(), PgError> {
        if self.broken {
            return Err(PgError::client("connection is broken"));
        }
        self.writer.write_all(bytes).map_err(|e| self.io(&e))
    }

    fn read(&mut self) -> Result<(u8, Vec<u8>), PgError> {
        let mut head = [0u8; 5];
        self.reader.read_exact(&mut head).map_err(|e| self.io(&e))?;
        let len = i32::from_be_bytes([head[1], head[2], head[3], head[4]]);
        let len = usize::try_from(len)
            .ok()
            .and_then(|l| l.checked_sub(4))
            .filter(|l| *l <= MAX_MESSAGE_BYTES)
            .ok_or_else(|| {
                self.mark_broken();
                PgError::client("protocol violation: bad message length")
            })?;
        let mut body = vec![0u8; len];
        self.reader.read_exact(&mut body).map_err(|e| self.io(&e))?;
        Ok((head[0], body))
    }

    fn mark_broken(&mut self) {
        self.broken = true;
        self.prepared.clear();
        self.pending_close.clear();
        self.in_flight_close.clear();
        self.pending_parse = None;
    }

    fn io(&mut self, e: &std::io::Error) -> PgError {
        self.mark_broken();
        PgError::client(&format!("store connection failed: {}", e.kind()))
    }
}

fn validate_extended(sql: &str, params: &[PgParam]) -> Result<(), PgError> {
    i16::try_from(params.len()).map_err(|_| PgError::client("too many parameters"))?;
    if sql.contains('\0') {
        return Err(PgError::client("text holds a NUL byte"));
    }
    for p in params {
        if let Some(v) = &p.value {
            if v.contains('\0') {
                return Err(PgError::client("text holds a NUL byte"));
            }
            i32::try_from(v.len()).map_err(|_| PgError::client("parameter too long"))?;
        }
    }
    Ok(())
}

fn build_extended(
    stmt_name: &str,
    parse_sql: Option<&str>,
    params: &[PgParam],
    max_rows: u32,
    pending_close: &[String],
) -> Result<Vec<u8>, PgError> {
    build_extended_with_formats(stmt_name, parse_sql, params, max_rows, pending_close, &[])
}

fn build_extended_with_formats(
    stmt_name: &str,
    parse_sql: Option<&str>,
    params: &[PgParam],
    max_rows: u32,
    pending_close: &[String],
    result_formats: &[i16],
) -> Result<Vec<u8>, PgError> {
    let n = i16::try_from(params.len()).map_err(|_| PgError::client("too many parameters"))?;
    let mut out = Vec::new();
    for name in pending_close {
        let mut close = vec![b'S'];
        cstr(&mut close, name)?;
        frame(&mut out, Some(b'C'), &close)?;
    }
    if let Some(sql) = parse_sql {
        let mut parse = Vec::new();
        cstr(&mut parse, stmt_name)?;
        cstr(&mut parse, sql)?;
        parse.extend_from_slice(&n.to_be_bytes());
        for p in params {
            parse.extend_from_slice(&p.type_oid.to_be_bytes());
        }
        frame(&mut out, Some(b'P'), &parse)?;
    }
    let mut bind = vec![0]; // unnamed portal
    cstr(&mut bind, stmt_name)?;
    bind.extend_from_slice(&0i16.to_be_bytes()); // text param format codes
    bind.extend_from_slice(&n.to_be_bytes());
    for p in params {
        match &p.value {
            None => bind.extend_from_slice(&(-1i32).to_be_bytes()),
            Some(v) => {
                if v.contains('\0') {
                    return Err(PgError::client("text holds a NUL byte"));
                }
                let len =
                    i32::try_from(v.len()).map_err(|_| PgError::client("parameter too long"))?;
                bind.extend_from_slice(&len.to_be_bytes());
                bind.extend_from_slice(v.as_bytes());
            }
        }
    }
    if result_formats.is_empty() {
        bind.extend_from_slice(&[0, 0]); // all text result format codes
    } else {
        let rf_len = i16::try_from(result_formats.len())
            .map_err(|_| PgError::client("too many result formats"))?;
        bind.extend_from_slice(&rf_len.to_be_bytes());
        for &code in result_formats {
            bind.extend_from_slice(&code.to_be_bytes());
        }
    }
    frame(&mut out, Some(b'B'), &bind)?;
    frame(&mut out, Some(b'D'), b"P\0")?;
    let mut execute = vec![0];
    execute.extend_from_slice(&max_rows.to_be_bytes());
    frame(&mut out, Some(b'E'), &execute)?;
    frame(&mut out, Some(b'S'), &[])?;
    Ok(out)
}

fn savepoint_name(name: &str) -> Result<&str, PgError> {
    if valid_name(name) {
        Ok(name)
    } else {
        Err(PgError::client("invalid savepoint name"))
    }
}

/// 18 random bytes of the operating system, in base64.
fn nonce() -> Result<String, PgError> {
    let mut bytes = [0u8; 18];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| PgError::client("no randomness for the SCRAM nonce"))?;
    Ok(base64_encode(&bytes))
}
