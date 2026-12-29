//! The backend of a store directory (`specs/ont/store-pg.md` R36 to R40):
//! the SQLite files of the directory, or, when its marker `backend.json`
//! names PostgreSQL, the marker's domains on a PostgreSQL server reached
//! over a Unix socket as the marker's role. Every caller of the `ont`
//! crate opens, reads and writes a store through [`Store`], [`Snapshot`]
//! and [`Write`], which delegate to `ont-sql` or `ont-pg`.
use crate::sql::{map_open, sql_err};
use crate::{Failure, Refusal};
use ont_core::schema::{FunctionDef, Schema, SchemaPin, SchemaSet, valid_name};
use ont_pg::{PgConfig, PgDomain, PgSnapshot, PgStore, PgStoreConfig};
use ont_sql::{
    ActionLogQuery, ActionRow, AppliedAction, DomainRead, DomainWrite, Edit, FnCall, Head,
    HeadAccess, HeadWithRow, HistoryRow, Install, InstallProvenance, LoggedAction, ObjectViewRow,
    Plan, Planned, RefusedAction, RefusedActionsQuery, SelectRefusal, SelectRows, StoreBackend,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

/// The marker's file name in the store directory (R36).
pub(crate) const MARKER: &str = "backend.json";
/// The cutover freeze flag in the store directory (DESIGN H2 step 1).
pub(crate) const FREEZE_FLAG: &str = "freeze.json";
/// The soak schema-freeze flag in the store directory (DESIGN H11 a / H12 a).
pub(crate) const SCHEMA_FREEZE_FLAG: &str = "schema-freeze.json";
/// The bytes a marker or freeze flag holds at most (R36).
pub(crate) const MARKER_MAX: u64 = 4096;
/// The members of a marker naming PostgreSQL; all but `scratch` are required (R37).
const PG_MEMBERS: [&str; 7] = [
    "backend",
    "socket_dir",
    "port",
    "database",
    "user",
    "domains",
    "scratch",
];
/// The members of one domain of the marker, each required (R37).
const DOMAIN_MEMBERS: [&str; 2] = ["name", "pg_schema"];

/// A store directory opened on its backend (R38).
pub(crate) struct Store {
    dir: PathBuf,
    backend: Backend,
    scratch: bool,
}

/// The backend a store directory serves its domains from. One is opened a
/// command, so the size of the larger variant costs nothing.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Backend {
    Sql(ont_sql::Store),
    Pg(ont_pg::PgStore),
}

impl Store {
    /// Open `dir` read-write (`specs/ont/read-sql.md` R3): its marker is
    /// read first (R36); without one, or naming SQLite, the SQLite files.
    #[track_caller]
    pub(crate) fn open(dir: &Path) -> Result<Store, Failure> {
        match marker(dir)? {
            Marker::Sqlite => map_open(ont_sql::Store::open(dir), dir).map(Store::from_sql),
            Marker::Pg(canonical, config, scratch) => Store::open_pg(canonical, *config, scratch),
        }
    }

    /// Open `dir` read-only (`specs/ont/read-sql.md` R39); on PostgreSQL as
    /// [`Store::open`], the role's grants deciding what it may write.
    #[track_caller]
    pub(crate) fn open_read_only(dir: &Path) -> Result<Store, Failure> {
        match marker(dir)? {
            Marker::Sqlite => {
                map_open(ont_sql::Store::open_read_only(dir), dir).map(Store::from_sql)
            }
            Marker::Pg(canonical, config, scratch) => Store::open_pg(canonical, *config, scratch),
        }
    }

    #[track_caller]
    fn open_pg(dir: PathBuf, config: PgStoreConfig, scratch: bool) -> Result<Store, Failure> {
        let pg = PgStore::open(config).map_err(sql_err)?;
        Ok(Store {
            dir,
            backend: Backend::Pg(pg),
            scratch,
        })
    }

    /// The facade of an SQLite store opened by other means (a scenario's
    /// private copy).
    pub(crate) fn from_sql(store: ont_sql::Store) -> Store {
        Store {
            dir: store.dir().to_path_buf(),
            backend: Backend::Sql(store),
            scratch: false,
        }
    }

    /// The store directory, canonical, on both backends.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// A read connection of an SQLite domain file (tests only).
    #[cfg(test)]
    pub(crate) fn reader(
        &self,
        domain: &str,
    ) -> Result<ont_sql::rusqlite::Connection, ont_sql::Refusal> {
        match &self.backend {
            Backend::Sql(s) => s.reader(domain),
            Backend::Pg(_) => Err(failure()),
        }
    }

    /// Refuse mutations while `<store>/freeze.json` is present, a symlink, or unreadable.
    #[track_caller]
    pub(crate) fn check_not_frozen(&self) -> Result<(), Failure> {
        check_freeze(&self.dir).map_err(flag_failure)
    }

    /// Refuse schema installs touching a domain listed in `<store>/schema-freeze.json`,
    /// or when the flag is a symlink, unreadable, oversized, or invalid JSON.
    #[track_caller]
    pub(crate) fn check_schema_not_frozen(&self, domain: Option<&str>) -> Result<(), Failure> {
        check_schema_freeze(&self.dir, domain).map_err(flag_failure)
    }

    /// True when this store directory is backed by PostgreSQL (`backend.json`).
    pub(crate) fn is_pg(&self) -> bool {
        matches!(&self.backend, Backend::Pg(_))
    }

    /// Return a `DdlTarget` for a configured PostgreSQL domain so CLI
    /// post-commit hooks (`ont schema install`) can run online index
    /// reconciliation on a separate direct connection outside any transaction.
    pub(crate) fn domain_ddl_target(&self, domain: &str) -> Option<ont_pg::DdlTarget> {
        match &self.backend {
            Backend::Sql(_) => None,
            Backend::Pg(p) => p.domain_ddl_target(domain),
        }
    }

    /// A command that writes files of the directory beside the domain files
    /// (`ont backup`, or `ont scenario` with a candidate schema) runs on SQLite
    /// only: on PostgreSQL it answers `store_failure` before any effect
    /// (`specs/ont/store-pg.md` R29, R40).
    #[track_caller]
    pub(crate) fn files_only(&self) -> Result<(), Failure> {
        match &self.backend {
            Backend::Sql(_) => Ok(()),
            Backend::Pg(_) => Err(sql_err(ont_sql::Refusal {
                code: "store_failure",
                violations: Vec::new(),
            })),
        }
    }

    /// A scenario without a candidate schema runs on SQLite, or on a PostgreSQL
    /// store whose marker sets `"scratch": true` (`specs/ont/store-pg.md` R37,
    /// R40); any other PostgreSQL store answers `store_failure` before the
    /// first write lock.
    #[track_caller]
    pub(crate) fn scenario_allowed(&self, has_candidate_schema: bool) -> Result<(), Failure> {
        match &self.backend {
            Backend::Sql(_) => Ok(()),
            Backend::Pg(_) if !has_candidate_schema && self.scratch => Ok(()),
            Backend::Pg(_) => Err(sql_err(ont_sql::Refusal {
                code: "store_failure",
                violations: Vec::new(),
            })),
        }
    }
}

impl StoreBackend for Store {
    type Snapshot = Snapshot;
    type Write<'a> = Write<'a>;

    fn schema_set(&self) -> &SchemaSet {
        match &self.backend {
            Backend::Sql(s) => s.schema_set(),
            Backend::Pg(p) => p.schema_set(),
        }
    }
    fn domains(&self) -> Vec<&str> {
        match &self.backend {
            Backend::Sql(s) => s.domains(),
            Backend::Pg(p) => p.domains(),
        }
    }
    fn immutable_domains(&self) -> &BTreeSet<String> {
        match &self.backend {
            Backend::Sql(s) => s.immutable_domains(),
            Backend::Pg(p) => p.immutable_domains(),
        }
    }
    fn snapshot(&self, domain: &str) -> Result<Snapshot, ont_sql::Refusal> {
        match &self.backend {
            Backend::Sql(s) => s.snapshot(domain).map(Snapshot::Sql),
            Backend::Pg(p) => p.snapshot(domain).map(Snapshot::Pg),
        }
    }
    fn write<T>(
        &mut self,
        domain: &str,
        f: impl FnOnce(&mut Write<'_>) -> Result<T, ont_sql::Refusal>,
    ) -> Result<T, ont_sql::Refusal> {
        let dir = self.dir.clone();
        check_freeze(&dir)?;
        match &mut self.backend {
            Backend::Sql(s) => StoreBackend::write(s, domain, |w| {
                // Re-check after acquiring the backend write lock to close the in-flight race.
                check_freeze(&dir)?;
                f(&mut Write::Sql(w))
            }),
            Backend::Pg(p) => p.write(domain, |w| {
                check_freeze(&dir)?;
                f(&mut Write::Pg(w))
            }),
        }
    }
    fn write_domain<T>(
        &self,
        domain: &str,
        f: impl FnOnce(&mut Write<'_>) -> Result<T, ont_sql::Refusal>,
    ) -> Result<T, ont_sql::Refusal> {
        let dir = self.dir.clone();
        check_freeze(&dir)?;
        match &self.backend {
            Backend::Sql(s) => StoreBackend::write_domain(s, domain, |w| {
                // Re-check after acquiring the backend write lock to close the in-flight race.
                check_freeze(&dir)?;
                f(&mut Write::Sql(w))
            }),
            Backend::Pg(p) => p.write_domain(domain, |w| {
                check_freeze(&dir)?;
                f(&mut Write::Pg(w))
            }),
        }
    }
    fn log_fn_calls(
        &self,
        domain: &str,
        calls: &[FnCall],
        each_in_step: bool,
        before: impl FnOnce() -> Result<(), ont_sql::Refusal>,
    ) -> Result<(), ont_sql::Refusal> {
        let dir = self.dir.clone();
        check_freeze(&dir)?;
        let guard = || {
            // Re-check after acquiring the backend transaction/lock to close the in-flight race.
            check_freeze(&dir)?;
            before()
        };
        match &self.backend {
            Backend::Sql(s) => StoreBackend::log_fn_calls(s, domain, calls, each_in_step, guard),
            Backend::Pg(p) => p.log_fn_calls(domain, calls, each_in_step, guard),
        }
    }
    fn trial<T>(
        &mut self,
        domain: &str,
        f: impl FnOnce(&mut Write<'_>) -> Result<T, ont_sql::Refusal>,
    ) -> Result<T, ont_sql::Refusal> {
        match &mut self.backend {
            Backend::Sql(s) => StoreBackend::trial(s, domain, |w| f(&mut Write::Sql(w))),
            Backend::Pg(p) => p.trial(domain, |w| f(&mut Write::Pg(w))),
        }
    }
    fn backup_to(&self, domain: &str, target: &Path) -> Result<(), ont_sql::Refusal> {
        match &self.backend {
            Backend::Sql(s) => StoreBackend::backup_to(s, domain, target),
            Backend::Pg(p) => p.backup_to(domain, target),
        }
    }
    fn install_schema(
        &mut self,
        bytes: &[u8],
        install: &Install,
    ) -> Result<SchemaPin, ont_sql::Refusal> {
        check_freeze(&self.dir)?;
        let domain = Schema::parse(bytes).ok().map(|s| s.domain);
        check_schema_freeze(&self.dir, domain.as_deref())?;
        match &mut self.backend {
            Backend::Sql(s) => StoreBackend::install_schema(s, bytes, install),
            Backend::Pg(p) => p.install_schema(bytes, install),
        }
    }
    fn plan_schema(&self, bytes: &[u8]) -> Result<Plan, ont_sql::Refusal> {
        match &self.backend {
            Backend::Sql(s) => StoreBackend::plan_schema(s, bytes),
            Backend::Pg(p) => p.plan_schema(bytes),
        }
    }
    fn install_planned(
        &mut self,
        bytes: &[u8],
        install: &Install,
        backup: Option<&Path>,
    ) -> Result<Planned, ont_sql::Refusal> {
        check_freeze(&self.dir)?;
        let domain = Schema::parse(bytes).ok().map(|s| s.domain);
        check_schema_freeze(&self.dir, domain.as_deref())?;
        match &mut self.backend {
            Backend::Sql(s) => StoreBackend::install_planned(s, bytes, install, backup),
            Backend::Pg(p) => StoreBackend::install_planned(p, bytes, install, backup),
        }
    }
}

/// A read snapshot of one domain on either backend.
pub(crate) enum Snapshot {
    Sql(ont_sql::Snapshot),
    Pg(PgSnapshot),
}

impl Snapshot {
    /// Whether the domain file was opened `immutable=1`
    /// (`specs/ont/read-sql.md` R39); never on PostgreSQL.
    pub(crate) fn is_immutable(&self) -> bool {
        match self {
            Snapshot::Sql(s) => s.is_immutable(),
            Snapshot::Pg(_) => false,
        }
    }
    /// Run one read of a read list inside a PostgreSQL savepoint (`ont_read`)
    /// so a failed statement does not abort the next read; on SQLite runs `f`
    /// directly. Ends with `store_failure` if the connection breaks or the
    /// savepoint cannot be established or restored.
    pub(crate) fn in_read<T>(
        &self,
        f: impl FnOnce() -> T,
        is_err: impl FnOnce(&T) -> bool,
    ) -> Result<T, Failure> {
        let Snapshot::Pg(pg) = self else {
            return Ok(f());
        };
        pg.begin_read().map_err(sql_err)?;
        let out = f();
        if pg.is_broken() {
            return Err(sql_err(ont_sql::Refusal {
                code: "store_failure",
                violations: Vec::new(),
            }));
        }
        let restored = if is_err(&out) || pg.in_aborted_tx() {
            pg.rollback_read()
        } else {
            pg.release_read()
        };
        if pg.is_broken() {
            return Err(sql_err(ont_sql::Refusal {
                code: "store_failure",
                violations: Vec::new(),
            }));
        }
        restored.map_err(sql_err)?;
        Ok(out)
    }
    fn read(&self) -> &dyn DomainRead {
        match self {
            Snapshot::Sql(s) => s,
            Snapshot::Pg(p) => p,
        }
    }
}

/// One write transaction of one domain on either backend.
pub(crate) enum Write<'a> {
    Sql(&'a mut (dyn DomainWrite<Snapshot = ont_sql::Snapshot> + 'a)),
    Pg(&'a mut (dyn DomainWrite<Snapshot = PgSnapshot> + 'a)),
}

impl Write<'_> {
    fn read(&self) -> &dyn DomainRead {
        match self {
            Write::Sql(w) => &**w,
            Write::Pg(w) => &**w,
        }
    }
}

/// The reads of [`DomainRead`] on whatever `$self.read()` answers.
macro_rules! delegate_reads {
    () => {
        fn head(&self, object_type: &str, key: &str) -> Result<Option<Head>, ont_sql::Refusal> {
            self.read().head(object_type, key)
        }
        fn history(
            &self,
            object_type: &str,
            key: &str,
        ) -> Result<Vec<HistoryRow>, ont_sql::Refusal> {
            self.read().history(object_type, key)
        }
        fn head_row(&self, head: &Head) -> Result<HistoryRow, ont_sql::Refusal> {
            self.read().head_row(head)
        }
        fn heads_by_keys(
            &self,
            keys: &[(&str, &str)],
        ) -> Result<Vec<HeadWithRow>, ont_sql::Refusal> {
            self.read().heads_by_keys(keys)
        }
        fn head_access(
            &self,
            object_type: &str,
            key: &str,
        ) -> Result<Option<HeadAccess>, ont_sql::Refusal> {
            self.read().head_access(object_type, key)
        }
        fn scan_heads(
            &self,
            object_type: &str,
            after_key: Option<&str>,
            limit: usize,
        ) -> Result<Vec<HeadAccess>, ont_sql::Refusal> {
            self.read().scan_heads(object_type, after_key, limit)
        }
        fn live_keys(
            &self,
            object_type: &str,
            limit: usize,
        ) -> Result<Vec<String>, ont_sql::Refusal> {
            self.read().live_keys(object_type, limit)
        }
        fn object_view_page(
            &self,
            object_type: &str,
            after_key: Option<&str>,
            limit: usize,
        ) -> Result<Vec<ObjectViewRow>, ont_sql::Refusal> {
            self.read().object_view_page(object_type, after_key, limit)
        }
        fn object_view_projected_page(
            &self,
            object_type: &str,
            after_key: Option<&str>,
            limit: usize,
            props: &[&str],
            pushdown: Option<&ont_sql::CandidatePushdown>,
        ) -> Result<Option<Vec<ObjectViewRow>>, ont_sql::Refusal> {
            self.read()
                .object_view_projected_page(object_type, after_key, limit, props, pushdown)
        }
        fn latest_install_provenance(&self) -> Result<InstallProvenance, ont_sql::Refusal> {
            self.read().latest_install_provenance()
        }
        fn history_page(
            &self,
            before_seq: Option<i64>,
            limit: usize,
        ) -> Result<Vec<HistoryRow>, ont_sql::Refusal> {
            self.read().history_page(before_seq, limit)
        }
        fn action_log_page(
            &self,
            query: &ActionLogQuery,
            limit: usize,
        ) -> Result<Vec<AppliedAction>, ont_sql::Refusal> {
            self.read().action_log_page(query, limit)
        }
        fn refused_actions_page(
            &self,
            query: &RefusedActionsQuery,
            limit: usize,
        ) -> Result<Vec<RefusedAction>, ont_sql::Refusal> {
            self.read().refused_actions_page(query, limit)
        }
        fn types_read(
            &self,
            schema: &Schema,
            def: &FunctionDef,
        ) -> Result<BTreeSet<String>, SelectRefusal> {
            self.read().types_read(schema, def)
        }
        fn run_select(
            &self,
            schema: &Schema,
            def: &FunctionDef,
            args: &BTreeMap<String, Value>,
            now: u64,
        ) -> Result<SelectRows, SelectRefusal> {
            self.read().run_select(schema, def, args, now)
        }
        fn action_count(&self) -> Result<usize, ont_sql::Refusal> {
            self.read().action_count()
        }
        fn find_action(&self, action_id: &str) -> Result<Option<LoggedAction>, ont_sql::Refusal> {
            self.read().find_action(action_id)
        }
        fn last_applied_seq(&self) -> Result<Option<u64>, ont_sql::Refusal> {
            self.read().last_applied_seq()
        }
    };
}

impl DomainRead for Snapshot {
    delegate_reads!();
}

impl DomainRead for Write<'_> {
    delegate_reads!();
}

impl DomainWrite for Write<'_> {
    type Snapshot = Snapshot;

    fn begin_step(&mut self) -> Result<(), ont_sql::Refusal> {
        match self {
            Write::Sql(w) => w.begin_step(),
            Write::Pg(w) => w.begin_step(),
        }
    }
    fn end_step(&mut self, keep: bool) -> Result<(), ont_sql::Refusal> {
        match self {
            Write::Sql(w) => w.end_step(keep),
            Write::Pg(w) => w.end_step(keep),
        }
    }
    fn schema_set(&self) -> &SchemaSet {
        match self {
            Write::Sql(w) => w.schema_set(),
            Write::Pg(w) => w.schema_set(),
        }
    }
    fn append(&mut self, edit: &Edit) -> Result<i64, ont_sql::Refusal> {
        match self {
            Write::Sql(w) => w.append(edit),
            Write::Pg(w) => w.append(edit),
        }
    }
    fn renew(
        &mut self,
        object_type: &str,
        key: &str,
        observed_at: u64,
        fresh_until: u64,
    ) -> Result<(), ont_sql::Refusal> {
        match self {
            Write::Sql(w) => w.renew(object_type, key, observed_at, fresh_until),
            Write::Pg(w) => w.renew(object_type, key, observed_at, fresh_until),
        }
    }
    fn log_action(&mut self, row: &ActionRow) -> Result<i64, ont_sql::Refusal> {
        match self {
            Write::Sql(w) => w.log_action(row),
            Write::Pg(w) => w.log_action(row),
        }
    }
    fn log_fn_call(&mut self, call: &FnCall) -> Result<i64, ont_sql::Refusal> {
        match self {
            Write::Sql(w) => w.log_fn_call(call),
            Write::Pg(w) => w.log_fn_call(call),
        }
    }
    fn snapshot_of(&self, domain: &str) -> Result<Snapshot, ont_sql::Refusal> {
        match self {
            Write::Sql(w) => w.snapshot_of(domain).map(Snapshot::Sql),
            Write::Pg(w) => w.snapshot_of(domain).map(Snapshot::Pg),
        }
    }
}

/// What a store directory's marker names (R36, R37).
enum Marker {
    /// No marker, or one naming SQLite: the directory's SQLite files.
    Sqlite,
    /// The canonical directory, the PostgreSQL store the marker names, and
    /// whether the marker marks it as scratch.
    Pg(PathBuf, Box<PgStoreConfig>, bool),
}

/// The marker of `dir`, read once (R36): none is SQLite and leaves the
/// open exactly as without this module; a marker that is a symbolic link
/// is `store_path_is_symlink`; one that is not a regular file of at most
/// [`MARKER_MAX`] bytes, or whose members R37 refuses, is
/// `backend_marker_invalid`. Nothing connects before the marker is whole.
#[track_caller]
fn marker(dir: &Path) -> Result<Marker, Failure> {
    if std::fs::symlink_metadata(dir.join(MARKER)).is_err() {
        return Ok(Marker::Sqlite);
    }
    let canonical = map_open(check_dir(dir), dir)?;
    let path = canonical.join(MARKER);
    let meta = std::fs::symlink_metadata(&path).map_err(|_| store_failure())?;
    if meta.file_type().is_symlink() {
        return map_open(Err(symlink()), dir);
    }
    if !meta.file_type().is_file() || meta.len() > MARKER_MAX {
        return Err(invalid("", "a regular file of at most 4096 bytes"));
    }
    let bytes = read_marker(&path).or_else(|e| map_open(Err(e), dir))?;
    if bytes.len() as u64 > MARKER_MAX {
        return Err(invalid("", "a regular file of at most 4096 bytes"));
    }
    match parse_marker(&bytes)? {
        None => Ok(Marker::Sqlite),
        Some((config, scratch)) => Ok(Marker::Pg(canonical, Box::new(config), scratch)),
    }
}

/// The bytes of the marker, at most one more than [`MARKER_MAX`]: opened
/// without following a symbolic link and checked a regular file once open.
fn read_marker(path: &Path) -> Result<Vec<u8>, ont_sql::Refusal> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let fd = match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::LOOP) => return Err(symlink()),
        Err(_) => return Err(failure()),
    };
    let file = std::fs::File::from(fd);
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(failure());
    }
    let mut bytes = Vec::new();
    file.take(MARKER_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| failure())?;
    Ok(bytes)
}

fn frozen(code: &'static str) -> ont_sql::Refusal {
    ont_sql::Refusal {
        code,
        violations: Vec::new(),
    }
}

#[track_caller]
fn flag_failure(e: ont_sql::Refusal) -> Failure {
    match e.code {
        "store_path_is_symlink" => Refusal::input(
            "store_path_is_symlink",
            "--sql-store",
            "the store path, parent directories and adjacent files must not be symbolic links",
        )
        .into(),
        _ => sql_err(e),
    }
}

/// Read an optional flag file in `dir` without following symlinks, bounded to
/// [`MARKER_MAX`] bytes. Only `NotFound` counts as absent; any other error,
/// non-regular file, or oversized file fails closed with `fail_code`.
fn read_flag(
    dir: &Path,
    name: &str,
    fail_code: &'static str,
) -> Result<Option<Vec<u8>>, ont_sql::Refusal> {
    let path = dir.join(name);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(frozen(fail_code)),
    };
    if meta.file_type().is_symlink() {
        return Err(symlink());
    }
    if !meta.file_type().is_file() || meta.len() > MARKER_MAX {
        return Err(frozen(fail_code));
    }
    let bytes = read_marker(&path).map_err(|e| {
        if e.code == "store_path_is_symlink" {
            e
        } else {
            frozen(fail_code)
        }
    })?;
    if bytes.len() as u64 > MARKER_MAX {
        return Err(frozen(fail_code));
    }
    Ok(Some(bytes))
}

/// Refuse writes whenever `<dir>/freeze.json` exists (valid or corrupt), is a
/// symlink, or cannot be read.
fn check_freeze(dir: &Path) -> Result<(), ont_sql::Refusal> {
    match read_flag(dir, FREEZE_FLAG, "store_frozen")? {
        None => Ok(()),
        Some(_) => Err(frozen("store_frozen")),
    }
}

/// Parse `<dir>/schema-freeze.json`: one JSON object with no duplicate members
/// and a non-empty `"domains"` array of valid schema names. `until` /
/// `soak_until` are informational and never auto-expire the freeze.
fn parse_schema_freeze(bytes: &[u8]) -> Result<BTreeSet<String>, ont_sql::Refusal> {
    let fail = || frozen("schema_frozen");
    let top = serde_json::from_slice::<Json>(bytes).map_err(|_| fail())?;
    let Json::Object(list) = top else {
        return Err(fail());
    };
    let mut map = BTreeMap::new();
    for (k, v) in &list {
        if map.insert(k.as_str(), v).is_some() {
            return Err(fail());
        }
    }
    for key in ["until", "soak_until", "started_at", "reason"] {
        if let Some(v) = map.get(key)
            && !matches!(v, Json::String(_))
        {
            return Err(fail());
        }
    }
    let Some(Json::Array(items)) = map.get("domains") else {
        return Err(fail());
    };
    if items.is_empty() {
        return Err(fail());
    }
    let mut domains = BTreeSet::new();
    for item in items {
        let Json::String(name) = item else {
            return Err(fail());
        };
        if !valid_name(name) {
            return Err(fail());
        }
        domains.insert(name.clone());
    }
    Ok(domains)
}

/// Refuse schema installs when `<dir>/schema-freeze.json` is invalid/symlink/
/// unreadable, or when `domain` is listed in its `"domains"` array.
fn check_schema_freeze(dir: &Path, domain: Option<&str>) -> Result<(), ont_sql::Refusal> {
    let Some(bytes) = read_flag(dir, SCHEMA_FREEZE_FLAG, "schema_frozen")? else {
        return Ok(());
    };
    let frozen_domains = parse_schema_freeze(&bytes)?;
    if let Some(d) = domain
        && frozen_domains.contains(d)
    {
        return Err(frozen("schema_frozen"));
    }
    Ok(())
}

/// The checks of `ont_sql::Store::open` on the directory itself: absolute,
/// no symbolic link at it or its parent, an existing directory; the answer
/// is its canonical path.
fn check_dir(dir: &Path) -> Result<PathBuf, ont_sql::Refusal> {
    let absolute: PathBuf = std::path::absolute(dir)
        .map_err(|_| failure())?
        .components()
        .collect();
    let is_link = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    if is_link(&absolute) || absolute.parent().is_some_and(is_link) {
        return Err(symlink());
    }
    if !std::fs::metadata(&absolute).is_ok_and(|m| m.is_dir()) {
        return Err(ont_sql::Refusal {
            code: "store_not_found",
            violations: Vec::new(),
        });
    }
    std::fs::canonicalize(&absolute).map_err(|_| failure())
}

fn symlink() -> ont_sql::Refusal {
    ont_sql::Refusal {
        code: "store_path_is_symlink",
        violations: Vec::new(),
    }
}
fn failure() -> ont_sql::Refusal {
    ont_sql::Refusal {
        code: "store_failure",
        violations: Vec::new(),
    }
}
#[track_caller]
fn store_failure() -> Failure {
    sql_err(failure())
}

/// `backend_marker_invalid` at `--sql-store`; `detail` is the JSON pointer
/// of the member at fault, never its value (R37).
fn invalid(detail: &str, rule: &str) -> Failure {
    let detail = if detail.is_empty() { "/" } else { detail };
    Refusal::input("backend_marker_invalid", "--sql-store", rule)
        .with("detail", json!(detail))
        .into()
}

/// The pointer of member `name` under `at`; a name that is no schema name
/// is not echoed, its parent standing for it.
fn pointer(at: &str, name: &str) -> String {
    if valid_name(name) {
        format!("{at}/{name}")
    } else {
        at.to_string()
    }
}

/// A JSON value that keeps an object's members in their order, repeated
/// ones too, so that a repeated member is refused rather than overwritten.
enum Json {
    Object(Vec<(String, Json)>),
    Array(Vec<Json>),
    String(String),
    Integer(u64),
    Bool(bool),
    Other,
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Json;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut m: A) -> Result<Json, A::Error> {
                let mut members = Vec::new();
                while let Some(entry) = m.next_entry::<String, Json>()? {
                    members.push(entry);
                }
                Ok(Json::Object(members))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut s: A) -> Result<Json, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = s.next_element::<Json>()? {
                    items.push(item);
                }
                Ok(Json::Array(items))
            }
            fn visit_str<E>(self, v: &str) -> Result<Json, E> {
                Ok(Json::String(v.to_string()))
            }
            fn visit_string<E>(self, v: String) -> Result<Json, E> {
                Ok(Json::String(v))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Json, E> {
                Ok(Json::Integer(v))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Json, E> {
                Ok(Json::Other)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Json, E> {
                Ok(Json::Other)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Json, E> {
                Ok(Json::Bool(v))
            }
            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Other)
            }
        }
        d.deserialize_any(V)
    }
}

/// The members of an object at `at`, each name once and each in `allowed`.
fn members<'j>(
    value: &'j Json,
    at: &str,
    allowed: &[&str],
) -> Result<BTreeMap<&'j str, &'j Json>, Failure> {
    let Json::Object(list) = value else {
        return Err(invalid(at, "an object"));
    };
    let mut out = BTreeMap::new();
    for (name, value) in list {
        if out.insert(name.as_str(), value).is_some() {
            return Err(invalid(&pointer(at, name), "each member once"));
        }
    }
    for (name, _) in list {
        if !allowed.contains(&name.as_str()) {
            return Err(invalid(
                &pointer(at, name),
                "no member beyond those of the backend",
            ));
        }
    }
    Ok(out)
}

/// The member `name` of `m` as a schema name (`ont_core::schema::valid_name`).
fn name_member(m: &BTreeMap<&str, &Json>, at: &str, name: &str) -> Result<String, Failure> {
    match m.get(name) {
        Some(Json::String(s)) if valid_name(s) => Ok(s.clone()),
        _ => Err(invalid(&format!("{at}/{name}"), "a schema name")),
    }
}

/// The store a marker names (R37): none for `{"backend":"sqlite"}`, the
/// PostgreSQL store and scratch flag of the marker's members otherwise.
fn parse_marker(bytes: &[u8]) -> Result<Option<(PgStoreConfig, bool)>, Failure> {
    let Ok(top) = serde_json::from_slice::<Json>(bytes) else {
        return Err(invalid("", "one JSON object"));
    };
    let m = members(&top, "", &PG_MEMBERS)?;
    match m.get("backend") {
        Some(Json::String(s)) if s == "sqlite" => {
            if let Some(name) = m.keys().find(|n| **n != "backend") {
                return Err(invalid(
                    &pointer("", name),
                    "no member beyond those of the backend",
                ));
            }
            return Ok(None);
        }
        Some(Json::String(s)) if s == "postgresql" => {}
        _ => return Err(invalid("/backend", "\"sqlite\" or \"postgresql\"")),
    }
    let scratch = match m.get("scratch") {
        None => false,
        Some(Json::Bool(b)) => *b,
        Some(_) => return Err(invalid("/scratch", "a boolean")),
    };
    let socket_dir = match m.get("socket_dir") {
        Some(Json::String(s)) if s.starts_with('/') && s.len() <= 255 && !s.contains('\0') => {
            s.clone()
        }
        _ => {
            return Err(invalid(
                "/socket_dir",
                "the absolute directory of the server's Unix socket",
            ));
        }
    };
    let port = match m.get("port") {
        Some(Json::Integer(p)) => u16::try_from(*p).ok().filter(|p| *p > 0),
        _ => None,
    }
    .ok_or_else(|| invalid("/port", "an integer from 1 to 65535"))?;
    let database = name_member(&m, "", "database")?;
    let user = name_member(&m, "", "user")?;
    let Some(Json::Array(items)) = m.get("domains") else {
        return Err(invalid("/domains", "a non-empty array of domains"));
    };
    if items.is_empty() {
        return Err(invalid("/domains", "a non-empty array of domains"));
    }
    let mut domains = Vec::new();
    let (mut names, mut schemas) = (BTreeSet::new(), BTreeSet::new());
    for (i, item) in items.iter().enumerate() {
        let at = format!("/domains/{i}");
        let d = members(item, &at, &DOMAIN_MEMBERS)?;
        let name = name_member(&d, &at, "name")?;
        let pg_schema = name_member(&d, &at, "pg_schema")?;
        if !names.insert(name.clone()) {
            return Err(invalid(&format!("{at}/name"), "each domain once"));
        }
        if !schemas.insert(pg_schema.clone()) {
            return Err(invalid(&format!("{at}/pg_schema"), "each schema once"));
        }
        if ont_pg::check_pg_connection_policy(&database, &name, &pg_schema, None).is_err() {
            return Err(invalid(
                &at,
                "domain and pg_schema must satisfy the PostgreSQL isolation policy of personal data",
            ));
        }
        domains.push(PgDomain {
            name,
            pg_schema,
            reader_role: None,
        });
    }
    let wire = PgConfig::new(&socket_dir, port, &user, &database);
    PgStoreConfig::with_domains(wire, domains)
        .map(|cfg| Some((cfg, scratch)))
        .map_err(|_| invalid("/domains", "a non-empty array of domains"))
}
