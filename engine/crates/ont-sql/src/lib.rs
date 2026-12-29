//! The default SQL store core (`specs/ont/store-sql.md`): one SQLite file a
//! domain, in WAL mode, under a directory given at open. The
//! plan of a schema change and the install it gates are in `plan`
//! (`specs/ont/schema-plan.md`).
pub use rusqlite;

mod install;
mod plan;
mod read;
mod select;
mod write;

pub use install::{Install, restore_views};
pub use plan::{MAX_PLAN_KEYS, Plan, PlanChange, PlanHead, PlanHeads, PlanPin, Planned, plan_over};
pub use read::{
    ActionLogQuery, AppliedAction, CandidatePushdown, DomainRead, HEADS_BY_KEYS_MAX, Head,
    HeadAccess, HeadWithRow, HistoryRow, InstallProvenance, LoggedAction, ObjectViewRow,
    PushdownForm, PushdownTerm, RefusedAction, RefusedActionsQuery, Snapshot, fold,
};
pub use select::{
    MAX_SELECT_ROWS, MAX_SELECT_STEPS, SQL_FUNCTIONS, SelectRefusal, SelectRows, SqlCell,
    run_select, types_read,
};
pub use write::{ActionRow, DomainWrite, Edit, FnCall, MAX_LOGGED_ANSWER_BYTES, Write};

use ont_core::schema::{Schema, SchemaPin, SchemaSet, Violation, codes, valid_name};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The tables of one domain's file.
pub const SCHEMA: &str = include_str!("../schema.sql");
pub const APPLICATION_ID: i64 = 1_330_533_459;
pub const USER_VERSION: i64 = 2;
/// The format a file may still hold at open, upgraded there (R32).
const UPGRADABLE_VERSION: i64 = 1;
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
const LOG_BUSY_TIMEOUT: Duration = Duration::from_millis(250);
const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

/// A refusal: `violations` is empty unless `code` is `schema_violation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub violations: Vec<Violation>,
}
impl Refusal {
    pub(crate) fn new(code: &'static str) -> Self {
        Self {
            code,
            violations: Vec::new(),
        }
    }
    pub(crate) fn store_failure() -> Self {
        Self::new("store_failure")
    }
    pub(crate) fn schema(violations: Vec<Violation>) -> Self {
        Self {
            code: "schema_violation",
            violations,
        }
    }
    pub(crate) fn violation(code: &'static str, pointer: impl Into<String>) -> Self {
        Self::schema(vec![Violation {
            code,
            pointer: pointer.into(),
            message: None,
        }])
    }
}
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code)?;
        for v in &self.violations {
            write!(f, " {v}")?;
        }
        Ok(())
    }
}
impl std::error::Error for Refusal {}

/// SQLITE_BUSY is `store_busy` (never retried); any other SQLite error `store_failure`.
pub(crate) fn db<T>(result: rusqlite::Result<T>) -> Result<T, Refusal> {
    result.map_err(|e| match e {
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::DatabaseBusy => {
            Refusal::new("store_busy")
        }
        _ => Refusal::store_failure(),
    })
}
pub(crate) fn to_i64(v: u64) -> Result<i64, Refusal> {
    i64::try_from(v).map_err(|_| Refusal::new("value_out_of_range"))
}
pub(crate) fn to_u64(v: i64) -> Result<u64, Refusal> {
    u64::try_from(v).map_err(|_| Refusal::store_failure())
}
pub(crate) fn esc(s: &str) -> String {
    s.replace('~', "~0").replace('/', "~1")
}
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}
fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// Backend-agnostic store interface (`specs/ont/store-sql.md` R42): multi-domain
/// schema management, snapshots, write transactions, trials, and backups.
pub trait StoreBackend {
    type Snapshot: DomainRead;
    type Write<'a>: DomainWrite<Snapshot = Self::Snapshot>;

    /// The schema set of the latest installs this store has read.
    fn schema_set(&self) -> &SchemaSet;
    /// The installed domains in name order.
    fn domains(&self) -> Vec<&str>;
    /// The domains opened in an immutable read-only mode (R41); empty on backends without one.
    fn immutable_domains(&self) -> &BTreeSet<String>;
    /// A read snapshot of `domain`.
    fn snapshot(&self, domain: &str) -> Result<Self::Snapshot, Refusal>;
    /// One write transaction on `domain`, committed when `f` returns `Ok`, rolled back otherwise.
    fn write<T>(
        &mut self,
        domain: &str,
        f: impl FnOnce(&mut Self::Write<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal>;
    /// One write transaction on `domain` through a shared store reference (R41).
    fn write_domain<T>(
        &self,
        domain: &str,
        f: impl FnOnce(&mut Self::Write<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal>;
    /// Append `calls` to `fn_calls` of `domain` (`fn.md` R32, R42;
    /// `store-pg.md` R27; `store-sql.md` R41): on PostgreSQL with
    /// `LOCK TABLE <schema>.schema_installs IN ROW SHARE MODE` (same lock
    /// order as an install, without blocking `SHARE ROW EXCLUSIVE` writers;
    /// only a running install blocks it, up to `LOCK_TIMEOUT_MS`); on SQLite
    /// with `BUSY_TIMEOUT` (10 s). `before` runs inside the transaction after
    /// the lock is held, before any insert. When `each_in_step` is true, each
    /// row runs in its own savepoint so a refused row leaves the others intact
    /// (`read-sql.md` R48).
    fn log_fn_calls(
        &self,
        domain: &str,
        calls: &[FnCall],
        each_in_step: bool,
        before: impl FnOnce() -> Result<(), Refusal>,
    ) -> Result<(), Refusal>;
    /// One write transaction on `domain` rolled back whatever `f` returns (R39).
    fn trial<T>(
        &mut self,
        domain: &str,
        f: impl FnOnce(&mut Self::Write<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal>;
    /// Copy `domain`'s state to `target` (R26).
    fn backup_to(&self, domain: &str, target: &Path) -> Result<(), Refusal>;
    /// Install a schema without plan/gate (R17).
    fn install_schema(&mut self, bytes: &[u8], install: &Install) -> Result<SchemaPin, Refusal>;
    /// Plan a candidate schema against the domain's latest install (`schema-plan.md`).
    fn plan_schema(&self, bytes: &[u8]) -> Result<Plan, Refusal>;
    /// Install a candidate schema through its plan (`schema-plan.md`).
    fn install_planned(
        &mut self,
        bytes: &[u8],
        install: &Install,
        backup: Option<&Path>,
    ) -> Result<Planned, Refusal>;
}

/// The store: the files of every domain under one directory and the schema
/// set their latest installs make.
pub struct Store {
    dir: PathBuf,
    files: BTreeMap<String, Connection>,
    set: SchemaSet,
    immutable: BTreeSet<String>,
    read_only: bool,
}

impl Store {
    /// Open the domain files under an existing directory; never creates it.
    pub fn open(dir: &Path) -> Result<Store, Refusal> {
        let dir = check_dir(dir)?;
        let paths = domain_paths(&dir)?;
        for path in paths.values() {
            check_file(path)?;
        }
        let mut files = BTreeMap::new();
        let mut installs = BTreeMap::new();
        for (domain, path) in paths {
            let connection = open_existing(&path)?;
            let latest = latest_install(&connection)?.ok_or_else(Refusal::store_failure)?;
            installs.insert(domain.clone(), latest);
            files.insert(domain, connection);
        }
        let set = load_set(&installs)?;
        Ok(Store {
            dir,
            files,
            set,
            immutable: BTreeSet::new(),
            read_only: false,
        })
    }

    /// Open every domain file under an existing directory read-only
    /// (`specs/ont/store-sql.md` R41); never creates a directory or writes to
    /// a file, and opens a WAL-mode file whose `-wal` or `-shm` is missing in
    /// a non-writable directory with `immutable=1` for this call only.
    pub fn open_read_only(dir: &Path) -> Result<Store, Refusal> {
        let dir = check_dir(dir)?;
        let paths = domain_paths(&dir)?;
        for path in paths.values() {
            check_file(path)?;
        }
        let mut files = BTreeMap::new();
        let mut installs = BTreeMap::new();
        let mut immutable = BTreeSet::new();
        for (domain, path) in paths {
            let (connection, is_immutable) = open_existing_read_only(&dir, &path)?;
            let latest = latest_install(&connection)?.ok_or_else(Refusal::store_failure)?;
            installs.insert(domain.clone(), latest);
            if is_immutable {
                immutable.insert(domain.clone());
            }
            files.insert(domain, connection);
        }
        let set = load_set(&installs)?;
        Ok(Store {
            dir,
            files,
            set,
            immutable,
            read_only: true,
        })
    }

    /// The domains whose files were opened with `immutable=1` (`specs/ont/store-sql.md` R41).
    pub fn immutable_domains(&self) -> &BTreeSet<String> {
        &self.immutable
    }

    /// The schema set of the latest installs this store has read.
    pub fn schema_set(&self) -> &SchemaSet {
        &self.set
    }

    /// The domains that have a file, in name order.
    pub fn domains(&self) -> Vec<&str> {
        self.files.keys().map(String::as_str).collect()
    }

    /// One IMMEDIATE transaction on the domain's file: commit when `f` returns
    /// `Ok`, roll back otherwise.
    pub fn write<T>(
        &mut self,
        domain: &str,
        f: impl FnOnce(&mut Write<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        if self.read_only {
            return Err(Refusal::store_failure());
        }
        let Store {
            dir, files, set, ..
        } = self;
        let connection = files
            .get_mut(domain)
            .ok_or_else(|| Refusal::new("unknown_domain"))?;
        let tx = db(connection.transaction_with_behavior(TransactionBehavior::Immediate))?;
        let refreshed = refresh(&tx, domain, set)?;
        let out = {
            let current = refreshed.as_ref().unwrap_or(set);
            let mut w = Write::new(tx, domain, current, dir)?;
            let out = f(&mut w)?;
            w.commit()?;
            out
        };
        if let Some(fresh) = refreshed {
            *set = fresh;
        }
        Ok(out)
    }

    /// Open only `domain`'s file read-write for one IMMEDIATE transaction and
    /// close it afterwards (`specs/ont/store-sql.md` R41). Used by read
    /// commands that open the store read-only and open a single domain file
    /// read-write only for an optional side-effect append.
    pub fn write_domain<T>(
        &self,
        domain: &str,
        f: impl FnOnce(&mut Write<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        self.write_domain_with_timeout(domain, LOG_BUSY_TIMEOUT, f)
    }

    /// Append `calls` to `fn_calls` of `domain` with the 10 s `BUSY_TIMEOUT`
    /// (`specs/ont/store-sql.md` R41, `specs/ont/fn.md` R32), running `before`
    /// inside the `IMMEDIATE` transaction before any insert.
    pub fn log_fn_calls(
        &self,
        domain: &str,
        calls: &[FnCall],
        each_in_step: bool,
        before: impl FnOnce() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        if !self.files.contains_key(domain) {
            return Err(Refusal::new("unknown_domain"));
        }
        if calls.is_empty() {
            return Ok(());
        }
        self.write_domain_with_timeout(domain, BUSY_TIMEOUT, |w| {
            before()?;
            for call in calls {
                if each_in_step {
                    if w.begin_step().is_ok() {
                        let ok = w.log_fn_call(call).is_ok();
                        let _ = w.end_step(ok);
                    }
                } else {
                    w.log_fn_call(call)?;
                }
            }
            Ok(())
        })
    }

    fn write_domain_with_timeout<T>(
        &self,
        domain: &str,
        timeout: Duration,
        f: impl FnOnce(&mut Write<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        if !self.files.contains_key(domain) {
            return Err(Refusal::new("unknown_domain"));
        }
        let path = self.domain_path(domain);
        check_file(&path)?;
        let mut connection = open_existing_with_timeout(&path, timeout)?;
        ensure_engine_indexes(&connection);
        let tx = db(connection.transaction_with_behavior(TransactionBehavior::Immediate))?;
        let refreshed = refresh(&tx, domain, &self.set)?;
        let current = refreshed.as_ref().unwrap_or(&self.set);
        let mut w = Write::new(tx, domain, current, &self.dir)?;
        let out = f(&mut w)?;
        w.commit()?;
        Ok(out)
    }

    /// One IMMEDIATE transaction on the domain's file over the set
    /// [`Store::write`] would check against, rolled back whatever `f`
    /// answers (`specs/ont/store-sql.md` R39): the answer is `f`'s and the
    /// store keeps the set it had.
    pub fn trial<T>(
        &mut self,
        domain: &str,
        f: impl FnOnce(&mut Write<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        if self.read_only {
            return Err(Refusal::store_failure());
        }
        let Store {
            dir, files, set, ..
        } = self;
        let connection = files
            .get_mut(domain)
            .ok_or_else(|| Refusal::new("unknown_domain"))?;
        let tx = db(connection.transaction_with_behavior(TransactionBehavior::Immediate))?;
        let refreshed = refresh(&tx, domain, set)?;
        let current = refreshed.as_ref().unwrap_or(set);
        let mut w = Write::new(tx, domain, current, dir)?;
        let out = f(&mut w);
        let rolled_back = w.rollback();
        let out = out?;
        rolled_back?;
        Ok(out)
    }

    /// A read-only connection to the domain's file, for its SQL views.
    pub fn reader(&self, domain: &str) -> Result<Connection, Refusal> {
        if !self.files.contains_key(domain) {
            return Err(Refusal::new("unknown_domain"));
        }
        open_reader(&self.dir, domain)
    }

    /// A read snapshot of the domain's file over [`Store::reader`]: one
    /// DEFERRED transaction whose first read is the file's latest install; an
    /// install other than the one this store read is `store_busy`.
    pub fn snapshot(&self, domain: &str) -> Result<Snapshot, Refusal> {
        if !self.files.contains_key(domain) {
            return Err(Refusal::new("unknown_domain"));
        }
        let (connection, immutable) = open_reader_mode(&self.dir, domain)?;
        Snapshot::begin(connection, domain, self.set.pin(domain), immutable)
    }

    /// The canonical directory the open checked (R1).
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// One copy of the domain's file into a new file `target` by
    /// `VACUUM INTO` (`specs/ont/store-sql.md` R26). Before any write it
    /// refuses an unknown domain (`unknown_domain`), a symbolic link at the
    /// target or one of its sidecars (`store_path_is_symlink`), a target or
    /// sidecar that exists (`backup_target_exists`) and a target that is not
    /// UTF-8 (`store_failure`).
    pub fn backup_to(&self, domain: &str, target: &Path) -> Result<(), Refusal> {
        if self.read_only {
            return Err(Refusal::store_failure());
        }
        let connection = self.connection(domain)?;
        refuse_linked(target)?;
        let exists = |p: &Path| std::fs::symlink_metadata(p).is_ok();
        if exists(target) || SIDECARS.iter().any(|s| exists(&sidecar(target, s))) {
            return Err(Refusal::new("backup_target_exists"));
        }
        let target = target.to_str().ok_or_else(Refusal::store_failure)?;
        db(connection.execute("VACUUM INTO ?1", rusqlite::params![target]))?;
        Ok(())
    }

    pub(crate) fn connection(&self, domain: &str) -> Result<&Connection, Refusal> {
        self.files
            .get(domain)
            .ok_or_else(|| Refusal::new("unknown_domain"))
    }
    fn domain_path(&self, domain: &str) -> PathBuf {
        self.dir.join(format!("{domain}.sqlite"))
    }

    /// The lock every install takes first (`specs/ont/schema-plan.md` R10):
    /// the canonical directory opened as a file and locked exclusively
    /// without waiting (would-block `store_busy`, another error
    /// `store_failure`); then the domain files are listed as [`Store::open`]
    /// lists them and the latest `(version, sha256)` of every domain but
    /// `own` is read through [`open_reader`]: a set of domains or a pin
    /// other than this store's set is `store_busy`. The lock is held until
    /// the answer is dropped.
    pub(crate) fn lock_for_install(&self, own: &str) -> Result<std::fs::File, Refusal> {
        let file = std::fs::File::open(&self.dir).map_err(|_| Refusal::store_failure())?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Err(Refusal::new("store_busy")),
            Err(std::fs::TryLockError::Error(_)) => return Err(Refusal::store_failure()),
        }
        let paths = domain_paths(&self.dir)?;
        let on_disk: BTreeSet<&str> = paths
            .keys()
            .map(String::as_str)
            .filter(|d| *d != own)
            .collect();
        let pins = self.set.pins();
        let known: BTreeSet<&str> = pins
            .keys()
            .map(String::as_str)
            .filter(|d| *d != own)
            .collect();
        if on_disk != known {
            return Err(Refusal::new("store_busy"));
        }
        for domain in on_disk {
            let reader = open_reader(&self.dir, domain)?;
            let latest: Option<(i64, String)> = db(reader
                .query_row(
                    "SELECT version,sha256 FROM schema_installs ORDER BY version DESC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional())?;
            let same = match (latest, pins.get(domain)) {
                (Some((version, sha256)), Some(pin)) => {
                    to_i64(pin.version)? == version && pin.sha256 == sha256
                }
                _ => false,
            };
            if !same {
                return Err(Refusal::new("store_busy"));
            }
        }
        Ok(file)
    }
}

impl StoreBackend for Store {
    type Snapshot = Snapshot;
    type Write<'a> = Write<'a>;

    fn schema_set(&self) -> &SchemaSet {
        Store::schema_set(self)
    }
    fn domains(&self) -> Vec<&str> {
        Store::domains(self)
    }
    fn immutable_domains(&self) -> &BTreeSet<String> {
        Store::immutable_domains(self)
    }
    fn snapshot(&self, domain: &str) -> Result<Self::Snapshot, Refusal> {
        Store::snapshot(self, domain)
    }
    fn write<T>(
        &mut self,
        domain: &str,
        f: impl FnOnce(&mut Self::Write<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        Store::write(self, domain, f)
    }
    fn write_domain<T>(
        &self,
        domain: &str,
        f: impl FnOnce(&mut Self::Write<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        Store::write_domain(self, domain, f)
    }
    fn log_fn_calls(
        &self,
        domain: &str,
        calls: &[FnCall],
        each_in_step: bool,
        before: impl FnOnce() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        Store::log_fn_calls(self, domain, calls, each_in_step, before)
    }
    fn trial<T>(
        &mut self,
        domain: &str,
        f: impl FnOnce(&mut Self::Write<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        Store::trial(self, domain, f)
    }
    fn backup_to(&self, domain: &str, target: &Path) -> Result<(), Refusal> {
        Store::backup_to(self, domain, target)
    }
    fn install_schema(&mut self, bytes: &[u8], install: &Install) -> Result<SchemaPin, Refusal> {
        Store::install_schema(self, bytes, install)
    }
    fn plan_schema(&self, bytes: &[u8]) -> Result<Plan, Refusal> {
        Store::plan_schema(self, bytes)
    }
    fn install_planned(
        &mut self,
        bytes: &[u8],
        install: &Install,
        backup: Option<&Path>,
    ) -> Result<Planned, Refusal> {
        Store::install_planned(self, bytes, install, backup)
    }
}

/// The entries `<n>.sqlite` of `dir` whose `<n>` is a valid schema name, by
/// domain (R2); other names are ignored.
fn domain_paths(dir: &Path) -> Result<BTreeMap<String, PathBuf>, Refusal> {
    let mut paths = BTreeMap::new();
    for entry in std::fs::read_dir(dir).map_err(|_| Refusal::store_failure())? {
        let entry = entry.map_err(|_| Refusal::store_failure())?;
        let name = entry.file_name();
        let Some(domain) = name.to_str().and_then(|n| n.strip_suffix(".sqlite")) else {
            continue;
        };
        if valid_name(domain) {
            paths.insert(domain.to_string(), dir.join(&name));
        }
    }
    Ok(paths)
}

/// The read-only connection of [`Store::reader`] to `<dir>/<domain>.sqlite`
/// (`specs/ont/store-sql.md` R20, R41).
pub(crate) fn open_reader(dir: &Path, domain: &str) -> Result<Connection, Refusal> {
    open_reader_mode(dir, domain).map(|(c, _)| c)
}

/// Open `<dir>/<domain>.sqlite` read-only, falling back to `immutable=1` when
/// the file is in WAL mode, `-wal` or `-shm` is missing, and `dir` is not
/// writable (`specs/ont/store-sql.md` R41).
pub(crate) fn open_reader_mode(dir: &Path, domain: &str) -> Result<(Connection, bool), Refusal> {
    open_read_only_file(dir, &dir.join(format!("{domain}.sqlite")))
}

/// Whether `path` holds a SQLite 3 database header whose read and write format
/// versions are both WAL (2).
fn is_wal_file(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 20];
    file.read_exact(&mut header).is_ok()
        && &header[..16] == b"SQLite format 3\0"
        && header[18] == 2
        && header[19] == 2
}

/// Whether creating a file inside `dir` fails with `EACCES` or `EROFS`.
/// Called only after a normal read-only open already failed on a WAL file
/// missing `-wal` or `-shm`.
fn dir_not_writable(dir: &Path) -> bool {
    use std::io::ErrorKind;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let probe = dir.join(format!(
        ".ont-ro-probe-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    match std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            false
        }
        Err(err) => matches!(
            err.kind(),
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
        ),
    }
}

/// SQLite `file:` URI for `path` with `immutable=1`, percent-encoding every
/// byte outside unreserved ASCII path characters.
fn immutable_uri(path: &Path) -> String {
    use std::fmt::Write;
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file:");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            uri.push(b as char);
        } else {
            let _ = write!(uri, "%{b:02X}");
        }
    }
    uri.push_str("?immutable=1");
    uri
}

/// Open `path` read-only (`SQLITE_OPEN_READ_ONLY`, `query_only=1`); when
/// normal open fails because `dir` is not writable and `-wal` or `-shm` is
/// missing on a WAL-mode file, open with URI `immutable=1` for this call only.
fn open_read_only_file(dir: &Path, path: &Path) -> Result<(Connection, bool), Refusal> {
    let sidecar_missing = std::fs::symlink_metadata(sidecar(path, "-wal")).is_err()
        || std::fs::symlink_metadata(sidecar(path, "-shm")).is_err();
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let normal = (|| -> rusqlite::Result<Connection> {
        let connection = Connection::open_with_flags(path, flags)?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        connection.execute_batch("PRAGMA query_only=1;")?;
        // Trigger WAL/SHM initialization now so a read-only directory without
        // sidecars surfaces immediately.
        let _: i64 = connection.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        Ok(connection)
    })();
    match normal {
        Ok(connection) => Ok((connection, false)),
        Err(err) => {
            let use_immutable = match &err {
                rusqlite::Error::SqliteFailure(f, _) => {
                    let is_ro_dir = f.extended_code == rusqlite::ffi::SQLITE_READONLY_DIRECTORY;
                    let is_ro_or_cantopen = matches!(
                        f.code,
                        rusqlite::ErrorCode::ReadOnly | rusqlite::ErrorCode::CannotOpen
                    );
                    sidecar_missing
                        && is_wal_file(path)
                        && (is_ro_dir || (is_ro_or_cantopen && dir_not_writable(dir)))
                }
                _ => false,
            };
            if !use_immutable {
                return db(Err(err));
            }
            let uri = immutable_uri(path);
            let imm_flags = OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW;
            let connection = db(Connection::open_with_flags(&uri, imm_flags))?;
            db(connection.busy_timeout(BUSY_TIMEOUT))?;
            db(connection.execute_batch("PRAGMA query_only=1;"))?;
            Ok((connection, true))
        }
    }
}

/// Open an existing domain file read-only and verify its identity, version
/// (1 or 2, without upgrading) and WAL mode (`specs/ont/store-sql.md` R41).
fn open_existing_read_only(dir: &Path, path: &Path) -> Result<(Connection, bool), Refusal> {
    let (connection, immutable) = open_read_only_file(dir, path)?;
    let app: i64 = db(connection.query_row("PRAGMA application_id", [], |r| r.get(0)))?;
    let version: i64 = db(connection.query_row("PRAGMA user_version", [], |r| r.get(0)))?;
    if app != APPLICATION_ID || (version != USER_VERSION && version != UPGRADABLE_VERSION) {
        return Err(Refusal::store_failure());
    }
    if !immutable {
        let mode: String = db(connection.query_row("PRAGMA journal_mode", [], |r| r.get(0)))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(Refusal::store_failure());
        }
    }
    Ok((connection, immutable))
}

/// Make a copy of [`Store::backup_to`] a domain file of this core and read
/// back its pin (`specs/ont/store-sql.md` R27): a link at the path or a
/// sidecar is `store_path_is_symlink`; a hard link (`st_nlink > 1`) is
/// `store_path_is_hardlinked`; the copy is opened read-write and never
/// created, its identity checked as R3, put in WAL mode, then its latest
/// install must be `pin` and its bytes must check as installed bytes with
/// that pin, else `backup_pin_mismatch`. The connection is closed before the
/// answer.
pub fn verify_copy(path: &Path, pin: &SchemaPin) -> Result<(), Refusal> {
    refuse_linked(path)?;
    let connection = db(Connection::open_with_flags(path, open_flags()))?;
    let answer = read_copy(&connection, pin);
    let closed = connection.close().map_err(|_| Refusal::store_failure());
    answer.and(closed)
}

/// Read-only verification of a SQLite domain copy (`file:<path>?immutable=1`,
/// zero writes, zero WAL/SHM side-files): rejects symlinks
/// (`store_path_is_symlink`) and hard links (`st_nlink != 1`,
/// `store_path_is_hardlinked`), checks `PRAGMA application_id`,
/// `PRAGMA user_version`, `PRAGMA integrity_check == "ok"`, `latest_install`
/// pin, and `Schema::check_installed_bytes`.
pub fn verify_copy_readonly(path: &Path, pin: &SchemaPin) -> Result<(), Refusal> {
    use std::os::unix::fs::MetadataExt;
    refuse_linked(path)?;
    let meta = std::fs::symlink_metadata(path).map_err(|_| Refusal::store_failure())?;
    if !meta.file_type().is_file() {
        return Err(Refusal::store_failure());
    }
    if meta.nlink() != 1 {
        return Err(Refusal::new("store_path_is_hardlinked"));
    }
    let uri = immutable_uri(path);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let connection = db(Connection::open_with_flags(&uri, flags))?;
    let answer = read_copy_readonly(&connection, pin);
    let closed = connection.close().map_err(|_| Refusal::store_failure());
    answer.and(closed)
}

fn check_integrity_ok(connection: &Connection) -> Result<(), Refusal> {
    let mut stmt = db(connection.prepare("PRAGMA integrity_check"))?;
    let rows = db(stmt.query_map([], |r| r.get::<_, String>(0)))?;
    let mut results = Vec::new();
    for row in rows {
        results.push(db(row)?);
    }
    if results.len() != 1 || results[0] != "ok" {
        return Err(Refusal::store_failure());
    }
    Ok(())
}

fn read_copy_readonly(connection: &Connection, pin: &SchemaPin) -> Result<(), Refusal> {
    db(connection.busy_timeout(BUSY_TIMEOUT))?;
    db(connection.execute_batch("PRAGMA query_only=1;"))?;
    let app: i64 = db(connection.query_row("PRAGMA application_id", [], |r| r.get(0)))?;
    let version: i64 = db(connection.query_row("PRAGMA user_version", [], |r| r.get(0)))?;
    if app != APPLICATION_ID || version != USER_VERSION {
        return Err(Refusal::store_failure());
    }
    check_integrity_ok(connection)?;
    let latest = latest_install(connection)?.ok_or_else(Refusal::store_failure)?;
    let mismatch = || Refusal::new("backup_pin_mismatch");
    if to_u64(latest.version)? != pin.version || latest.sha256 != pin.sha256 {
        return Err(mismatch());
    }
    match Schema::check_installed_bytes(&latest.bytes, &BTreeSet::new()) {
        Ok(checked) if checked.pin() == pin => Ok(()),
        _ => Err(mismatch()),
    }
}

fn read_copy(connection: &Connection, pin: &SchemaPin) -> Result<(), Refusal> {
    db(connection.busy_timeout(BUSY_TIMEOUT))?;
    let app: i64 = db(connection.query_row("PRAGMA application_id", [], |r| r.get(0)))?;
    let version: i64 = db(connection.query_row("PRAGMA user_version", [], |r| r.get(0)))?;
    if app != APPLICATION_ID || version != USER_VERSION {
        return Err(Refusal::store_failure());
    }
    set_wal(connection)?;
    let latest = latest_install(connection)?.ok_or_else(Refusal::store_failure)?;
    let mismatch = || Refusal::new("backup_pin_mismatch");
    if to_u64(latest.version)? != pin.version || latest.sha256 != pin.sha256 {
        return Err(mismatch());
    }
    match Schema::check_installed_bytes(&latest.bytes, &BTreeSet::new()) {
        Ok(checked) if checked.pin() == pin => Ok(()),
        _ => Err(mismatch()),
    }
}

fn is_hardlinked(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file() && m.nlink() > 1)
}

/// A symbolic link at `path` or at one of its sidecars is `store_path_is_symlink`;
/// a hard link (`st_nlink > 1`) is `store_path_is_hardlinked`.
fn refuse_linked(path: &Path) -> Result<(), Refusal> {
    if is_link(path) || SIDECARS.iter().any(|s| is_link(&sidecar(path, s))) {
        return Err(Refusal::new("store_path_is_symlink"));
    }
    if is_hardlinked(path) || SIDECARS.iter().any(|s| is_hardlinked(&sidecar(path, s))) {
        return Err(Refusal::new("store_path_is_hardlinked"));
    }
    Ok(())
}

/// `dir` and the parent of its absolute path are no symbolic links; `dir` is
/// an existing directory; the answer is its canonical path.
fn check_dir(dir: &Path) -> Result<PathBuf, Refusal> {
    let absolute: PathBuf = std::path::absolute(dir)
        .map_err(|_| Refusal::store_failure())?
        .components()
        .collect();
    if is_link(&absolute) || absolute.parent().is_some_and(is_link) {
        return Err(Refusal::new("store_path_is_symlink"));
    }
    if !std::fs::metadata(&absolute).is_ok_and(|m| m.is_dir()) {
        return Err(Refusal::new("store_not_found"));
    }
    std::fs::canonicalize(&absolute).map_err(|_| Refusal::store_failure())
}

/// A domain file and its sidecars are no symbolic links; the file is a regular file.
fn check_file(path: &Path) -> Result<(), Refusal> {
    if is_link(path) || SIDECARS.iter().any(|s| is_link(&sidecar(path, s))) {
        return Err(Refusal::new("store_path_is_symlink"));
    }
    let meta = std::fs::symlink_metadata(path).map_err(|_| Refusal::store_failure())?;
    if !meta.file_type().is_file() {
        return Err(Refusal::store_failure());
    }
    Ok(())
}

fn open_flags() -> OpenFlags {
    OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW
}

fn set_wal(connection: &Connection) -> Result<(), Refusal> {
    let mode: String = db(connection.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0)))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(Refusal::store_failure());
    }
    Ok(())
}

/// Open an existing domain file: identity and journal mode are read before
/// any pragma that writes; a file of version 1 is then upgraded (R32).
fn open_existing(path: &Path) -> Result<Connection, Refusal> {
    open_existing_with_timeout(path, BUSY_TIMEOUT)
}

fn open_existing_with_timeout(path: &Path, timeout: Duration) -> Result<Connection, Refusal> {
    let mut connection = db(Connection::open_with_flags(path, open_flags()))?;
    db(connection.busy_timeout(timeout))?;
    let app: i64 = db(connection.query_row("PRAGMA application_id", [], |r| r.get(0)))?;
    let version: i64 = db(connection.query_row("PRAGMA user_version", [], |r| r.get(0)))?;
    if app != APPLICATION_ID || (version != USER_VERSION && version != UPGRADABLE_VERSION) {
        return Err(Refusal::store_failure());
    }
    let mode: String = db(connection.query_row("PRAGMA journal_mode", [], |r| r.get(0)))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(Refusal::store_failure());
    }
    set_wal(&connection)?;
    db(connection.execute_batch("PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;"))?;
    if version == UPGRADABLE_VERSION {
        upgrade(&mut connection)?;
    }
    Ok(connection)
}

/// The `CREATE TABLE fn_calls` statement of [`SCHEMA`], without its `;`.
fn fn_calls_table() -> Result<&'static str, Refusal> {
    let start = SCHEMA
        .find("CREATE TABLE fn_calls (")
        .ok_or_else(Refusal::store_failure)?;
    let end = SCHEMA
        .get(start..)
        .and_then(|rest| rest.find("\n);"))
        .ok_or_else(Refusal::store_failure)?;
    SCHEMA
        .get(start..start + end + 2)
        .ok_or_else(Refusal::store_failure)
}

/// Single-source DDL for engine-internal SQLite indexes (`specs/ont/store-sql.md` R8).
/// A unit test asserts every statement appears verbatim in `schema.sql`.
pub const ENGINE_SQLITE_INDEXES: &[(&str, &str)] = &[
    (
        "fn_calls_by_call",
        "CREATE INDEX IF NOT EXISTS fn_calls_by_call ON fn_calls(function, parameters_sha256, seq);",
    ),
    (
        "action_log_by_outcome_seq",
        "CREATE INDEX IF NOT EXISTS action_log_by_outcome_seq ON action_log(outcome, seq DESC);",
    ),
];

/// Ensure every engine-internal index in [`ENGINE_SQLITE_INDEXES`] exists on
/// a file opened by `Store::write_domain` (`specs/ont/store-sql.md` R8):
/// fast-path lookup on `sqlite_master` filtered by `tbl_name`, then one
/// standalone statement per missing index with no `user_version` change and no
/// row rewritten. Only `SQLITE_READONLY`, `SQLITE_BUSY`, and `SQLITE_LOCKED`
/// are deferred silently for the next writable open; unexpected errors are
/// logged to stderr.
fn ensure_engine_indexes(connection: &Connection) {
    let mut present = BTreeSet::new();
    let names_sql = ENGINE_SQLITE_INDEXES
        .iter()
        .map(|(n, _)| format!("'{n}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let probe_sql = format!(
        "SELECT name FROM sqlite_master \
         WHERE type='index' \
           AND tbl_name IN ('fn_calls', 'action_log') \
           AND name IN ({names_sql})"
    );
    let query_res = connection.prepare(&probe_sql);
    match query_res {
        Ok(mut stmt) => match stmt.query_map([], |r| r.get::<_, String>(0)) {
            Ok(rows) => {
                for row in rows {
                    match row {
                        Ok(name) => {
                            present.insert(name);
                        }
                        Err(err) => {
                            if !is_deferrable_sqlite_index_error(&err) {
                                eprintln!("ont-sql: engine index probe row error: {err}");
                            }
                            return;
                        }
                    }
                }
            }
            Err(err) => {
                if !is_deferrable_sqlite_index_error(&err) {
                    eprintln!("ont-sql: engine index probe error: {err}");
                }
                return;
            }
        },
        Err(err) => {
            if !is_deferrable_sqlite_index_error(&err) {
                eprintln!("ont-sql: engine index probe prepare error: {err}");
            }
            return;
        }
    }
    for (name, statement) in ENGINE_SQLITE_INDEXES {
        if present.contains(*name) {
            continue;
        }
        if let Err(err) = connection.execute_batch(statement)
            && !is_deferrable_sqlite_index_error(&err)
        {
            eprintln!("ont-sql: failed to create engine index {name}: {err}");
        }
    }
}

fn is_deferrable_sqlite_index_error(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(
            rusqlite::ErrorCode::ReadOnly
                | rusqlite::ErrorCode::DatabaseBusy
                | rusqlite::ErrorCode::DatabaseLocked
        )
    )
}

/// Upgrade a file read as version 1 (`specs/ont/store-sql.md` R32): in one
/// IMMEDIATE transaction that reads `user_version` again, an empty
/// `fn_calls` is replaced by [`SCHEMA`]'s and the version becomes 2; a row
/// in it is `store_upgrade_required` and leaves the file unchanged; a file
/// another open upgraded meanwhile is left as it is.
fn upgrade(connection: &mut Connection) -> Result<(), Refusal> {
    let table = fn_calls_table()?;
    let tx = db(connection.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let version: i64 = db(tx.query_row("PRAGMA user_version", [], |r| r.get(0)))?;
    if version != UPGRADABLE_VERSION {
        return Ok(());
    }
    let rows: i64 = db(tx.query_row("SELECT count(*) FROM fn_calls", [], |r| r.get(0)))?;
    if rows != 0 {
        return Err(Refusal::new("store_upgrade_required"));
    }
    db(tx.execute_batch(&format!(
        "DROP TABLE fn_calls; {table}; PRAGMA user_version = {USER_VERSION};"
    )))?;
    db(tx.commit())
}

/// Configure a file `create_new` has just made and create its tables.
pub(crate) fn open_new(path: &Path) -> Result<Connection, Refusal> {
    let connection = db(Connection::open_with_flags(path, open_flags()))?;
    db(connection.busy_timeout(BUSY_TIMEOUT))?;
    db(connection.execute_batch("PRAGMA page_size=16384;"))?;
    set_wal(&connection)?;
    db(connection.execute_batch("PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;"))?;
    Ok(connection)
}

pub(crate) struct LatestInstall {
    version: i64,
    sha256: String,
    bytes: Vec<u8>,
}

fn latest_install(connection: &Connection) -> Result<Option<LatestInstall>, Refusal> {
    db(connection
        .query_row(
            "SELECT version,sha256,bytes FROM schema_installs ORDER BY version DESC LIMIT 1",
            [],
            |r| {
                Ok(LatestInstall {
                    version: r.get(0)?,
                    sha256: r.get(1)?,
                    bytes: r.get(2)?,
                })
            },
        )
        .optional())
}

fn verify_pin(pin: &SchemaPin, domain: &str, install: &LatestInstall) -> Result<(), Refusal> {
    if pin.domain != domain
        || pin.version != to_u64(install.version)?
        || pin.sha256 != install.sha256
    {
        return Err(Refusal::new("schema_pin_mismatch"));
    }
    Ok(())
}

fn invalid_schema() -> Refusal {
    Refusal::violation(codes::INVALID_SCHEMA, String::new())
}

/// The schema set of every file's latest install, each re-verified against
/// the other files' object type names and its own row.
fn load_set(installs: &BTreeMap<String, LatestInstall>) -> Result<SchemaSet, Refusal> {
    let mut parsed = Vec::new();
    for install in installs.values() {
        parsed.push(Schema::parse(&install.bytes).map_err(|_| invalid_schema())?);
    }
    let mut checked = Vec::new();
    for (i, (domain, install)) in installs.iter().enumerate() {
        let others: BTreeSet<String> = parsed
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .flat_map(|(_, s)| s.object_types.keys().cloned())
            .collect();
        let c = Schema::check_installed_bytes(&install.bytes, &others).map_err(Refusal::schema)?;
        verify_pin(c.pin(), domain, install)?;
        checked.push(c);
    }
    SchemaSet::installed(checked).map_err(Refusal::schema)
}

/// The object type names of every domain of `set` but `domain`.
pub(crate) fn other_types(set: &SchemaSet, domain: &str) -> BTreeSet<String> {
    set.pins()
        .keys()
        .filter(|d| d.as_str() != domain)
        .filter_map(|d| set.schema(d))
        .flat_map(|s| s.object_types.keys().cloned())
        .collect()
}

/// Inside a transaction: when the file's latest install differs from the
/// cached pin, re-read and re-verify it; the answer is the set to use.
pub(crate) fn refresh(
    tx: &Connection,
    domain: &str,
    set: &SchemaSet,
) -> Result<Option<SchemaSet>, Refusal> {
    let latest: Option<(i64, String)> = db(tx
        .query_row(
            "SELECT version,sha256 FROM schema_installs ORDER BY version DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional())?;
    let Some((version, sha256)) = latest else {
        return Err(Refusal::store_failure());
    };
    if let Some(pin) = set.pin(domain)
        && to_i64(pin.version)? == version
        && pin.sha256 == sha256
    {
        return Ok(None);
    }
    let install = latest_install(tx)?.ok_or_else(Refusal::store_failure)?;
    let checked = Schema::check_installed_bytes(&install.bytes, &other_types(set, domain))
        .map_err(Refusal::schema)?;
    verify_pin(checked.pin(), domain, &install)?;
    Ok(Some(set.with_domain(checked).map_err(Refusal::schema)?))
}
