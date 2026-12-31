//! `get`, `search`, `around`, `aggregate`, `log`, `describe`, `render` and
//! `backup` on the second store core, `ont-sql` (`specs/ont/read-sql.md`):
//! the readers of the present core run over [`SqlRead`], one snapshot of one
//! domain's file a request; candidates are chosen by SQL over the view
//! `object_<type>`. Added here only: `history` and `select` in get, `select`
//! in search, `limit: 0`, the null rule of search (R11) and of aggregate
//! (R16), the second scan of a search over a range (R32), the metrics and keys of aggregate (R13 to R15), the filters of log
//! (R17 to R21), `about` and `names` of describe (R27, R28) and the copies of
//! each domain's file (R30, R31). `action validate`, `action apply` and
//! `action batch` read their snapshot through [`SqlActionRead`] and
//! [`SqlActionTx`] and import `busy.jsonl` at their open
//! (`specs/ont/action-sql.md`).
use crate::action::{ActionSource, ActionTx, SnapshotSource};
use crate::aggregate::{Bucket, GroupKey, MAX_GROUP_KEYS, Metric, Plan};
use crate::around::{AroundRequest, AroundSource, MAX_HOPS};
use crate::backend::{Snapshot as SqlSnapshot, Store};
use crate::describe::DescribeRequest;
use crate::get::{GetRequest, GetSource};
use crate::principal::GrantView;
use crate::refusal::store_err;
use crate::render::RenderRequest;
use crate::search::{self, DEFAULT_LIMIT, Filter, MAX_LIMIT, SCAN_LIMIT, SearchRequest};
use crate::store_types::{
    ActionLogEntry, Append, CandidateCondition, HeadAccess, InstallProvenance,
    MAX_HISTORY_OBSERVATIONS, NEVER_STALE, SchemaHead, SchemaHistory, SchemaObservation,
    StoreRefusal,
};
use crate::{Answer, Context, Failure, Internal, Refusal, internal};
use ont_core::schema::{
    FunctionDef, JsonType, ObjectType, PropertyDef, PropertyType, Schema, SchemaSet, Violation,
    codes,
};
use ont_core::{Change, Coverage, Id, Knowledge, Observation, Scope};
use ont_sql::{
    DomainRead, DomainWrite, Head, ObjectViewRow, PushdownForm, PushdownTerm, StoreBackend,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The default and the largest `history` of a get (R8).
const MAX_HISTORY: u64 = MAX_HISTORY_OBSERVATIONS as u64;
/// The most names of one `select` (R9).
const MAX_SELECT: usize = 64;
/// The rows of the view one SQL page reads.
const PAGE: usize = 256;

/// The get request of the SQL core: `GetRequest` and `history`, `select`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SqlGetRequest {
    #[serde(default)]
    pub(crate) op: Option<String>,
    pub(crate) id: Id,
    #[serde(default)]
    pub(crate) history: Option<u64>,
    #[serde(default)]
    pub(crate) select: Option<Vec<String>>,
    /// The export projection (R44).
    #[serde(default)]
    pub(crate) export: bool,
}
impl SqlGetRequest {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        let req: Self = crate::cli::parse_request(bytes)?;
        if req.op.as_deref().is_some_and(|op| op != "get") {
            return Err(Refusal::input(
                "invalid_request",
                "/op",
                "must be get when non-null",
            ));
        }
        Ok(req)
    }
    /// Parse and validate `history`, `export` and `select` bounds before opening a store.
    pub(crate) fn parse_checked(bytes: &[u8]) -> Result<(Self, u64), Failure> {
        let req = Self::parse(bytes)?;
        let history = match req.history {
            None => MAX_HISTORY,
            Some(n) if n > MAX_HISTORY => {
                return Err(limit_too_large("/history", "integer from 0 to 100"));
            }
            Some(n) => n,
        };
        // R44: an export answers the head observation only.
        let history = if req.export {
            if history > 1 && req.history.is_some() {
                return Err(Refusal::input(
                    "history_forbidden_in_export",
                    "/history",
                    "an export answers the head only: history 0 or 1, or no history",
                )
                .into());
            }
            1
        } else {
            history
        };
        check_select_form(req.select.as_deref())?;
        Ok((req, history))
    }
}

/// The search request of the SQL core: `SearchRequest`'s members and `select`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SqlSearchRequest {
    #[serde(default)]
    pub(crate) op: Option<String>,
    pub(crate) object_type: String,
    #[serde(rename = "where", default)]
    pub(crate) filter: Option<Filter>,
    #[serde(default)]
    pub(crate) limit: Option<u64>,
    #[serde(default)]
    pub(crate) continuation: Option<String>,
    #[serde(default)]
    pub(crate) select: Option<Vec<String>>,
    /// The export projection (R44).
    #[serde(default)]
    pub(crate) export: bool,
}
impl SqlSearchRequest {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        let value: Value = crate::cli::parse_request(bytes)?;
        if value
            .get("op")
            .and_then(Value::as_str)
            .is_some_and(|op| op != "search")
        {
            return Err(Refusal::input(
                "invalid_request",
                "/op",
                "use search for op search, around for search_around, aggregate for aggregate",
            ));
        }
        crate::cli::parse_request(bytes)
    }
    /// Parse and validate `limit` and `select` bounds before opening a store.
    pub(crate) fn parse_checked(bytes: &[u8]) -> Result<(Self, usize), Failure> {
        let req = Self::parse(bytes)?;
        let limit = match req.limit {
            None => DEFAULT_LIMIT,
            Some(n) if n > MAX_LIMIT => {
                return Err(limit_too_large("/limit", "integer from 1 to 1000"));
            }
            Some(n) => n,
        } as usize;
        check_select_form(req.select.as_deref())?;
        Ok((req, limit))
    }
}

fn limit_too_large(field: &str, rule: &str) -> Failure {
    Refusal::input("limit_too_large", field, rule).into()
}

/// The form of `select` (R9): 1 to 64 distinct names.
fn check_select_form(select: Option<&[String]>) -> Result<(), Failure> {
    let Some(names) = select else {
        return Ok(());
    };
    let distinct: BTreeSet<&String> = names.iter().collect();
    if names.is_empty() || names.len() > MAX_SELECT || distinct.len() != names.len() {
        return Err(Refusal::input(
            "invalid_request",
            "/select",
            "1 to 64 distinct declared property names",
        )
        .into());
    }
    Ok(())
}

/// A refusal of `ont-sql` as an answer: `store_failure` and
/// `store_commit_unknown` are internal and located at the caller,
/// `schema_violation` carries its violations.
#[track_caller]
pub(crate) fn sql_err(e: ont_sql::Refusal) -> Failure {
    match e.code {
        code @ ("store_failure" | "store_commit_unknown") => {
            let at = std::panic::Location::caller();
            Failure::Internal(Internal {
                code,
                file: at.file(),
                line: at.line(),
            })
        }
        "schema_violation" => Refusal::new("schema_violation")
            .with("violations", json!(e.violations))
            .into(),
        code => Refusal::new(code).into(),
    }
}

/// The bytes of `busy.jsonl` an import reads (`specs/ont/action-sql.md` R19).
const BUSY_READ: u64 = 1_048_576;

/// One line of `busy.jsonl` as the refused row it stands for, with its
/// domain; `None` for a line without the members of R18.
fn busy_row(line: &[u8]) -> Option<(String, ont_sql::ActionRow)> {
    let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(line) else {
        return None;
    };
    let text = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_string);
    let (action_type, code, domain) = (text("action_type")?, text("code")?, text("domain")?);
    let actor = m.get("actor").filter(|a| a.is_object())?.clone();
    let submitted_at = m
        .get("submitted_at")
        .and_then(Value::as_u64)
        .filter(|t| i64::try_from(*t).is_ok())?;
    let parameters = m.get("parameters")?.clone();
    let basis = m.get("basis")?.clone();
    let failed = match m.get("failed") {
        None => None,
        Some(Value::Array(a)) if a.iter().all(Value::is_string) => Some(Value::Array(a.clone())),
        Some(_) => return None,
    };
    let request_id = match m.get("request_id") {
        None => None,
        Some(Value::String(r)) => Some(r.clone()),
        Some(_) => return None,
    };
    Some((
        domain,
        ont_sql::ActionRow {
            action_id: None,
            action_type,
            actor,
            submitted_at,
            parameters,
            basis,
            edits: Vec::new(),
            outcome: "refused".to_string(),
            code: Some(code),
            failed,
            request_id,
            elapsed_ms: None,
            functions: Vec::new(),
        },
    ))
}

/// Import `busy.jsonl` of the store's directory as refused rows
/// (`specs/ont/action-sql.md` R19): under the exclusive lock of
/// `busy.jsonl.lock`, the complete lines of its first 1,048,576 bytes, one
/// transaction a domain in name order; a line that does not decode, or whose
/// domain the store lacks, is dropped, a domain whose write is refused keeps
/// its lines. The file is then rewritten by writing the kept lines and every
/// byte after the last complete line read to `busy.jsonl.new`, syncing it, and
/// renaming it over `busy.jsonl`. Nothing here changes the call's answer; no
/// file is created when there is none.
pub(crate) fn import_busy(store: &mut Store) {
    let dir = store.dir().to_path_buf();
    let domains: Vec<String> = store.domains().iter().map(|d| d.to_string()).collect();
    import_busy_with(&dir, &domains, false, |domain, rows| {
        store.write(domain, |w| {
            for (_, row) in rows {
                w.log_action(row)?;
            }
            Ok(())
        })
    });
}

/// Import `busy.jsonl` for a read-only opened store (`action validate`,
/// `specs/ont/action-sql.md` R19, R28): opens each affected domain file
/// read-write only when `busy.jsonl` exists and holds rows for it, and takes
/// `busy.jsonl.lock` without blocking so a read leaves the import to the
/// holder; on a read-only directory the lock/file open fails silently.
pub(crate) fn import_busy_read_only(store: &Store) {
    let dir = store.dir().to_path_buf();
    let domains: Vec<String> = store.domains().iter().map(|d| d.to_string()).collect();
    import_busy_with(&dir, &domains, true, |domain, rows| {
        store.write_domain(domain, |w| {
            for (_, row) in rows {
                w.log_action(row)?;
            }
            Ok(())
        })
    });
}

fn import_busy_with(
    dir: &Path,
    domains: &[String],
    nonblocking: bool,
    mut write_rows: impl FnMut(&str, &[(usize, ont_sql::ActionRow)]) -> Result<(), ont_sql::Refusal>,
) {
    use std::io::{Read, Write};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let path = dir.join(crate::log::BUSY_FILE);
    if std::fs::symlink_metadata(&path).is_err() {
        return;
    }
    let flags = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC).bits() as i32;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .mode(0o600)
        .custom_flags(flags)
        .open(dir.join(crate::log::BUSY_LOCK));
    let Ok(lock) = lock else { return };
    let op = if nonblocking {
        rustix::fs::FlockOperation::NonBlockingLockExclusive
    } else {
        rustix::fs::FlockOperation::LockExclusive
    };
    if rustix::fs::flock(&lock, op).is_err() {
        return;
    }
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(flags)
        .open(&path);
    let Ok(mut file) = opened else { return };
    let Ok(meta) = file.metadata() else { return };
    let caller_uid = std::fs::metadata("/proc/self")
        .map(|m| m.uid())
        .unwrap_or(u32::MAX);
    if !meta.is_file() || meta.permissions().mode() & 0o777 != 0o600 || meta.uid() != caller_uid {
        return;
    }
    let mut head = Vec::new();
    if (&mut file).take(BUSY_READ).read_to_end(&mut head).is_err() {
        return;
    }
    let Some(last) = head.iter().rposition(|b| *b == b'\n') else {
        return;
    };
    let (Some(complete), Some(tail)) = (head.get(..last), head.get(last + 1..)) else {
        return;
    };
    let mut rest = tail.to_vec();
    if file.read_to_end(&mut rest).is_err() {
        return;
    }
    let lines: Vec<&[u8]> = complete.split(|b| *b == b'\n').collect();
    let mut by_domain: BTreeMap<String, Vec<(usize, ont_sql::ActionRow)>> = BTreeMap::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some((domain, row)) = busy_row(line)
            && domains.iter().any(|d| d == &domain)
        {
            by_domain.entry(domain).or_default().push((i, row));
        }
    }
    let mut kept: Vec<usize> = Vec::new();
    for (domain, rows) in &by_domain {
        if write_rows(domain, rows).is_err() {
            kept.extend(rows.iter().map(|(i, _)| *i));
        }
    }
    kept.sort_unstable();
    let mut out = Vec::new();
    for i in kept {
        if let Some(line) = lines.get(i) {
            out.extend_from_slice(line);
            out.push(b'\n');
        }
    }
    out.extend_from_slice(&rest);
    drop(file);
    let tmp_path = dir.join(crate::log::BUSY_NEW);
    let Ok(mut tmp) = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(flags)
        .open(&tmp_path)
    else {
        return;
    };
    let Ok(tmp_meta) = tmp.metadata() else {
        return;
    };
    if !tmp_meta.is_file()
        || tmp_meta.nlink() != 1
        || tmp_meta.permissions().mode() & 0o777 != 0o600
        || tmp_meta.uid() != caller_uid
    {
        return;
    }
    if tmp.set_len(0).is_err() || tmp.write_all(&out).is_err() || tmp.sync_all().is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return;
    }
    drop(tmp);
    if std::fs::rename(&tmp_path, &path).is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return;
    }
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

#[track_caller]
pub(crate) fn map_open<T>(result: Result<T, ont_sql::Refusal>, dir: &Path) -> Result<T, Failure> {
    match result {
        Ok(store) => Ok(store),
        Err(e) if e.code == "store_not_found" => Err(Refusal::new("store_not_found")
            .with("path", json!(dir.display().to_string()))
            .into()),
        Err(e) if e.code == "store_path_is_symlink" => Err(Refusal::input(
            "store_path_is_symlink",
            "--sql-store",
            "the store path, parent directories and adjacent files must not be symbolic links",
        )
        .into()),
        Err(e) => Err(sql_err(e)),
    }
}

/// Open the directory read-write (R3) on the backend its marker names
/// (`specs/ont/store-pg.md` R36, R38).
#[track_caller]
pub(crate) fn open(dir: &Path) -> Result<Store, Failure> {
    Store::open(dir)
}

/// Open the directory read-only (`specs/ont/read-sql.md` R39).
#[track_caller]
pub(crate) fn open_read_only(dir: &Path) -> Result<Store, Failure> {
    Store::open_read_only(dir)
}

/// Domains opened with `immutable=1` during this call, sorted in name order.
fn immutable_list(store: &Store, opened: Option<&(SqlSnapshot, &Schema)>) -> Vec<String> {
    let mut domains: BTreeSet<String> = store.immutable_domains().clone();
    if let Some((snap, schema)) = opened
        && snap.is_immutable()
    {
        domains.insert(schema.domain.clone());
    }
    domains.into_iter().collect()
}

/// Attach `basis.immutable` when one or more domains were opened with
/// `immutable=1` (`specs/ont/read-sql.md` R39); leaves `basis` unchanged
/// otherwise.
fn attach_immutable(answer: &mut Answer, domains: &[String]) {
    if domains.is_empty() {
        return;
    }
    if let Answer::Enveloped { result, .. } = answer
        && let Some(Value::Object(basis)) = result.get_mut("basis")
    {
        basis.insert("immutable".into(), json!(domains));
    }
}

/// The resolved role of a read on this core (R35): none when the call
/// claims no role or none of `domains` is role-checked, and then no file is
/// read; else the claimed role within the bound of `action.md` R14
/// (`invalid_request` at `/role`), admitted for the call's principal (the
/// peer's on `ont serve`) by `DIR/roles.json`, resolved on the first
/// role-checked schema of `domains` (`action.md` R112). Nothing is recorded.
pub(crate) fn read_role(
    ctx: &Context,
    dir: &Path,
    domains: &[&Schema],
) -> Result<Option<String>, Failure> {
    let Some(role) = ctx.role.as_deref() else {
        return Ok(None);
    };
    let Some(first) = domains.iter().find(|s| crate::principal::role_checked(s)) else {
        return Ok(None);
    };
    if !crate::action::valid_actor_field(role) {
        return Err(crate::action::invalid_actor_field("/role").into());
    }
    let identity = ctx.identity()?;
    let roles_file = dir.join(crate::principal::ROLES_FILE);
    let resolver =
        crate::principal::RoleResolver::new(&roles_file, &identity.principal, Some(role));
    Ok(resolver.resolve(first)?.map(str::to_string))
}

/// The binding of a read on this core (R35): `Principal::bind_read` with the
/// role [`read_role`] resolves on `domains`, the schemas the request reads
/// (R4, R24; for describe, log and `action list` the one of `domain` when
/// installed, else every one). It runs after the open and the find, before
/// any snapshot.
pub(crate) fn read_principal(
    ctx: &Context,
    dir: &Path,
    set: &SchemaSet,
    domains: &[&Schema],
) -> Result<crate::principal::Principal, Failure> {
    let role = read_role(ctx, dir, domains)?;
    crate::principal::Principal::bind_read(set, role.as_deref())
}

/// The schemas a read of every domain, or of the one `domain` names when
/// it is installed, binds its role on (R35).
pub(crate) fn domain_schemas<'s>(set: &'s SchemaSet, domain: Option<&str>) -> Vec<&'s Schema> {
    match domain.and_then(|d| set.schema(d)) {
        Some(schema) => vec![schema],
        None => set.pins().keys().filter_map(|d| set.schema(d)).collect(),
    }
}

/// The snapshot of the domain whose schema declares the requested name; none
/// for a name no installed schema declares (R4).
#[track_caller]
fn snapshot<'a>(
    store: &Store,
    schema: Option<&'a Schema>,
) -> Result<Option<(SqlSnapshot, &'a Schema)>, Failure> {
    match schema {
        None => Ok(None),
        Some(schema) => match store.snapshot(&schema.domain) {
            Ok(snapshot) => Ok(Some((snapshot, schema))),
            Err(e) => Err(sql_err(e)),
        },
    }
}

/// `get` from a typed [`GetRequest`] on `dir`.
pub(crate) fn get_req(ctx: &Context, req: &GetRequest, dir: &Path) -> Result<Answer, Failure> {
    let store = open_read_only(dir)?;
    let set = store.schema_set();
    let schema = set.schema_of(&req.id.object_type);
    let principal = read_principal(ctx, dir, set, schema.as_slice())?;
    let opened = snapshot(&store, schema)?;
    let immutable = immutable_list(&store, opened.as_ref());
    let source = SqlRead {
        set,
        source: opened
            .as_ref()
            .map(|(s, schema)| (s as &dyn DomainRead, *schema)),
        null_rule: false,
        window: MAX_HISTORY_OBSERVATIONS,
    };
    let mut answer = crate::get::read_get(ctx, req, &source, &principal)?;
    attach_immutable(&mut answer, &immutable);
    Ok(answer)
}

/// `get` (R2, R8, R9): the present core's reader over the snapshot.
pub(crate) fn get(ctx: &Context, request: &[u8], dir: &Path) -> Result<Answer, Failure> {
    let (req, history) = SqlGetRequest::parse_checked(request)?;
    let store = open_read_only(dir)?;
    let set = store.schema_set();
    let schema = set.schema_of(&req.id.object_type);
    let principal = read_principal(ctx, dir, set, schema.as_slice())?;
    let opened = snapshot(&store, schema)?;
    get_in(
        ctx,
        &req,
        history,
        set,
        store.immutable_domains(),
        opened.as_ref().map(|(s, sc)| (s, *sc)),
        &principal,
    )
}

/// Check that `id` is readable under `ont get` rules without loading full
/// observation history (`specs/ont/action-sql.md` R29), returning the
/// opened snapshot of the object's domain so action evaluation reuses it.
pub(crate) fn check_readable_for_options(
    ctx: &Context,
    store: &Store,
    id: &Id,
    principal: &crate::principal::Principal,
) -> Result<Option<(String, SqlSnapshot)>, Failure> {
    let set = store.schema_set();
    let schema = set.schema_of(&id.object_type);
    let opened = snapshot(store, schema)?;
    let source = SqlRead {
        set,
        source: opened
            .as_ref()
            .map(|(s, schema)| (s as &dyn DomainRead, *schema)),
        null_rule: false,
        window: 1,
    };
    let get_req = GetRequest {
        op: None,
        id: id.clone(),
    };
    crate::get::read_get(ctx, &get_req, &source, principal)?;
    Ok(opened.map(|(snap, schema)| (schema.domain.clone(), snap)))
}

/// Shared `get` over an open snapshot, schema set and principal (called by
/// both `ont get` and `ont read`).
pub(crate) fn get_in(
    ctx: &Context,
    req: &SqlGetRequest,
    history: u64,
    set: &SchemaSet,
    immutable_domains: &BTreeSet<String>,
    opened: Option<(&SqlSnapshot, &Schema)>,
    principal: &crate::principal::Principal,
) -> Result<Answer, Failure> {
    let mut domains: BTreeSet<String> = immutable_domains
        .iter()
        .filter(|d| set.schema(d).is_some())
        .cloned()
        .collect();
    if let Some((snap, schema)) = opened
        && snap.is_immutable()
    {
        domains.insert(schema.domain.clone());
    }
    let immutable: Vec<String> = domains.into_iter().collect();
    let source = SqlRead {
        set,
        source: opened.map(|(s, schema)| (s as &dyn DomainRead, schema)),
        null_rule: false,
        window: usize::try_from(history.max(1)).unwrap_or(MAX_HISTORY_OBSERVATIONS),
    };
    let get = GetRequest {
        op: req.op.clone(),
        id: req.id.clone(),
    };
    let mut answer = crate::get::read_get(ctx, &get, &source, principal)?;
    if let Some(names) = req.select.as_deref() {
        let declared = search::declared_properties(set, &req.id.object_type, None);
        search::check_select(Some(names), &declared)?;
        if let Answer::Enveloped { result, .. } = &mut answer {
            select_observations(result, names);
        }
    }
    if req.export {
        let restricted = restricted_of(set, &req.id.object_type);
        refuse_restricted(req.select.as_deref(), None, &restricted)?;
        if let Answer::Enveloped { result, .. } = &mut answer {
            export_observations(result, &restricted);
        }
    }
    attach_immutable(&mut answer, &immutable);
    Ok(answer)
}

/// The properties `object_type` declares `restricted: true` (R44,
/// `schema-language.md` R36); none for a name no installed schema declares.
fn restricted_of(set: &SchemaSet, object_type: &str) -> BTreeSet<String> {
    set.schema_of(object_type)
        .and_then(|s| s.object_types.get(object_type))
        .map(|t| {
            t.properties
                .iter()
                .filter(|(_, d)| d.restricted)
                .map(|(n, _)| n.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// The restricted properties of a searched name: a type's own, or, for an
/// interface, every property restricted in a type that implements it (R44).
fn restricted_searched(set: &SchemaSet, name: &str) -> BTreeSet<String> {
    if set.schema_of(name).is_some() {
        return restricted_of(set, name);
    }
    match set.schema_of_interface(name) {
        Some(schema) => schema
            .implementers(name)
            .into_iter()
            .flat_map(|t| restricted_of(set, t))
            .collect(),
        None => BTreeSet::new(),
    }
}

/// The property names a filter compares, each once.
fn filter_properties<'a>(filter: &'a Filter, out: &mut BTreeSet<&'a str>) {
    match filter {
        Filter::Eq(p, _)
        | Filter::Ne(p, _)
        | Filter::In(p, _)
        | Filter::Lt(p, _)
        | Filter::Le(p, _)
        | Filter::Gt(p, _)
        | Filter::Ge(p, _)
        | Filter::Prefix(p, _)
        | Filter::Unresolved(p) => {
            out.insert(p);
        }
        Filter::All(fs) | Filter::Any(fs) | Filter::NoneOf(fs) => {
            for f in fs {
                filter_properties(f, out);
            }
        }
    }
}

/// R44: under `export`, a `select` naming a restricted property is
/// `restricted_property_in_export` at `/select/<i>` of the first such name,
/// and a filter comparing one is the same refusal at `/where`.
fn refuse_restricted(
    select: Option<&[String]>,
    filter: Option<&Filter>,
    restricted: &BTreeSet<String>,
) -> Result<(), Failure> {
    const RULE: &str =
        "an export never reads a restricted property: leave it out of select and where";
    if let Some(i) = select
        .unwrap_or_default()
        .iter()
        .position(|n| restricted.contains(n))
    {
        return Err(Refusal::input(
            "restricted_property_in_export",
            &format!("/select/{i}"),
            RULE,
        )
        .into());
    }
    let mut used = BTreeSet::new();
    if let Some(f) = filter {
        filter_properties(f, &mut used);
    }
    if used.iter().any(|p| restricted.contains(*p)) {
        return Err(Refusal::input("restricted_property_in_export", "/where", RULE).into());
    }
    Ok(())
}

/// Drop every restricted member from each observation's `fields` (R44).
fn export_observations(result: &mut Value, restricted: &BTreeSet<String>) {
    let Some(objects) = result.get_mut("objects").and_then(Value::as_array_mut) else {
        return;
    };
    for view in objects {
        let Some(observations) = view.get_mut("observations").and_then(Value::as_array_mut) else {
            continue;
        };
        for obs in observations {
            if let Some(Value::Object(fields)) = obs.get_mut("fields") {
                fields.retain(|name, _| !restricted.contains(name));
            }
        }
    }
}

/// Drop every restricted member of the row's own type from each search
/// row's `head.fields`, and answer the native key as the `title` of a row
/// whose type's title property is restricted (R44).
fn export_rows(result: &mut Value, set: &SchemaSet) {
    let Some(objects) = result.get_mut("objects").and_then(Value::as_array_mut) else {
        return;
    };
    for row in objects {
        let id = row.get("id");
        let ty = id
            .and_then(|i| i.get("object_type"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let key = id.and_then(|i| i.get("native_key")).cloned();
        let restricted = restricted_of(set, &ty);
        if let Some(Value::Object(fields)) = row.get_mut("head").and_then(|h| h.get_mut("fields")) {
            fields.retain(|name, _| !restricted.contains(name));
        }
        let title = set
            .schema_of(&ty)
            .and_then(|s| s.object_types.get(&ty))
            .and_then(|t| t.title.as_ref());
        if let (Some(title), Some(key)) = (title, key)
            && restricted.contains(title)
        {
            row["title"] = key;
        }
    }
}

/// Keep in each observation's `fields` only the members `names` names.
fn select_observations(result: &mut Value, names: &[String]) {
    let Some(objects) = result.get_mut("objects").and_then(Value::as_array_mut) else {
        return;
    };
    for view in objects {
        let Some(observations) = view.get_mut("observations").and_then(Value::as_array_mut) else {
            continue;
        };
        for obs in observations {
            if let Some(Value::Object(fields)) = obs.get_mut("fields") {
                fields.retain(|name, _| names.iter().any(|n| n == name));
            }
        }
    }
}

/// `search` from a typed [`SearchRequest`] on `dir`.
pub(crate) fn search_req(
    ctx: &Context,
    req: &SearchRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    let limit = match req.limit {
        None => DEFAULT_LIMIT,
        Some(n) if n > MAX_LIMIT => {
            return Err(limit_too_large("/limit", "integer from 1 to 1000"));
        }
        Some(n) => n,
    } as usize;
    let store = open_read_only(dir)?;
    let set = store.schema_set();
    let schema = set
        .schema_of(&req.object_type)
        .or_else(|| set.schema_of_interface(&req.object_type));
    let principal = read_principal(ctx, dir, set, schema.as_slice())?;
    let opened = snapshot(&store, schema)?;
    let immutable = immutable_list(&store, opened.as_ref());
    let source = SqlRead {
        set,
        source: opened
            .as_ref()
            .map(|(s, schema)| (s as &dyn DomainRead, *schema)),
        null_rule: true,
        window: MAX_HISTORY_OBSERVATIONS,
    };
    let mut answer = search_with_narrowing(ctx, req, None, limit, set, &source, &principal)?;
    attach_immutable(&mut answer, &immutable);
    Ok(answer)
}

fn search_with_narrowing(
    ctx: &Context,
    search: &SearchRequest,
    select: Option<&[String]>,
    limit: usize,
    set: &SchemaSet,
    source: &SqlRead<'_>,
    principal: &crate::principal::Principal,
) -> Result<Answer, Failure> {
    match search::read_search_selected(ctx, search, select, limit, SCAN_LIMIT, source, principal) {
        Err(Failure::Refused(r)) if r.code == "result_too_large" => {
            let ranges = search::range_leaves(search.filter.as_ref());
            if ranges.is_empty() {
                return Err(Failure::Refused(r));
            }
            let used = search::check_filter(set, &search.object_type, search.filter.as_ref())?;
            search::read_search_selected(
                ctx,
                search,
                select,
                limit,
                SCAN_LIMIT,
                &Narrowed {
                    read: source,
                    ranges,
                    used,
                },
                principal,
            )
        }
        answered => answered,
    }
}

/// `search` (R2, R9, R10, R11, R32): the present core's reader, the null
/// rule on; a scan that ends `result_too_large` with range leaves reachable
/// through `all` nodes is scanned again over the candidates those leaves
/// leave (R32), else its answer stands (R5).
pub(crate) fn search(ctx: &Context, request: &[u8], dir: &Path) -> Result<Answer, Failure> {
    let (req, limit) = SqlSearchRequest::parse_checked(request)?;
    let store = open_read_only(dir)?;
    let set = store.schema_set();
    let schema = set
        .schema_of(&req.object_type)
        .or_else(|| set.schema_of_interface(&req.object_type));
    let principal = read_principal(ctx, dir, set, schema.as_slice())?;
    let opened = snapshot(&store, schema)?;
    search_in(
        ctx,
        req,
        limit,
        set,
        store.immutable_domains(),
        opened.as_ref().map(|(s, sc)| (s, *sc)),
        &principal,
    )
}

/// Shared `search` over an open snapshot, schema set and principal (called by
/// both `ont search` and `ont read`).
pub(crate) fn search_in(
    ctx: &Context,
    req: SqlSearchRequest,
    limit: usize,
    set: &SchemaSet,
    immutable_domains: &BTreeSet<String>,
    opened: Option<(&SqlSnapshot, &Schema)>,
    principal: &crate::principal::Principal,
) -> Result<Answer, Failure> {
    let mut domains: BTreeSet<String> = immutable_domains
        .iter()
        .filter(|d| set.schema(d).is_some())
        .cloned()
        .collect();
    if let Some((snap, schema)) = opened
        && snap.is_immutable()
    {
        domains.insert(schema.domain.clone());
    }
    let immutable: Vec<String> = domains.into_iter().collect();
    let source = SqlRead {
        set,
        source: opened.map(|(s, schema)| (s as &dyn DomainRead, schema)),
        null_rule: true,
        window: MAX_HISTORY_OBSERVATIONS,
    };
    let SqlSearchRequest {
        op,
        object_type,
        filter,
        limit: given,
        continuation,
        select,
        export,
    } = req;
    let search = SearchRequest {
        op,
        object_type,
        filter,
        limit: given,
        continuation,
    };
    let mut answer = search_with_narrowing(
        ctx,
        &search,
        select.as_deref(),
        limit,
        set,
        &source,
        principal,
    )?;
    if export {
        let restricted = restricted_searched(set, &search.object_type);
        refuse_restricted(select.as_deref(), search.filter.as_ref(), &restricted)?;
        if let Answer::Enveloped { result, .. } = &mut answer {
            export_rows(result, set);
        }
    }
    attach_immutable(&mut answer, &immutable);
    Ok(answer)
}

/// `around` from a typed [`AroundRequest`] on `dir`.
pub(crate) fn around_req(
    ctx: &Context,
    req: &AroundRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    if req.limit.unwrap_or(DEFAULT_LIMIT) > MAX_LIMIT {
        return Err(limit_too_large("/limit", "integer from 1 to 1000"));
    }
    if req.path.is_empty() || req.path.len() > MAX_HOPS {
        return Err(Refusal::input(
            "invalid_path",
            "/path",
            "1 to 3 forward or reverse link names",
        )
        .into());
    }
    let store = open_read_only(dir)?;
    let set = store.schema_set();
    let schema = set
        .schema_of(&req.from.object_type)
        .or_else(|| set.schema_of_interface(&req.from.object_type));
    let principal = read_principal(ctx, dir, set, schema.as_slice())?;
    let opened = snapshot(&store, schema)?;
    let immutable = immutable_list(&store, opened.as_ref());
    let source = SqlRead {
        set,
        source: opened
            .as_ref()
            .map(|(s, schema)| (s as &dyn DomainRead, *schema)),
        null_rule: false,
        window: MAX_HISTORY_OBSERVATIONS,
    };
    let mut answer = crate::around::read_around(ctx, req, &source, &principal)?;
    attach_immutable(&mut answer, &immutable);
    Ok(answer)
}

/// `around` (R2, R10): the present core's reader.
pub(crate) fn around(ctx: &Context, request: &[u8], dir: &Path) -> Result<Answer, Failure> {
    let req = AroundRequest::parse(request)?;
    around_req(ctx, &req, dir)
}

/// The aggregate request of the SQL core (R13): `AggregateRequest`'s
/// members with group keys and metrics as JSON, checked by `aggregate`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SqlAggregateRequest {
    #[serde(default)]
    op: Option<String>,
    object_type: String,
    #[serde(default, rename = "where")]
    filter: Option<Filter>,
    #[serde(default)]
    group_by: Vec<Value>,
    metrics: Vec<Value>,
}

/// The most metrics of one aggregate on the SQL core (R14).
const MAX_SQL_METRICS: usize = 4;
const METRICS_RULE: &str = "1 to 4 distinct metrics: count or {sum|min|max|avg: property}";

/// A group key: a property name or `{property, bucket: day|month}` (R15).
fn group_key(value: &Value) -> Option<GroupKey> {
    match value {
        Value::String(p) => Some(GroupKey::Property(p.clone())),
        Value::Object(m) if m.len() == 2 => {
            let property = m.get("property")?.as_str()?.to_string();
            let bucket = match m.get("bucket")?.as_str()? {
                "day" => Bucket::Day,
                "month" => Bucket::Month,
                _ => return None,
            };
            Some(GroupKey::Bucket { property, bucket })
        }
        _ => None,
    }
}

/// A metric: `"count"` or an object of one member `sum`, `min`, `max` or
/// `avg` whose value is a property name (R14).
fn metric(value: &Value) -> Option<Metric> {
    if value == "count" {
        return Some(Metric::Count);
    }
    let m = value.as_object().filter(|m| m.len() == 1)?;
    let (op, p) = m.iter().next()?;
    let p = p.as_str()?.to_string();
    match op.as_str() {
        "sum" => Some(Metric::Sum(p)),
        "min" => Some(Metric::Min(p)),
        "max" => Some(Metric::Max(p)),
        "avg" => Some(Metric::Avg(p)),
        _ => None,
    }
}

/// `aggregate` from a typed [`crate::aggregate::AggregateRequest`] on `dir`.
pub(crate) fn aggregate_req(
    ctx: &Context,
    req: &crate::aggregate::AggregateRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    req.check()?;
    let store = open_read_only(dir)?;
    let set = store.schema_set();
    let schema = set.schema_of(&req.object_type);
    let principal = read_principal(ctx, dir, set, schema.as_slice())?;
    let opened = snapshot(&store, schema)?;
    let immutable = immutable_list(&store, opened.as_ref());
    let source = SqlRead {
        set,
        source: opened
            .as_ref()
            .map(|(s, schema)| (s as &dyn DomainRead, *schema)),
        null_rule: true,
        window: MAX_HISTORY_OBSERVATIONS,
    };
    let plan = Plan {
        object_type: &req.object_type,
        filter: req.filter.as_ref(),
        group_by: req
            .group_by
            .iter()
            .cloned()
            .map(GroupKey::Property)
            .collect(),
        metrics: vec![Metric::Count],
        sql: true,
    };
    let mut answer = crate::aggregate::read_plan(ctx, &plan, &source, &principal)?;
    attach_immutable(&mut answer, &immutable);
    Ok(answer)
}

/// `aggregate` (R13 to R16): the request is checked before the open, then
/// the present core's reader runs over the snapshot with the null rule.
pub(crate) fn aggregate(ctx: &Context, request: &[u8], dir: &Path) -> Result<Answer, Failure> {
    aggregate_with_limit(ctx, request, dir, crate::aggregate::SCAN_LIMIT)
}

pub(crate) fn aggregate_with_limit(
    ctx: &Context,
    request: &[u8],
    dir: &Path,
    scan_limit: usize,
) -> Result<Answer, Failure> {
    let req: SqlAggregateRequest = crate::cli::parse_request(request)?;
    if req.op.as_deref().is_some_and(|op| op != "aggregate") {
        return Err(Refusal::input(
            "invalid_request",
            "/op",
            "use aggregate for aggregate, search for search, around for search_around",
        )
        .into());
    }
    if req.group_by.len() > MAX_GROUP_KEYS {
        return Err(Refusal::input(
            "invalid_group_by",
            "/group_by",
            "0 to 2 distinct declared properties",
        )
        .into());
    }
    let mut group_by = Vec::with_capacity(req.group_by.len());
    for (i, value) in req.group_by.iter().enumerate() {
        group_by.push(group_key(value).ok_or_else(|| {
            Refusal::input(
                "invalid_group_by",
                &format!("/group_by/{i}"),
                "a property name or {property, bucket: day|month}",
            )
        })?);
    }
    let repeated = req
        .metrics
        .iter()
        .enumerate()
        .any(|(i, a)| req.metrics.iter().skip(i + 1).any(|b| a == b));
    if req.metrics.is_empty() || req.metrics.len() > MAX_SQL_METRICS || repeated {
        return Err(Refusal::input("unsupported_metric", "/metrics", METRICS_RULE).into());
    }
    let mut metrics = Vec::with_capacity(req.metrics.len());
    for (i, value) in req.metrics.iter().enumerate() {
        metrics.push(metric(value).ok_or_else(|| {
            Refusal::input("unsupported_metric", &format!("/metrics/{i}"), METRICS_RULE)
        })?);
    }
    let store = open_read_only(dir)?;
    let set = store.schema_set();
    let schema = set.schema_of(&req.object_type);
    let principal = read_principal(ctx, dir, set, schema.as_slice())?;
    let opened = snapshot(&store, schema)?;
    let immutable = immutable_list(&store, opened.as_ref());
    let source = SqlRead {
        set,
        source: opened
            .as_ref()
            .map(|(s, schema)| (s as &dyn DomainRead, *schema)),
        null_rule: true,
        window: MAX_HISTORY_OBSERVATIONS,
    };
    let plan = Plan {
        object_type: &req.object_type,
        filter: req.filter.as_ref(),
        group_by,
        metrics,
        sql: true,
    };
    let mut answer =
        crate::aggregate::read_plan_with_limit(ctx, &plan, &source, &principal, scan_limit)?;
    attach_immutable(&mut answer, &immutable);
    Ok(answer)
}

/// The log request of the SQL core (R17): `LogRequest`'s members and
/// `object`, `action_id`, `domain` and `basis`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SqlLogRequest {
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    action_type: Option<String>,
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    until: Option<String>,
    #[serde(default)]
    actor: Option<BTreeMap<String, String>>,
    #[serde(default)]
    actor_trust: Option<String>,
    #[serde(default)]
    parameters: Option<bool>,
    #[serde(default)]
    param_intent_key: Option<String>,
    #[serde(default)]
    limit: Option<u64>,
    #[serde(default)]
    continuation: Option<String>,
    #[serde(default)]
    object: Option<Id>,
    #[serde(default)]
    action_id: Option<String>,
    #[serde(default)]
    domain: Option<String>,
    #[serde(default)]
    basis: Option<bool>,
    #[serde(default)]
    head_seq: Option<bool>,
    /// Refused when true (R44, `log.md` R34).
    #[serde(default)]
    export: bool,
}

/// Parse and validate a `log` request for the SQL core (shared by `ont log`
/// and `ont read`).
pub(crate) fn parse_log_request(
    request: &[u8],
) -> Result<(crate::log::LogRequest, crate::log::LogAdditions), Failure> {
    let req: SqlLogRequest = crate::cli::parse_request(request)?;
    if req.export {
        return Err(Refusal::input(
            "export_forbidden_on_log",
            "/export",
            "the log answers raw parameters: export reads objects with get or search",
        )
        .into());
    }
    let SqlLogRequest {
        outcome,
        action_type,
        since,
        until,
        actor,
        actor_trust,
        parameters,
        param_intent_key,
        limit,
        continuation,
        object,
        action_id,
        domain,
        basis,
        head_seq,
        export: _,
    } = req;
    let log = crate::log::LogRequest {
        outcome,
        action_type,
        since,
        until,
        actor,
        actor_trust,
        parameters,
        param_intent_key,
        limit,
        continuation,
    };
    let additions = crate::log::LogAdditions {
        object,
        action_id,
        domain,
        basis: basis.unwrap_or(false),
        head_seq: head_seq.unwrap_or(false),
    };
    Ok((log, additions))
}

/// `log` (R17 to R22): applied rows from the `action_log` of each domain
/// file, refused rows from `DIR/refusals.jsonl`.
pub(crate) fn log(ctx: &Context, request: &[u8], dir: &Path) -> Result<Answer, Failure> {
    let (log, additions) = parse_log_request(request)?;
    crate::log::read_log_sql(ctx, &log, &additions, dir, || open_read_only(dir))
}

/// `render` (R24): the view's schema is the first, in pin order, whose
/// `views` holds the view; the present core's reader runs over one snapshot
/// of that schema's domain, with no null rule in the view's filter.
pub(crate) fn render(ctx: &Context, req: &RenderRequest, dir: &Path) -> Result<Answer, Failure> {
    let store = open_read_only(dir)?;
    let set = store.schema_set();
    let schema = set
        .pins()
        .keys()
        .filter_map(|d| set.schema(d))
        .find(|s| s.views.contains_key(&req.view));
    let principal = read_principal(ctx, dir, set, schema.as_slice())?;
    let opened = snapshot(&store, schema)?;
    let source = SqlRead {
        set,
        source: opened
            .as_ref()
            .map(|(s, schema)| (s as &dyn DomainRead, *schema)),
        null_rule: false,
        window: MAX_HISTORY_OBSERVATIONS,
    };
    crate::render::read_render(ctx, req, &source, &principal)
}

/// `describe` (R26 to R28, R40 to R43): the request is checked before the
/// open; the provenance is each domain's latest install, read in its own
/// snapshot. `describe` from a typed [`DescribeRequest`] on `dir`.
pub(crate) fn describe_req(
    ctx: &Context,
    req: &DescribeRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    req.check()?;
    describe_with(ctx, req, dir)
}

pub(crate) fn describe(ctx: &Context, request: &[u8], dir: &Path) -> Result<Answer, Failure> {
    let req = DescribeRequest::parse(request)?;
    describe_with(ctx, &req, dir)
}

fn describe_with(ctx: &Context, describe: &DescribeRequest, dir: &Path) -> Result<Answer, Failure> {
    let store = open_read_only(dir)?;
    let principal = read_principal(
        ctx,
        dir,
        store.schema_set(),
        &domain_schemas(store.schema_set(), describe.domain.as_deref()),
    )?;
    let mut provenance = BTreeMap::new();
    for domain in store.domains() {
        let snapshot = match store.snapshot(domain) {
            Ok(snapshot) => snapshot,
            Err(e) => return Err(sql_err(e)),
        };
        let row = match snapshot.latest_install_provenance() {
            Ok(p) => InstallProvenance {
                repository: p.source_repository,
                commit: p.source_commit,
                path: p.source_path,
            },
            Err(e) => return Err(sql_err(e)),
        };
        provenance.insert(domain.to_string(), row);
    }
    crate::describe::read_describe(
        describe,
        store.schema_set(),
        &provenance,
        &principal,
        ctx.now,
    )
}

/// `backup` (R30, R31): one verified copy of each domain's file under
/// `DIR/backup`, then the newest three of each domain kept.
pub(crate) fn backup(ctx: &Context, dir: &Path) -> Result<Answer, Failure> {
    backup_with_options(ctx, dir, false)
}

/// `backup` with optional `--no-prune`.
pub(crate) fn backup_with_options(
    ctx: &Context,
    dir: &Path,
    no_prune: bool,
) -> Result<Answer, Failure> {
    crate::refuse_read_only(ctx)?;
    let store = open(dir)?;
    // store-pg.md R40: a backup is a copy of files, which PostgreSQL has not.
    store.files_only()?;
    let revision = crate::principal::fresh_revision()?;
    let pins = store.schema_set().pins().clone();
    let (files, retention_failure) = crate::backup::take_domains(&store, dir, ctx.now, no_prune)?;
    Ok(Answer::Enveloped {
        pins,
        revision,
        result: json!({"files":files,"retention_failure":retention_failure}),
    })
}

/// `backup retire-stale-v2`: 4-phase POSIX/SQLite retirement of stale
/// `academy_{memory,read}.sqlite*` under `ont/v2`.
pub(crate) fn retire_stale_v2(
    ctx: &Context,
    args: &crate::backup::RetireArgs,
    sql_store: Option<&Path>,
) -> Result<Answer, Failure> {
    crate::refuse_read_only(ctx)?;
    crate::backup::retire_stale_v2(args, sql_store)
}

fn store_refusal(e: ont_sql::Refusal) -> StoreRefusal {
    StoreRefusal::new(e.code)
}
fn store_failure() -> StoreRefusal {
    StoreRefusal::new("store_failure")
}

/// One request's reads over one snapshot of one domain's file (R6, R7); with
/// no snapshot, a source with no head and no candidate.
pub(crate) struct SqlRead<'a> {
    set: &'a SchemaSet,
    source: Option<(&'a dyn ont_sql::DomainRead, &'a Schema)>,
    /// The null rule of R11 in the candidates and the filter of search.
    null_rule: bool,
    /// The newest observations a history keeps (R8), at least 1.
    window: usize,
}

impl SqlRead<'_> {
    /// The head of `id`, when its namespace is the domain schema's.
    fn head(&self, id: &Id) -> Result<Option<Head>, StoreRefusal> {
        let Some((snapshot, schema)) = self.source else {
            return Ok(None);
        };
        if id.namespace != schema.namespace || id.object_type.is_empty() || id.native_key.is_empty()
        {
            return Ok(None);
        }
        snapshot
            .head(&id.object_type, &id.native_key)
            .map_err(store_refusal)
    }

    /// Whether a live head is a candidate for `condition` (R6): `"$key"` matches
    /// keys directly; a stale head is always kept; with `condition.narrow`
    /// (`search` and `render`), a fresh head of complete coverage on which any
    /// necessary `eq`/`in` leaf is definitely false (declared JSON type not
    /// matching any value, or R11 null) is dropped; otherwise it is kept if it
    /// holds one of the chosen condition's values, or if reading it can change
    /// more of the answer than `scanned` (including `condition.fit` in
    /// aggregate). The schema version it was written under is not asked: what
    /// that version could have changed shows in the values themselves.
    fn candidate(
        &self,
        schema: &Schema,
        ty: &ObjectType,
        condition: &CandidateCondition,
        row: &ObjectViewRow,
        now: u64,
    ) -> bool {
        if condition.property == "$key" {
            return condition
                .values
                .iter()
                .any(|x| x.as_str() == Some(row.key.as_str()));
        }
        if row.fresh_until < now {
            return true;
        }
        let nulls = if self.null_rule {
            search::null_properties(Some(ty), &row.fields)
        } else {
            BTreeSet::new()
        };
        if condition.narrow
            && row.coverage == Coverage::Complete
            && condition.necessary.iter().any(|(prop, values)| {
                let Some(def) = ty.properties.get(prop) else {
                    return false;
                };
                if nulls.contains(prop) {
                    return true;
                }
                match row.fields.get(prop) {
                    Some(Knowledge::Value(v)) => {
                        has_declared_type(schema, def, v) && !values.contains(v)
                    }
                    _ => false,
                }
            })
        {
            return false;
        }
        // The equality search judges by, so a head it would match is listed.
        if ty.properties.contains_key(&condition.property)
            && let Some(Knowledge::Value(v)) = row.fields.get(&condition.property)
            && condition.values.contains(v)
        {
            return true;
        }
        condition
            .used
            .iter()
            .chain(std::iter::once(&condition.property))
            .filter_map(|p| ty.properties.get_key_value(p))
            .any(|(p, def)| match row.fields.get(p) {
                Some(Knowledge::Value(v)) => {
                    row.coverage != Coverage::Complete
                        || !has_declared_type(schema, def, v)
                        || (condition.fit && !crate::aggregate::fits(schema, def, v))
                }
                _ => condition.absent && !nulls.contains(p),
            })
    }

    /// The candidates of `ty` after `after` (R6), in key order, at most
    /// `limit`; with `narrow`, less each head [`Self::excluded`] leaves out
    /// (R32).
    #[allow(clippy::too_many_arguments)]
    fn candidates(
        &self,
        ty: &str,
        condition: Option<&CandidateCondition>,
        now: u64,
        limit: usize,
        after: Option<&Id>,
        scopes: &[Scope],
        narrow: Option<(&[&Filter], &BTreeSet<String>)>,
    ) -> Result<Vec<HeadAccess>, StoreRefusal> {
        if now > NEVER_STALE {
            return Err(StoreRefusal::new("clock_out_of_range"));
        }
        let Some((snapshot, schema)) = self.source else {
            return Ok(Vec::new());
        };
        let Some(ty_def) = schema.object_types.get(ty) else {
            return Err(store_failure());
        };
        let mut out = Vec::new();
        if limit == 0 {
            return Ok(out);
        }
        if let Some(c) = condition
            && c.property == "$key"
        {
            let mut keys: Vec<&str> = c
                .values
                .iter()
                .filter_map(Value::as_str)
                .filter(|k| !k.is_empty() && after.is_none_or(|a| *k > a.native_key.as_str()))
                .collect();
            keys.sort_unstable();
            keys.dedup();
            for chunk in keys.chunks(ont_sql::HEADS_BY_KEYS_MAX) {
                let pairs: Vec<(&str, &str)> = chunk.iter().map(|k| (ty, *k)).collect();
                let found = snapshot.heads_by_keys(&pairs).map_err(store_refusal)?;
                if found.len() != chunk.len() {
                    return Err(store_failure());
                }
                for slot in found {
                    let Some((head, row)) = slot.map_err(store_refusal)? else {
                        continue;
                    };
                    if head.retracted || !scopes.iter().any(|s| s.matches(&head.scope)) {
                        continue;
                    }
                    if let Some((ranges, used)) = narrow {
                        let view_row = ObjectViewRow {
                            key: head.key.clone(),
                            scope: head.scope.clone(),
                            fields: head.fields,
                            coverage: row.coverage,
                            fresh_until: row.fresh_until,
                            schema: row.schema,
                        };
                        if self.excluded(schema, ty_def, ranges, used, &view_row, now) {
                            continue;
                        }
                    }
                    out.push(HeadAccess {
                        id: Id {
                            object_type: ty.to_string(),
                            namespace: schema.namespace.clone(),
                            native_key: head.key,
                        },
                        scope: head.scope,
                        retracted: false,
                    });
                    if out.len() == limit {
                        return Ok(out);
                    }
                }
            }
            return Ok(out);
        }
        if condition.is_none() && narrow.is_none() {
            let mut cursor = after.map(|id| id.native_key.clone());
            let page_size = limit.min(PAGE);
            loop {
                let rows = snapshot
                    .scan_heads(ty, cursor.as_deref(), page_size)
                    .map_err(store_refusal)?;
                let Some(last) = rows.last() else {
                    return Ok(out);
                };
                cursor = Some(last.key.clone());
                for row in rows {
                    if row.retracted || !scopes.iter().any(|s| s.matches(&row.scope)) {
                        continue;
                    }
                    out.push(HeadAccess {
                        id: Id {
                            object_type: ty.to_string(),
                            namespace: schema.namespace.clone(),
                            native_key: row.key,
                        },
                        scope: row.scope,
                        retracted: false,
                    });
                    if out.len() == limit {
                        return Ok(out);
                    }
                }
            }
        }
        let mut cursor = after.map(|id| id.native_key.clone());
        loop {
            let rows = snapshot
                .object_view_page(ty, cursor.as_deref(), PAGE)
                .map_err(store_refusal)?;
            let Some(last) = rows.last() else {
                return Ok(out);
            };
            cursor = Some(last.key.clone());
            for row in rows {
                if !scopes.iter().any(|s| s.matches(&row.scope)) {
                    continue;
                }
                if let Some(c) = condition
                    && !self.candidate(schema, ty_def, c, &row, now)
                {
                    continue;
                }
                if let Some((ranges, used)) = narrow
                    && self.excluded(schema, ty_def, ranges, used, &row, now)
                {
                    continue;
                }
                out.push(HeadAccess {
                    id: Id {
                        object_type: ty.to_string(),
                        namespace: schema.namespace.clone(),
                        native_key: row.key,
                    },
                    scope: row.scope,
                    retracted: false,
                });
                if out.len() == limit {
                    return Ok(out);
                }
            }
        }
    }

    /// Whether the second scan of R32 leaves `row` out: a head fresh at
    /// `now`, of complete coverage, every used property a value of its declared
    /// JSON type or null by R11, on which one range leaf is false as search
    /// compares values; a scan would count it in `scanned` only.
    fn excluded(
        &self,
        schema: &Schema,
        ty: &ObjectType,
        ranges: &[&Filter],
        used: &BTreeSet<String>,
        row: &ObjectViewRow,
        now: u64,
    ) -> bool {
        if row.fresh_until < now || row.coverage != Coverage::Complete {
            return false;
        }
        let nulls = if self.null_rule {
            search::null_properties(Some(ty), &row.fields)
        } else {
            BTreeSet::new()
        };
        let resolved = used.iter().all(|p| match row.fields.get(p) {
            Some(Knowledge::Value(v)) => ty
                .properties
                .get(p)
                .is_some_and(|def| has_declared_type(schema, def, v)),
            _ => nulls.contains(p),
        });
        resolved
            && ranges.iter().any(|leaf| {
                search::eval_with_key(leaf, &row.fields, &nulls, Some(&row.key))
                    == search::Tri::False
            })
    }
    /// Build a [`ont_sql::CandidatePushdown`] ONLY for narrowed `search` and
    /// `render` reads (`cond.narrow` true) when `where` contains no `unresolved`
    /// clause: keeps up to 4 necessary `eq`/`in` leaves in filter order,
    /// dropping any leaf without a pushed form alone instead of the whole
    /// pushdown (`specs/ont/read-sql.md` R46). `fit` is aggregate-only and never
    /// set alongside `narrow` (checked by `debug_assert!`).
    fn build_candidate_pushdown(
        schema: &Schema,
        ty_def: &ObjectType,
        cond: &CandidateCondition,
        now: u64,
    ) -> Option<ont_sql::CandidatePushdown> {
        if !cond.narrow || cond.has_unresolved {
            return None;
        }
        debug_assert!(
            !cond.fit,
            "fit is aggregate-only and never paired with narrow"
        );
        let mut terms = Vec::new();
        for (property, raw_values) in &cond.necessary {
            if terms.len() == 4 {
                break;
            }
            let Some(def) = ty_def.properties.get(property) else {
                continue;
            };
            let Some(json_type) = schema.json_type(&def.ty) else {
                continue;
            };
            let Some((form, values)) = pushed_values(schema, property, &def.ty, raw_values) else {
                continue;
            };
            terms.push(PushdownTerm {
                property: property.clone(),
                json_type,
                form,
                values,
            });
        }
        (!terms.is_empty()).then_some(ont_sql::CandidatePushdown {
            now_unix: now,
            terms,
        })
    }
}

/// Whether `v` is of the JSON type its declaration gives it. A filter's value
/// has that type (`wrong_value_type` otherwise), so a stored value of another
/// one can only come from a head written under an earlier declaration.
fn has_declared_type(schema: &Schema, def: &PropertyDef, v: &Value) -> bool {
    schema.json_type(&def.ty) == Some(JsonType::of(v))
}

/// The form and the values in which a condition on `property` is pushed to
/// PostgreSQL: none when its DDL has no index expression for the property, or
/// when a value has no form the expression can take.
fn pushed_values(
    schema: &Schema,
    property: &str,
    ty: &PropertyType,
    values: &[Value],
) -> Option<(PushdownForm, Vec<String>)> {
    if !ont_pg::ddl::indexed(schema, property, ty) {
        return None;
    }
    let form = match (ty, schema.json_type(ty)?) {
        (PropertyType::Ref(_), _) => PushdownForm::Ref,
        (_, JsonType::String) => PushdownForm::Text,
        (_, JsonType::Number) => PushdownForm::Integer,
        (_, JsonType::Boolean) => PushdownForm::Boolean,
        _ => return None,
    };
    let mut pushed = values
        .iter()
        .map(|v| match form {
            PushdownForm::Ref => v.get("native_key")?.as_str().map(str::to_string),
            PushdownForm::Text => v.as_str().map(str::to_string),
            PushdownForm::Integer => v.as_i64().map(|n| n.to_string()),
            PushdownForm::Boolean => v.as_bool().map(|b| u8::from(b).to_string()),
        })
        .collect::<Option<Vec<_>>>()?;
    // PostgreSQL stores no NUL and takes none in a parameter: no head holds
    // such a value.
    pushed.retain(|v| !v.contains('\0'));
    pushed.sort_unstable();
    pushed.dedup();
    Some((form, pushed))
}

impl GetSource for SqlRead<'_> {
    fn schema_set(&self) -> &SchemaSet {
        self.set
    }
    fn head_access(&self, id: &Id) -> Result<Option<HeadAccess>, StoreRefusal> {
        Ok(self.head(id)?.map(|head| HeadAccess {
            id: id.clone(),
            scope: head.scope,
            retracted: head.retracted,
        }))
    }
    /// The folded rows of the object: the newest 100, then the newest
    /// `window` of those, the head last (R7, R8). When earlier rows were
    /// pruned so the first remaining row is not `initial`, only the head is
    /// returned, with fields taken from the stored head and the other rows
    /// counted in `older_omitted`. When the first row is `initial` and the
    /// fold's last observation differs from the stored head, the answer is
    /// `store_failure`.
    fn history(&self, id: &Id) -> Result<Option<SchemaHistory>, StoreRefusal> {
        let Some((snapshot, _)) = self.source else {
            return Ok(None);
        };
        let Some(head) = self.head(id)? else {
            return Ok(None);
        };
        let rows = snapshot
            .history(&id.object_type, &id.native_key)
            .map_err(store_refusal)?;
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
            return Err(store_failure());
        };
        if last.revision != head.revision || last.sequence != head.sequence {
            return Err(store_failure());
        }
        let schema_pin = last.schema.clone();
        let mut folded = ont_sql::fold(&rows);
        let Some(folded_head) = folded.last_mut() else {
            return Err(store_failure());
        };
        let from_initial = first.change == Change::Initial;
        if from_initial && folded_head.fields != head.fields {
            return Err(store_failure());
        }
        folded_head.fields = head.fields;
        if folded_head.validate().is_err() {
            return Err(store_failure());
        }
        let keep = if from_initial {
            rows.len()
                .min(MAX_HISTORY_OBSERVATIONS)
                .min(self.window.max(1))
        } else {
            1
        };
        let older = rows.len() - keep;
        let observations: Vec<SchemaObservation> = rows
            .into_iter()
            .zip(folded)
            .skip(older)
            .map(|(row, observation)| SchemaObservation {
                observation,
                ingested_at: row.ingested_at,
                schema_pin: row.schema,
            })
            .collect();
        if observations.last().map(|o| &o.observation.revision) != Some(&head.revision) {
            return Err(store_failure());
        }
        Ok(Some(SchemaHistory {
            older_omitted: older as u64,
            oversized_excluded: 0,
            id: id.clone(),
            scope: head.scope,
            head: head.revision,
            observations,
            retracted: head.retracted,
            schema_pin,
        }))
    }
}

impl AroundSource for SqlRead<'_> {
    fn schema_set(&self) -> &SchemaSet {
        self.set
    }
    fn head_access(&self, id: &Id) -> Result<Option<HeadAccess>, StoreRefusal> {
        GetSource::head_access(self, id)
    }
    fn candidate_access(
        &self,
        ty: &str,
        condition: Option<&CandidateCondition>,
        now: u64,
        limit: usize,
        after: Option<&Id>,
        scopes: &[Scope],
    ) -> Result<Vec<HeadAccess>, StoreRefusal> {
        self.candidates(ty, condition, now, limit, after, scopes, None)
    }
    fn candidate_projected(
        &self,
        ty: &str,
        condition: Option<&CandidateCondition>,
        used: &BTreeSet<String>,
        now: u64,
        limit: usize,
        after: Option<&Id>,
        scopes: &[Scope],
    ) -> Result<Option<Vec<crate::around::ProjectedCandidate>>, StoreRefusal> {
        let Some(cond) = condition else {
            return Ok(None);
        };
        if !cond.narrow || limit == 0 || cond.property == "$key" {
            return Ok(None);
        }
        let mut all_props = used.clone();
        all_props.insert(cond.property.clone());
        all_props.extend(cond.used.iter().cloned());
        all_props.remove("$key");
        if all_props.is_empty() || all_props.len() > 16 {
            return Ok(None);
        }
        if now > NEVER_STALE {
            return Err(StoreRefusal::new("clock_out_of_range"));
        }
        let Some((snapshot, schema)) = self.source else {
            return Ok(Some(Vec::new()));
        };
        let Some(ty_def) = schema.object_types.get(ty) else {
            return Err(store_failure());
        };
        let pushdown = Self::build_candidate_pushdown(schema, ty_def, cond, now);
        let props: Vec<&str> = all_props.iter().map(String::as_str).collect();
        let mut out = Vec::new();
        let mut cursor = after.map(|id| id.native_key.clone());
        loop {
            let Some(rows) = snapshot
                .object_view_projected_page(ty, cursor.as_deref(), PAGE, &props, pushdown.as_ref())
                .map_err(store_refusal)?
            else {
                return Ok(None);
            };
            let exhausted = rows.len() < PAGE;
            let Some(last) = rows.last() else {
                return Ok(Some(out));
            };
            cursor = Some(last.key.clone());
            for row in rows {
                if !scopes.iter().any(|s| s.matches(&row.scope)) {
                    continue;
                }
                if !self.candidate(schema, ty_def, cond, &row, now) {
                    continue;
                }
                out.push(crate::around::ProjectedCandidate {
                    access: HeadAccess {
                        id: Id {
                            object_type: ty.to_string(),
                            namespace: schema.namespace.clone(),
                            native_key: row.key,
                        },
                        scope: row.scope,
                        retracted: false,
                    },
                    fields: row.fields,
                    coverage: row.coverage,
                    fresh_until: row.fresh_until,
                });
                if out.len() == limit {
                    return Ok(Some(out));
                }
            }
            if exhausted {
                return Ok(Some(out));
            }
        }
    }
    fn head_after_access(&self, access: &HeadAccess) -> Result<Option<SchemaHead>, StoreRefusal> {
        if access.retracted {
            return Ok(None);
        }
        let Some((snapshot, _)) = self.source else {
            return Ok(None);
        };
        let Some(head) = self.head(&access.id)? else {
            return Ok(None);
        };
        if head.retracted || head.scope != access.scope {
            return Ok(None);
        }
        let row = snapshot.head_row(&head).map_err(store_refusal)?;
        SqlRead::payload(access, head, row)
    }
    fn heads_after_access(
        &self,
        accesses: &[HeadAccess],
    ) -> Vec<Result<Option<SchemaHead>, StoreRefusal>> {
        let asked: Vec<&HeadAccess> = accesses.iter().collect();
        self.heads_batched(&asked)
            .into_iter()
            .zip(accesses)
            .map(|(answer, access)| match answer {
                Some(head) => Ok(head),
                None => self.head_after_access(access),
            })
            .collect()
    }
    fn null_rule(&self) -> bool {
        self.null_rule
    }
}

impl SqlRead<'_> {
    /// The payload `head_after_access` answers for `access` from its live
    /// head and that head's history row.
    fn payload(
        access: &HeadAccess,
        head: Head,
        row: ont_sql::HistoryRow,
    ) -> Result<Option<SchemaHead>, StoreRefusal> {
        let observation = Observation {
            revision: row.revision,
            source_revision: row.source_revision,
            observed_at: row.observed_at,
            fresh_until: row.fresh_until,
            change: row.change,
            supersedes: row.supersedes,
            coverage: row.coverage,
            fields: head.fields,
            lineage: row.lineage,
        };
        if observation.validate().is_err() {
            return Err(store_failure());
        }
        Ok(Some(SchemaHead {
            id: access.id.clone(),
            scope: head.scope,
            head: SchemaObservation {
                observation,
                ingested_at: row.ingested_at,
                schema_pin: row.schema.clone(),
            },
            retracted: false,
            schema_pin: row.schema,
        }))
    }

    /// The answers of `head_after_access` for `accesses`, in order, read by
    /// one `heads_by_keys` call per `HEADS_BY_KEYS_MAX` accesses asked
    /// (`specs/ont/read-sql.md` R45): none for an access that answers none
    /// without a read. An access whose answer is not a payload or none
    /// read this way (a refused slot, a refused call) is left undecided
    /// (`None`), for the caller to read singly, so that every refusal is
    /// the one the single read answers.
    fn heads_batched(&self, accesses: &[&HeadAccess]) -> Vec<Option<Option<SchemaHead>>> {
        let mut out: Vec<Option<Option<SchemaHead>>> = (0..accesses.len()).map(|_| None).collect();
        let Some((snapshot, schema)) = self.source else {
            return accesses.iter().map(|_| Some(None)).collect();
        };
        let mut asked = Vec::new();
        for (i, access) in accesses.iter().enumerate() {
            let id = &access.id;
            if access.retracted
                || id.namespace != schema.namespace
                || id.object_type.is_empty()
                || id.native_key.is_empty()
            {
                out[i] = Some(None);
            } else {
                asked.push(i);
            }
        }
        for chunk in asked.chunks(ont_sql::HEADS_BY_KEYS_MAX) {
            let keys: Vec<(&str, &str)> = chunk
                .iter()
                .map(|&i| {
                    let id = &accesses[i].id;
                    (id.object_type.as_str(), id.native_key.as_str())
                })
                .collect();
            let Ok(found) = snapshot.heads_by_keys(&keys) else {
                continue;
            };
            if found.len() != chunk.len() {
                continue;
            }
            for (&i, slot) in chunk.iter().zip(found) {
                let access = accesses[i];
                let answer = match slot {
                    Ok(None) => Ok(None),
                    Ok(Some((head, _))) if head.retracted || head.scope != access.scope => Ok(None),
                    Ok(Some((head, row))) => SqlRead::payload(access, head, row),
                    Err(_) => continue,
                };
                if let Ok(answer) = answer {
                    out[i] = Some(answer);
                }
            }
        }
        out
    }
}

/// The source of the second scan of a search (R32): the heads and the null
/// rule of `read`, its candidates less each head `excluded` leaves out by
/// `ranges`, the range leaves reachable through `all` nodes, and `used`,
/// the properties the filter names.
struct Narrowed<'a> {
    read: &'a SqlRead<'a>,
    ranges: Vec<&'a Filter>,
    used: BTreeSet<String>,
}

impl AroundSource for Narrowed<'_> {
    fn schema_set(&self) -> &SchemaSet {
        AroundSource::schema_set(self.read)
    }
    fn head_access(&self, id: &Id) -> Result<Option<HeadAccess>, StoreRefusal> {
        AroundSource::head_access(self.read, id)
    }
    fn candidate_access(
        &self,
        ty: &str,
        condition: Option<&CandidateCondition>,
        now: u64,
        limit: usize,
        after: Option<&Id>,
        scopes: &[Scope],
    ) -> Result<Vec<HeadAccess>, StoreRefusal> {
        self.read.candidates(
            ty,
            condition,
            now,
            limit,
            after,
            scopes,
            Some((self.ranges.as_slice(), &self.used)),
        )
    }
    fn head_after_access(&self, access: &HeadAccess) -> Result<Option<SchemaHead>, StoreRefusal> {
        self.read.head_after_access(access)
    }
    fn heads_after_access(
        &self,
        accesses: &[HeadAccess],
    ) -> Vec<Result<Option<SchemaHead>, StoreRefusal>> {
        self.read.heads_after_access(accesses)
    }
    fn null_rule(&self) -> bool {
        AroundSource::null_rule(self.read)
    }
}

/// A refusal of `ont-sql` in the action layer (`specs/ont/action-sql.md` R7):
/// `StoreRefusal` with its first violation, through `store_err`.
#[track_caller]
pub(crate) fn action_err(e: ont_sql::Refusal) -> Failure {
    store_err(StoreRefusal {
        code: e.code,
        violation: e.violations.into_iter().next(),
    })
}

/// The admission metadata of `id` in the file of its schema: `scope` and
/// `retracted` of `heads`, the fields not read (`action.md` R31); an id not
/// in the schema's namespace, or with an empty type or key, has no head.
fn file_access(
    file: &dyn DomainRead,
    schema: &Schema,
    id: &Id,
) -> Result<Option<HeadAccess>, Failure> {
    if id.namespace != schema.namespace || id.object_type.is_empty() || id.native_key.is_empty() {
        return Ok(None);
    }
    let Some(meta) = file
        .head_access(&id.object_type, &id.native_key)
        .map_err(sql_err)?
    else {
        return Ok(None);
    };
    Ok(Some(HeadAccess {
        id: id.clone(),
        scope: meta.scope,
        retracted: meta.retracted,
    }))
}

/// The heads of `ty` after `after`'s key in key order, retracted ones
/// included, as ont-store's scan; the fields are not read.
fn file_scan(
    file: &dyn DomainRead,
    schema: &Schema,
    ty: &str,
    limit: usize,
    after: Option<&Id>,
) -> Result<Vec<HeadAccess>, Failure> {
    let after_key = after.map(|id| id.native_key.as_str());
    let rows = file.scan_heads(ty, after_key, limit).map_err(sql_err)?;
    Ok(rows
        .into_iter()
        .map(|meta| HeadAccess {
            id: Id {
                object_type: ty.to_string(),
                namespace: schema.namespace.clone(),
                native_key: meta.key,
            },
            scope: meta.scope,
            retracted: meta.retracted,
        })
        .collect())
}

/// The reader of an action over the file of one domain (R7): heads through
/// `head_after_access`, which rechecks retraction and scope against the
/// admission before it answers a payload, and the candidates of read-sql R6
/// with no null rule.
fn file_read<'a>(set: &'a SchemaSet, file: &'a dyn DomainRead, schema: &'a Schema) -> SqlRead<'a> {
    SqlRead {
        set,
        source: Some((file, schema)),
        null_rule: false,
        window: 1,
    }
}

/// The head of an admission in the file of its schema: none for a retracted
/// admission or one whose `scope` or `retracted` changed since, read before
/// the payload (`specs/ont/action-sql.md` R7); else read-sql's head read.
fn file_head(
    set: &SchemaSet,
    file: &dyn DomainRead,
    schema: &Schema,
    access: &HeadAccess,
) -> Result<Option<SchemaHead>, Failure> {
    if access.retracted || file_access(file, schema, &access.id)?.as_ref() != Some(access) {
        return Ok(None);
    }
    file_read(set, file, schema)
        .head_after_access(access)
        .map_err(store_err)
}

/// `fetch_heads` of an action source with `parts` (`specs/ont/read-sql.md`
/// R45): the accesses of each declared type read by `heads_batched` over
/// the file of its domain, as `file_head` answers them (the scope and
/// retraction a batched head carries are those `file_access` reads, in the
/// same snapshot), and every access left undecided read by `fetch_head`.
macro_rules! fetch_heads_by_type {
    ($source:ident, $accesses:ident) => {{
        let mut out: Vec<Option<Option<SchemaHead>>> = (0..$accesses.len()).map(|_| None).collect();
        let mut types: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (i, access) in $accesses.iter().enumerate() {
            types
                .entry(access.id.object_type.as_str())
                .or_default()
                .push(i);
        }
        for (ty, indexes) in types {
            if let Ok((set, Some((file, schema)))) = $source.parts(ty) {
                let group: Vec<&HeadAccess> = indexes.iter().map(|&i| &$accesses[i]).collect();
                let answers = file_read(set, file, schema).heads_batched(&group);
                for (&i, answer) in indexes.iter().zip(answers) {
                    out[i] = answer;
                }
            }
        }
        out.into_iter()
            .zip($accesses)
            .map(|(answer, access)| match answer {
                Some(head) => Ok(head),
                None => $source.fetch_head(access),
            })
            .collect()
    }};
}

/// The candidates of `ty` whose `via` holds `target`, as the present core's
/// `fetch_linked`.
#[allow(clippy::too_many_arguments)]
fn file_linked(
    read: &SqlRead<'_>,
    ty: &str,
    via: &str,
    target: &Id,
    scopes: &[Scope],
    now: u64,
    limit: usize,
    after: Option<&Id>,
) -> Result<Vec<HeadAccess>, Failure> {
    let condition = CandidateCondition {
        property: via.into(),
        values: vec![serde_json::to_value(target).map_err(|_| Refusal::new("invalid_request"))?],
        used: BTreeSet::new(),
        // linked already answers not linked when the backing field has no value.
        absent: false,
        has_unresolved: false,
        fit: false,
        narrow: false,
        necessary: Vec::new(),
    };
    read.candidate_access(ty, Some(&condition), now, limit, after, scopes)
        .map_err(store_err)
}

/// A logged row as the present core's entry: an applied row of its file's domain.
fn logged_entry(row: ont_sql::LoggedAction) -> ActionLogEntry {
    ActionLogEntry {
        action_id: row.action_id,
        action_type: row.action_type,
        schema_domain: row.domain.clone(),
        domain: row.domain,
        schema_version: row.schema_version,
        actor: row.actor,
        submitted_at: row.submitted_at,
        parameters: row.parameters,
        basis: row.basis,
        edits: row.edits,
        outcome: "applied".to_string(),
    }
}

/// The sources of `action validate` on the second core
/// (`specs/ont/action-sql.md` R3, R6, R7): one snapshot a domain file,
/// opened at its first read in the call and kept.
pub(crate) struct SqlActionRead<'a> {
    store: &'a Store,
    snapshots: BTreeMap<String, SqlSnapshot>,
}

impl<'a> SqlActionRead<'a> {
    pub(crate) fn new(store: &'a Store) -> Self {
        Self {
            store,
            snapshots: BTreeMap::new(),
        }
    }
    pub(crate) fn new_with_snapshot(
        store: &'a Store,
        domain: String,
        snapshot: SqlSnapshot,
    ) -> Self {
        let mut snapshots = BTreeMap::new();
        snapshots.insert(domain, snapshot);
        Self { store, snapshots }
    }
    /// The snapshot of `domain`, opened at the first read and kept.
    fn snapshot(&mut self, domain: &str) -> Result<&SqlSnapshot, Failure> {
        if !self.snapshots.contains_key(domain) {
            let snapshot = self.store.snapshot(domain).map_err(action_err)?;
            self.snapshots.insert(domain.to_string(), snapshot);
        }
        self.snapshots
            .get(domain)
            .ok_or(Failure::Internal(internal!("store_failure")))
    }
    /// The set, and the file and schema of the domain that declares `ty`;
    /// none for an undeclared type.
    #[allow(clippy::type_complexity)]
    fn parts(
        &mut self,
        ty: &str,
    ) -> Result<(&'a SchemaSet, Option<(&dyn DomainRead, &'a Schema)>), Failure> {
        let set = self.store.schema_set();
        let Some(schema) = set.schema_of(ty) else {
            return Ok((set, None));
        };
        let file: &dyn DomainRead = self.snapshot(&schema.domain)?;
        Ok((set, Some((file, schema))))
    }
}

impl SnapshotSource for SqlActionRead<'_> {
    fn fetch_access(&mut self, id: &Id) -> Result<Option<HeadAccess>, Failure> {
        match self.parts(&id.object_type)? {
            (_, Some((file, schema))) => file_access(file, schema, id),
            (_, None) => Ok(None),
        }
    }
    fn fetch_head(&mut self, access: &HeadAccess) -> Result<Option<SchemaHead>, Failure> {
        match self.parts(&access.id.object_type)? {
            (set, Some((file, schema))) => file_head(set, file, schema, access),
            (_, None) => Ok(None),
        }
    }
    fn fetch_heads(&mut self, accesses: &[HeadAccess]) -> Vec<Result<Option<SchemaHead>, Failure>> {
        fetch_heads_by_type!(self, accesses)
    }
    fn fetch_linked(
        &mut self,
        ty: &str,
        via: &str,
        target: &Id,
        scopes: &[Scope],
        now: u64,
        limit: usize,
        after: Option<&Id>,
    ) -> Result<Vec<HeadAccess>, Failure> {
        match self.parts(ty)? {
            (set, Some((file, schema))) => file_linked(
                &file_read(set, file, schema),
                ty,
                via,
                target,
                scopes,
                now,
                limit,
                after,
            ),
            (_, None) => Ok(Vec::new()),
        }
    }
    fn fetch_scan(
        &mut self,
        ty: &str,
        limit: usize,
        after: Option<&Id>,
    ) -> Result<Vec<HeadAccess>, Failure> {
        match self.parts(ty)? {
            (_, Some((file, schema))) => file_scan(file, schema, ty, limit, after),
            (_, None) => Ok(Vec::new()),
        }
    }
}

impl ActionSource for SqlActionRead<'_> {
    /// The applied rows of every domain file (R6).
    fn action_count(&mut self) -> Result<usize, Failure> {
        let mut total = 0usize;
        for domain in self.store.domains() {
            total += self.snapshot(domain)?.action_count().map_err(action_err)?;
        }
        Ok(total)
    }
    fn runs_functions(&self) -> bool {
        true
    }
    /// The SELECT in the snapshot of the action's domain, the one its reads
    /// use (`specs/ont/action-sql.md` R22, R26).
    fn run_function(
        &mut self,
        schema: &Schema,
        _name: &str,
        def: &FunctionDef,
        args: &BTreeMap<String, Value>,
        now: u64,
        grants: &GrantView,
    ) -> Result<Value, Failure> {
        let snapshot = self.snapshot(&schema.domain)?;
        // The views the text reads, each read by a grant that applies
        // (`specs/ont/fn.md` R40), before the SELECT runs.
        let types = snapshot
            .types_read(schema, def)
            .map_err(crate::function::select_refusal)?;
        crate::function::select_granted(grants, schema, &types)?;
        let rows = snapshot.run_select(schema, def, args, now);
        crate::function::sql_function_answer(schema, def, rows).map_err(Failure::from)
    }
    fn last_applied_seq(&mut self, domain: &str) -> Result<Option<u64>, Failure> {
        self.snapshot(domain)?
            .last_applied_seq()
            .map_err(action_err)
    }
}

/// The sources and the effects of `action apply` on the second core
/// (`specs/ont/action-sql.md` R4 to R7): the transaction of the action
/// type's domain file, a snapshot of each other domain file opened at its
/// first read and kept, and the sequences of the appends in order.
pub(crate) struct SqlActionTx<'t, 'w> {
    w: &'t mut crate::backend::Write<'w>,
    domain: String,
    now: u64,
    request_id: Option<String>,
    others: BTreeMap<String, SqlSnapshot>,
    sequences: Vec<i64>,
    /// The entries of the action's function runs for its applied row
    /// (`specs/ont/action-sql.md` R24).
    functions: Vec<Value>,
    /// Wall-clock start of the current action (or batch item) for `action_log.elapsed_ms`.
    started: std::time::Instant,
}

impl<'t, 'w> SqlActionTx<'t, 'w> {
    pub(crate) fn new(
        w: &'t mut crate::backend::Write<'w>,
        domain: &str,
        now: u64,
        request_id: Option<String>,
    ) -> Self {
        Self {
            w,
            domain: domain.to_string(),
            now,
            request_id,
            others: BTreeMap::new(),
            sequences: Vec::new(),
            functions: Vec::new(),
            started: std::time::Instant::now(),
        }
    }
    /// Sets the wall-clock start instant for the next applied row's `elapsed_ms`.
    pub(crate) fn set_started(&mut self, started: std::time::Instant) {
        self.started = started;
    }
    /// The `request_id` of the next applied row: a batch sets each item's
    /// (`specs/ont/action-sql.md` R15).
    pub(crate) fn set_request_id(&mut self, request_id: Option<String>) {
        self.request_id = request_id;
    }
    /// The snapshot of another domain, opened at the first read and kept.
    fn other(&mut self, domain: &str) -> Result<&SqlSnapshot, Failure> {
        if !self.others.contains_key(domain) {
            let snapshot = self.w.snapshot_of(domain).map_err(action_err)?;
            self.others.insert(domain.to_string(), snapshot);
        }
        self.others
            .get(domain)
            .ok_or(Failure::Internal(internal!("store_failure")))
    }
    /// The other domains of the write's set, in name order.
    fn other_domains(&self) -> Vec<String> {
        self.w
            .schema_set()
            .pins()
            .keys()
            .filter(|d| **d != self.domain)
            .cloned()
            .collect()
    }
    /// The set, and the file and schema of the domain that declares `ty`:
    /// the transaction for its own domain, a snapshot for another; none for
    /// an undeclared type.
    #[allow(clippy::type_complexity)]
    fn parts(
        &mut self,
        ty: &str,
    ) -> Result<(&SchemaSet, Option<(&dyn DomainRead, &Schema)>), Failure> {
        let declaring = self.w.schema_set().schema_of(ty).map(|s| s.domain.clone());
        let Some(domain) = declaring else {
            return Ok((self.w.schema_set(), None));
        };
        if domain != self.domain {
            self.other(&domain)?;
        }
        let set = self.w.schema_set();
        let schema = set
            .schema_of(ty)
            .ok_or(Failure::Internal(internal!("store_failure")))?;
        let file: &dyn DomainRead = if domain == self.domain {
            &*self.w
        } else {
            self.others
                .get(&domain)
                .ok_or(Failure::Internal(internal!("store_failure")))?
        };
        Ok((set, Some((file, schema))))
    }
}

impl SnapshotSource for SqlActionTx<'_, '_> {
    fn fetch_access(&mut self, id: &Id) -> Result<Option<HeadAccess>, Failure> {
        match self.parts(&id.object_type)? {
            (_, Some((file, schema))) => file_access(file, schema, id),
            (_, None) => Ok(None),
        }
    }
    fn fetch_head(&mut self, access: &HeadAccess) -> Result<Option<SchemaHead>, Failure> {
        match self.parts(&access.id.object_type)? {
            (set, Some((file, schema))) => file_head(set, file, schema, access),
            (_, None) => Ok(None),
        }
    }
    fn fetch_heads(&mut self, accesses: &[HeadAccess]) -> Vec<Result<Option<SchemaHead>, Failure>> {
        fetch_heads_by_type!(self, accesses)
    }
    fn fetch_linked(
        &mut self,
        ty: &str,
        via: &str,
        target: &Id,
        scopes: &[Scope],
        now: u64,
        limit: usize,
        after: Option<&Id>,
    ) -> Result<Vec<HeadAccess>, Failure> {
        match self.parts(ty)? {
            (set, Some((file, schema))) => file_linked(
                &file_read(set, file, schema),
                ty,
                via,
                target,
                scopes,
                now,
                limit,
                after,
            ),
            (_, None) => Ok(Vec::new()),
        }
    }
    fn fetch_scan(
        &mut self,
        ty: &str,
        limit: usize,
        after: Option<&Id>,
    ) -> Result<Vec<HeadAccess>, Failure> {
        match self.parts(ty)? {
            (_, Some((file, schema))) => file_scan(file, schema, ty, limit, after),
            (_, None) => Ok(Vec::new()),
        }
    }
}

impl ActionSource for SqlActionTx<'_, '_> {
    /// The applied rows of every domain file, its own inside the transaction (R6).
    fn action_count(&mut self) -> Result<usize, Failure> {
        let mut total = self.w.action_count().map_err(action_err)?;
        for domain in self.other_domains() {
            total += self.other(&domain)?.action_count().map_err(action_err)?;
        }
        Ok(total)
    }
    fn runs_functions(&self) -> bool {
        true
    }
    /// The SELECT on the transaction's own connection: the state before the
    /// action's appends, after the earlier items' of a batch (R22, R27).
    fn run_function(
        &mut self,
        schema: &Schema,
        _name: &str,
        def: &FunctionDef,
        args: &BTreeMap<String, Value>,
        now: u64,
        grants: &GrantView,
    ) -> Result<Value, Failure> {
        if schema.domain != self.domain {
            return Err(Failure::Internal(internal!("store_failure")));
        }
        // The views the text reads, each read by a grant that applies
        // (`specs/ont/fn.md` R40), before the SELECT runs.
        let types = self
            .w
            .types_read(schema, def)
            .map_err(crate::function::select_refusal)?;
        crate::function::select_granted(grants, schema, &types)?;
        let rows = self.w.run_select(schema, def, args, now);
        crate::function::sql_function_answer(schema, def, rows).map_err(Failure::from)
    }
    /// Inside the transaction (`store-sql.md` R37).
    fn last_applied_seq(&mut self, domain: &str) -> Result<Option<u64>, Failure> {
        if domain != self.domain {
            return Err(Failure::Internal(internal!("store_failure")));
        }
        self.w.last_applied_seq().map_err(action_err)
    }
}

impl ActionTx for SqlActionTx<'_, '_> {
    fn schema_set(&self) -> &SchemaSet {
        self.w.schema_set()
    }
    /// A domain other than the write's came between the open and the
    /// transaction: `store_busy` (R4).
    fn admit_domain(&self, domain: &str) -> Result<(), Failure> {
        if domain == self.domain {
            Ok(())
        } else {
            Err(store_err(StoreRefusal::busy()))
        }
    }
    /// The replay across files: its own file first, then every other
    /// domain's in name order (R5).
    fn find_action(&mut self, action_id: &str) -> Result<Option<ActionLogEntry>, Failure> {
        if let Some(row) = self.w.find_action(action_id).map_err(action_err)? {
            return Ok(Some(logged_entry(row)));
        }
        for domain in self.other_domains() {
            let found = self
                .other(&domain)?
                .find_action(action_id)
                .map_err(action_err)?;
            if let Some(row) = found {
                return Ok(Some(logged_entry(row)));
            }
        }
        Ok(None)
    }
    fn append(&mut self, item: &Append) -> Result<(), Failure> {
        let set = self.w.schema_set();
        let Some(schema) = set.schema_of(&item.id.object_type) else {
            return Err(store_err(StoreRefusal::schema(Violation {
                code: codes::UNKNOWN_TYPE,
                pointer: format!(
                    "/object_types/{}",
                    item.id.object_type.replace('~', "~0").replace('/', "~1")
                ),
                message: None,
            })));
        };
        if schema.domain != self.domain {
            return Err(Failure::Internal(internal!("store_failure")));
        }
        if item.id.namespace != schema.namespace {
            return Err(store_err(StoreRefusal::schema(Violation {
                code: codes::ID_NAMESPACE_MISMATCH,
                pointer: "/id/namespace".to_string(),
                message: None,
            })));
        }
        let sequence = self
            .w
            .append(&ont_sql::Edit {
                object_type: item.id.object_type.clone(),
                key: item.id.native_key.clone(),
                scope: item.scope.clone(),
                observation: item.observation.clone(),
                ingested_at: self.now,
            })
            .map_err(action_err)?;
        self.sequences.push(sequence);
        Ok(())
    }
    fn set_functions(&mut self, entries: Vec<Value>) {
        self.functions = entries;
    }
    fn log_action(&mut self, entry: &ActionLogEntry) -> Result<(), Failure> {
        if entry.domain != entry.schema_domain {
            return Err(store_err(StoreRefusal::new("action_domain_mismatch")));
        }
        let version = self.w.schema_set().pin(&self.domain).map(|p| p.version);
        if entry.schema_domain != self.domain || version != Some(entry.schema_version) {
            return Err(store_err(StoreRefusal::new("action_schema_mismatch")));
        }
        let row = ont_sql::ActionRow {
            action_id: Some(entry.action_id.clone()),
            action_type: entry.action_type.clone(),
            actor: entry.actor.clone(),
            submitted_at: entry.submitted_at,
            parameters: entry.parameters.clone(),
            basis: entry.basis.clone(),
            // The appends since the previous row: one row an item of a batch (R14).
            edits: std::mem::take(&mut self.sequences),
            outcome: "applied".to_string(),
            code: None,
            failed: None,
            request_id: self.request_id.clone(),
            elapsed_ms: Some(self.started.elapsed().as_millis().min(i64::MAX as u128) as u64),
            functions: std::mem::take(&mut self.functions),
        };
        self.w.log_action(&row).map(|_| ()).map_err(action_err)
    }
}

#[cfg(test)]
pub(crate) struct TestStore {
    root: std::path::PathBuf,
    store: ont_sql::Store,
    owned: bool,
}
#[cfg(test)]
impl Drop for TestStore {
    fn drop(&mut self) {
        if self.owned {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}
#[cfg(test)]
impl TestStore {
    pub(crate) fn memory_schema() -> Result<Self, ont_sql::Refusal> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "ont-sql-unit-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::create_dir_all(&root);
        let store = ont_sql::Store::open(&root)?;
        Ok(Self {
            root,
            store,
            owned: true,
        })
    }
    pub(crate) fn open_schema(dir: &Path) -> Result<Self, ont_sql::Refusal> {
        let _ = std::fs::create_dir_all(dir);
        let store = ont_sql::Store::open(dir)?;
        Ok(Self {
            root: dir.to_path_buf(),
            store,
            owned: false,
        })
    }
    pub(crate) fn install_schema(
        &mut self,
        bytes: &[u8],
        install: ont_sql::Install,
    ) -> Result<(), ont_sql::Refusal> {
        self.store.install_schema(bytes, &install).map(|_| ())
    }
    pub(crate) fn schema_set(&self) -> Result<&SchemaSet, ont_sql::Refusal> {
        Ok(self.store.schema_set())
    }
    pub(crate) fn append_schema(
        &mut self,
        rows: &[Append],
        ingested_at: u64,
    ) -> Result<(), ont_sql::Refusal> {
        for item in rows {
            let domain = self
                .store
                .schema_set()
                .schema_of(&item.id.object_type)
                .map(|s| s.domain.clone())
                .ok_or_else(|| ont_sql::Refusal {
                    code: "unknown_type",
                    violations: vec![],
                })?;
            self.store.write(&domain, |w| {
                w.append(&ont_sql::Edit {
                    object_type: item.id.object_type.clone(),
                    key: item.id.native_key.clone(),
                    scope: item.scope.clone(),
                    observation: item.observation.clone(),
                    ingested_at,
                })
                .map(|_| ())
            })?;
        }
        Ok(())
    }
    pub(crate) fn write<T>(
        &mut self,
        domain: &str,
        ingested_at: u64,
        f: impl FnOnce(&mut TestWrite<'_, '_>) -> Result<T, ont_sql::Refusal>,
    ) -> Result<T, ont_sql::Refusal> {
        self.store.write(domain, |w| {
            let mut tw = TestWrite { w, ingested_at };
            f(&mut tw)
        })
    }
    pub(crate) fn read_schema<T>(
        &mut self,
        f: impl FnOnce(&SqlRead<'_>) -> T,
    ) -> Result<T, ont_sql::Refusal> {
        let set = self.store.schema_set();
        let domain = self.store.domains().into_iter().next().map(str::to_string);
        let opened = match domain.as_deref() {
            Some(d) => {
                let s = self.store.snapshot(d)?;
                let schema = set.schema(d).ok_or_else(|| ont_sql::Refusal {
                    code: "store_failure",
                    violations: vec![],
                })?;
                Some((s, schema))
            }
            None => None,
        };
        let read = SqlRead {
            set,
            source: opened
                .as_ref()
                .map(|(s, schema)| (s as &dyn DomainRead, *schema)),
            null_rule: false,
            window: MAX_HISTORY_OBSERVATIONS,
        };
        Ok(f(&read))
    }
}
#[cfg(test)]
pub(crate) struct TestWrite<'a, 'b> {
    w: &'a mut ont_sql::Write<'b>,
    ingested_at: u64,
}
#[cfg(test)]
impl TestWrite<'_, '_> {
    pub(crate) fn append(&mut self, item: &Append) -> Result<(), ont_sql::Refusal> {
        self.w
            .append(&ont_sql::Edit {
                object_type: item.id.object_type.clone(),
                key: item.id.native_key.clone(),
                scope: item.scope.clone(),
                observation: item.observation.clone(),
                ingested_at: self.ingested_at,
            })
            .map(|_| ())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use ont_core::{Change, Lineage, Namespace};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "ont-sql-action-{}-{nonce}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn ns() -> Namespace {
        Namespace {
            instance: "vps://synthetic".into(),
            account: "root".into(),
        }
    }
    fn scope(tenant: &str) -> Scope {
        Scope::domain(
            ns(),
            "work",
            BTreeMap::from([("tenant".to_string(), tenant.to_string())]),
        )
        .unwrap()
    }
    fn thing(key: &str) -> Id {
        Id {
            object_type: "thing".into(),
            namespace: ns(),
            native_key: key.into(),
        }
    }
    /// A store of the synthetic domain `work` with one type `thing`.
    fn store(t: &Temp) -> Store {
        let bytes = serde_json::to_vec(&json!({
            "format":"ontology-schema/v1","domain":"work","version":1,
            "namespace":{"instance":"vps://synthetic","account":"root"},
            "scope_keys":["tenant"],
            "object_types":{"thing":{"owner":"ontology","primary_key":{"from":"/native_key"},
                "properties":{"name":{"type":"string","required":true}}}}
        }))
        .unwrap();
        let mut store = Store::from_sql(ont_sql::Store::open(&t.0).unwrap());
        store
            .install_schema(
                &bytes,
                &ont_sql::Install {
                    installed_at: 1,
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
        store
    }
    fn observation(name: &str) -> Observation {
        Observation {
            revision: "r1".into(),
            source_revision: "s1".into(),
            observed_at: 10,
            fresh_until: 2000,
            change: Change::Initial,
            supersedes: None,
            coverage: Coverage::Complete,
            fields: BTreeMap::from([("name".to_string(), Knowledge::Value(json!(name)))]),
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
        }
    }
    fn entry(action_id: &str) -> ActionLogEntry {
        ActionLogEntry {
            action_id: action_id.into(),
            action_type: "set_hold".into(),
            domain: "work".into(),
            schema_domain: "work".into(),
            schema_version: 1,
            actor: json!({"principal":"agent"}),
            submitted_at: 42,
            parameters: json!({}),
            basis: json!([]),
            edits: json!([]),
            outcome: "applied".into(),
        }
    }
    fn code(f: Failure) -> &'static str {
        match f {
            Failure::Refused(r) => r.code,
            Failure::Internal(i) => i.code,
        }
    }
    /// Run `f` over an apply's transaction of `work`; it always rolls back.
    fn in_tx<T>(store: &mut Store, f: impl FnOnce(&mut SqlActionTx<'_, '_>) -> T) -> T {
        let mut out = None;
        let _ = store.write("work", |w| {
            let mut tx = SqlActionTx::new(w, "work", 100, None);
            out = Some(f(&mut tx));
            Err::<(), _>(ont_sql::Refusal {
                code: "test_rollback",
                violations: Vec::new(),
            })
        });
        out.unwrap()
    }

    #[test]
    fn ported_log_action_refuses_domain_and_stale_schema_version() {
        // spec: specs/ont/action-sql.md#R4
        // spec: specs/ont/action-sql.md#R7
        let t = Temp::new();
        let mut store = store(&t);
        let codes = store
            .write("work", |w| {
                let mut tx = SqlActionTx::new(w, "work", 100, None);
                let mut wrong_domain = entry("act-x");
                wrong_domain.domain = "academy".into();
                let mut stale = entry("act-y");
                stale.schema_version = 99;
                let mut other_schema = entry("act-z");
                other_schema.domain = "academy".into();
                other_schema.schema_domain = "academy".into();
                Ok([
                    code(tx.log_action(&wrong_domain).unwrap_err()),
                    code(tx.log_action(&stale).unwrap_err()),
                    code(tx.log_action(&other_schema).unwrap_err()),
                ])
            })
            .unwrap();
        assert_eq!(
            codes,
            [
                "action_domain_mismatch",
                "action_schema_mismatch",
                "action_schema_mismatch"
            ]
        );
        assert_eq!(store.snapshot("work").unwrap().action_count().unwrap(), 0);
        let rows: i64 = store
            .reader("work")
            .unwrap()
            .query_row("SELECT COUNT(*) FROM action_log", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[test]
    fn ported_admission_metadata_avoids_payloads_and_rechecks_scope_in_one_read() {
        // spec: specs/ont/action-sql.md#R7
        let t = Temp::new();
        let mut store = store(&t);
        let target = thing("admission");
        store
            .write("work", |w| {
                w.append(&ont_sql::Edit {
                    object_type: "thing".into(),
                    key: "admission".into(),
                    scope: scope("t1"),
                    observation: observation("value"),
                    ingested_at: 100,
                })
            })
            .unwrap();
        let pin = store.schema_set().pin("work").unwrap().clone();
        let access = in_tx(&mut store, |tx| tx.fetch_access(&target).unwrap().unwrap());
        assert_eq!(
            access,
            HeadAccess {
                id: target.clone(),
                scope: scope("t1"),
                retracted: false
            }
        );
        let head = in_tx(&mut store, |tx| tx.fetch_head(&access).unwrap());
        assert_eq!(
            head,
            Some(SchemaHead {
                id: target.clone(),
                scope: scope("t1"),
                head: SchemaObservation {
                    observation: observation("value"),
                    ingested_at: 100,
                    schema_pin: pin.clone(),
                },
                retracted: false,
                schema_pin: pin,
            })
        );
        // A changed scope cannot authorize a payload with the old admission.
        let raw = rusqlite::Connection::open(t.0.join("work.sqlite")).unwrap();
        raw.execute(
            "UPDATE heads SET scope=?1",
            [serde_json::to_string(&scope("t2")).unwrap()],
        )
        .unwrap();
        assert_eq!(
            in_tx(&mut store, |tx| tx.fetch_head(&access).unwrap()),
            None
        );
        // Fields that are not knowledge: the admission and the scan never read
        // them, the payload read of the current admission fails.
        raw.execute("UPDATE heads SET fields='{\"x\":1}'", [])
            .unwrap();
        drop(raw);
        let current = HeadAccess {
            id: target.clone(),
            scope: scope("t2"),
            retracted: false,
        };
        in_tx(&mut store, |tx| {
            assert_eq!(tx.fetch_access(&target).unwrap(), Some(current.clone()));
            assert_eq!(
                tx.fetch_scan("thing", 1, None).unwrap(),
                vec![current.clone()]
            );
            assert!(tx.fetch_scan("thing", 1, Some(&target)).unwrap().is_empty());
            assert!(tx.fetch_head(&current).is_err());
            // A stale admission answers none before the fields are read.
            assert_eq!(tx.fetch_head(&access).unwrap(), None);
        });
        // The validation source reads the same in its snapshot.
        let mut read = SqlActionRead::new(&store);
        assert_eq!(read.fetch_access(&target).unwrap(), Some(current.clone()));
        assert_eq!(
            read.fetch_scan("thing", 1, None).unwrap(),
            vec![current.clone()]
        );
        assert!(read.fetch_head(&current).is_err());
        assert_eq!(read.fetch_head(&access).unwrap(), None);
        drop(read);
        // A stored scope that does not validate: the admission and the scan
        // fail `store_failure`.
        let raw = rusqlite::Connection::open(t.0.join("work.sqlite")).unwrap();
        raw.execute(
            "UPDATE heads SET scope=?1",
            [r#"{"namespace":{"instance":"vps://synthetic","account":"root"},"domain":"work","keys":{"tenant":""}}"#],
        )
        .unwrap();
        drop(raw);
        assert_eq!(
            in_tx(&mut store, |tx| (
                code(tx.fetch_access(&target).unwrap_err()),
                code(tx.fetch_scan("thing", 1, None).unwrap_err())
            )),
            ("store_failure", "store_failure")
        );
    }

    #[test]
    fn append_refuses_unknown_type_other_domain_and_foreign_namespace() {
        // spec: specs/ont/action-sql.md#R4
        let t = Temp::new();
        let mut store = store(&t);
        let academy = serde_json::to_vec(&json!({
            "format":"ontology-schema/v1","domain":"academy","version":1,
            "namespace":{"instance":"vps://synthetic","account":"academy"},
            "scope_keys":["tenant"],
            "object_types":{"desk":{"owner":"ontology","primary_key":{"from":"/native_key"},
                "properties":{"name":{"type":"string","required":true}}}}
        }))
        .unwrap();
        store
            .install_schema(
                &academy,
                &ont_sql::Install {
                    installed_at: 1,
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
        let item = |object_type: &str, account: &str| Append {
            id: Id {
                object_type: object_type.into(),
                namespace: Namespace {
                    instance: "vps://synthetic".into(),
                    account: account.into(),
                },
                native_key: "k".into(),
            },
            scope: scope("t1"),
            observation: observation("x"),
        };
        let (ghost, desk, foreign, sequences) = store
            .write("work", |w| {
                let mut tx = SqlActionTx::new(w, "work", 100, None);
                let ghost = tx.append(&item("ghost", "root")).unwrap_err();
                let desk = tx.append(&item("desk", "academy")).unwrap_err();
                let foreign = tx.append(&item("thing", "other")).unwrap_err();
                Ok((ghost, desk, foreign, tx.sequences.clone()))
            })
            .unwrap();
        let violation = |f: &Failure| match f {
            Failure::Refused(r) if r.code == "schema_violation" => {
                r.extra["violation"]["code"].as_str().map(str::to_string)
            }
            _ => None,
        };
        assert_eq!(
            violation(&ghost).as_deref(),
            Some("unknown_type"),
            "{ghost:?}"
        );
        assert!(
            matches!(&desk, Failure::Internal(i) if i.code == "store_failure"),
            "{desk:?}"
        );
        assert_eq!(
            violation(&foreign).as_deref(),
            Some("id_namespace_mismatch"),
            "{foreign:?}"
        );
        assert!(sequences.is_empty());
        for domain in ["work", "academy"] {
            let reader = store.reader(domain).unwrap();
            for table in ["heads", "history"] {
                let rows: i64 = reader
                    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                    .unwrap();
                assert_eq!(rows, 0, "{domain} {table}");
            }
        }
    }

    struct PushdownSpy {
        rows: Vec<(Head, ont_sql::HistoryRow)>,
        enable_pushdown_filter: bool,
        seen_pushdowns: std::cell::RefCell<Vec<Option<ont_sql::CandidatePushdown>>>,
        heads_by_keys_calls: std::cell::Cell<usize>,
        forbid_scans: bool,
    }

    impl PushdownSpy {
        fn view_row(head: &Head, row: &ont_sql::HistoryRow) -> ObjectViewRow {
            ObjectViewRow {
                key: head.key.clone(),
                scope: head.scope.clone(),
                fields: head.fields.clone(),
                coverage: row.coverage.clone(),
                fresh_until: row.fresh_until,
                schema: row.schema.clone(),
            }
        }
        /// Simulates the exact PG SQL superset predicate from `ont-pg/src/store.rs`.
        fn pg_superset_matches(
            head: &Head,
            row: &ont_sql::HistoryRow,
            pd: &ont_sql::CandidatePushdown,
        ) -> bool {
            let value = |p: &str| match head.fields.get(p) {
                Some(Knowledge::Value(v)) => Some(v),
                _ => None,
            };
            row.coverage != Coverage::Complete
                || row.fresh_until <= pd.now_unix
                || pd.terms.iter().all(|term| {
                    let Some(v) = value(&term.property) else {
                        return true;
                    };
                    if JsonType::of(v) != term.json_type {
                        return true;
                    }
                    let compared = match term.form {
                        PushdownForm::Ref => v
                            .get("native_key")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        PushdownForm::Text => v.as_str().map(str::to_string),
                        PushdownForm::Integer => v.as_i64().map(|n| n.to_string()),
                        PushdownForm::Boolean => v.as_bool().map(|b| u8::from(b).to_string()),
                    };
                    compared.is_some_and(|s| term.values.contains(&s))
                })
        }
    }

    impl DomainRead for PushdownSpy {
        fn head(&self, object_type: &str, key: &str) -> Result<Option<Head>, ont_sql::Refusal> {
            Ok(self
                .rows
                .iter()
                .find(|(h, _)| h.object_type == object_type && h.key == key)
                .map(|(h, _)| h.clone()))
        }
        fn history(
            &self,
            _object_type: &str,
            _key: &str,
        ) -> Result<Vec<ont_sql::HistoryRow>, ont_sql::Refusal> {
            Ok(Vec::new())
        }
        fn head_row(&self, head: &Head) -> Result<ont_sql::HistoryRow, ont_sql::Refusal> {
            self.rows
                .iter()
                .find(|(h, _)| h.sequence == head.sequence)
                .map(|(_, r)| r.clone())
                .ok_or_else(|| ont_sql::Refusal {
                    code: "store_failure",
                    violations: Vec::new(),
                })
        }
        fn heads_by_keys(
            &self,
            keys: &[(&str, &str)],
        ) -> Result<Vec<ont_sql::HeadWithRow>, ont_sql::Refusal> {
            self.heads_by_keys_calls
                .set(self.heads_by_keys_calls.get() + 1);
            Ok(keys
                .iter()
                .map(|(ty, k)| {
                    Ok(self
                        .rows
                        .iter()
                        .find(|(h, _)| h.object_type == *ty && h.key == *k)
                        .cloned())
                })
                .collect())
        }
        fn head_access(
            &self,
            object_type: &str,
            key: &str,
        ) -> Result<Option<ont_sql::HeadAccess>, ont_sql::Refusal> {
            Ok(self
                .rows
                .iter()
                .find(|(h, _)| h.object_type == object_type && h.key == key)
                .map(|(h, _)| ont_sql::HeadAccess {
                    key: h.key.clone(),
                    scope: h.scope.clone(),
                    retracted: h.retracted,
                }))
        }
        fn scan_heads(
            &self,
            object_type: &str,
            after_key: Option<&str>,
            limit: usize,
        ) -> Result<Vec<ont_sql::HeadAccess>, ont_sql::Refusal> {
            assert!(
                !self.forbid_scans,
                "scan_heads must not be called on $key fast-path"
            );
            Ok(self
                .rows
                .iter()
                .filter(|(h, _)| {
                    h.object_type == object_type
                        && !h.retracted
                        && after_key.is_none_or(|a| h.key.as_str() > a)
                })
                .take(limit)
                .map(|(h, _)| ont_sql::HeadAccess {
                    key: h.key.clone(),
                    scope: h.scope.clone(),
                    retracted: h.retracted,
                })
                .collect())
        }
        fn live_keys(
            &self,
            _object_type: &str,
            _limit: usize,
        ) -> Result<Vec<String>, ont_sql::Refusal> {
            Ok(Vec::new())
        }
        fn object_view_page(
            &self,
            object_type: &str,
            after_key: Option<&str>,
            limit: usize,
        ) -> Result<Vec<ObjectViewRow>, ont_sql::Refusal> {
            assert!(
                !self.forbid_scans,
                "object_view_page must not be called on $key fast-path"
            );
            Ok(self
                .rows
                .iter()
                .filter(|(h, _)| {
                    h.object_type == object_type
                        && !h.retracted
                        && after_key.is_none_or(|a| h.key.as_str() > a)
                })
                .take(limit)
                .map(|(h, r)| Self::view_row(h, r))
                .collect())
        }
        fn object_view_projected_page(
            &self,
            object_type: &str,
            after_key: Option<&str>,
            limit: usize,
            props: &[&str],
            pushdown: Option<&ont_sql::CandidatePushdown>,
        ) -> Result<Option<Vec<ObjectViewRow>>, ont_sql::Refusal> {
            assert!(
                !self.forbid_scans,
                "object_view_projected_page must not be called on $key fast-path"
            );
            self.seen_pushdowns.borrow_mut().push(pushdown.cloned());
            if !self.enable_pushdown_filter {
                return Ok(None);
            }
            let out = self
                .rows
                .iter()
                .filter(|(h, r)| {
                    h.object_type == object_type
                        && !h.retracted
                        && after_key.is_none_or(|a| h.key.as_str() > a)
                        && pushdown.is_none_or(|pd| Self::pg_superset_matches(h, r, pd))
                })
                .take(limit)
                .map(|(h, r)| {
                    let mut vr = Self::view_row(h, r);
                    vr.fields.retain(|k, _| props.contains(&k.as_str()));
                    vr
                })
                .collect();
            Ok(Some(out))
        }
        fn latest_install_provenance(
            &self,
        ) -> Result<ont_sql::InstallProvenance, ont_sql::Refusal> {
            Ok(ont_sql::InstallProvenance::default())
        }
        fn history_page(
            &self,
            _before_seq: Option<i64>,
            _limit: usize,
        ) -> Result<Vec<ont_sql::HistoryRow>, ont_sql::Refusal> {
            Ok(Vec::new())
        }
        fn action_log_page(
            &self,
            _query: &ont_sql::ActionLogQuery,
            _limit: usize,
        ) -> Result<Vec<ont_sql::AppliedAction>, ont_sql::Refusal> {
            Ok(Vec::new())
        }
        fn refused_actions_page(
            &self,
            _query: &ont_sql::RefusedActionsQuery,
            _limit: usize,
        ) -> Result<Vec<ont_sql::RefusedAction>, ont_sql::Refusal> {
            Ok(Vec::new())
        }
        fn types_read(
            &self,
            _schema: &Schema,
            _def: &FunctionDef,
        ) -> Result<BTreeSet<String>, ont_sql::SelectRefusal> {
            Ok(BTreeSet::new())
        }
        fn run_select(
            &self,
            _schema: &Schema,
            _def: &FunctionDef,
            _args: &BTreeMap<String, Value>,
            _now: u64,
        ) -> Result<ont_sql::SelectRows, ont_sql::SelectRefusal> {
            Ok(ont_sql::SelectRows {
                columns: Vec::new(),
                rows: Vec::new(),
            })
        }
        fn action_count(&self) -> Result<usize, ont_sql::Refusal> {
            Ok(0)
        }
        fn find_action(
            &self,
            _action_id: &str,
        ) -> Result<Option<ont_sql::LoggedAction>, ont_sql::Refusal> {
            Ok(None)
        }
        fn last_applied_seq(&self) -> Result<Option<u64>, ont_sql::Refusal> {
            Ok(None)
        }
    }

    fn pushdown_test_set() -> SchemaSet {
        let raw = serde_json::to_vec(&json!({
            "format": "ontology-schema/v1",
            "domain": "work",
            "version": 2,
            "namespace": {"instance": "test", "account": "root"},
            "scope_keys": ["tenant"],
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
                        "refs": {"type": {"array": {"ref": "intent"}}, "required": false},
                        "status": {"type": "string", "required": true},
                        "state": {"type": "integer", "required": false},
                        "flag": {"type": "boolean", "required": false},
                        "owner": {"type": "string", "required": false},
                        "p3": {"type": "string", "required": false},
                        "p4": {"type": "string", "required": false},
                        "p5": {"type": "string", "required": false}
                    }
                }
            },
            "grants": [{
                "principal": "agent",
                "scope": {"tenant": "public"},
                "read": ["intent", "request"],
                "derive": [],
                "actions": []
            }]
        }))
        .unwrap();
        let checked = ont_core::schema::Schema::check_bytes(&raw, &BTreeSet::new()).unwrap();
        SchemaSet::new(vec![checked]).unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn spy_row(
        seq: i64,
        key: &str,
        tenant: &str,
        coverage: Coverage,
        fresh_until: u64,
        schema: ont_core::schema::SchemaPin,
        retracted: bool,
        fields: BTreeMap<String, Knowledge>,
    ) -> (Head, ont_sql::HistoryRow) {
        let sc = Scope::Domain {
            namespace: Namespace {
                instance: "test".into(),
                account: "root".into(),
            },
            domain: "work".into(),
            keys: BTreeMap::from([("tenant".into(), tenant.into())]),
        };
        let head = Head {
            object_type: "request".into(),
            key: key.into(),
            fields: fields.clone(),
            revision: format!("r{seq}"),
            sequence: seq,
            scope: sc,
            retracted,
        };
        let row = ont_sql::HistoryRow {
            sequence: seq,
            object_type: "request".into(),
            key: key.into(),
            revision: format!("r{seq}"),
            source_revision: format!("s{seq}"),
            observed_at: 10,
            fresh_until,
            change: Change::Initial,
            supersedes: None,
            coverage,
            changes: fields.into_iter().map(|(k, v)| (k, Some(v))).collect(),
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
            ingested_at: 20,
            schema,
        };
        (head, row)
    }

    #[test]
    fn pushdown_eligibility_and_differential_r6_equivalence() {
        // spec: specs/ont/read-sql.md#R6
        // spec: specs/ont/read-sql.md#R46
        let set = pushdown_test_set();
        let schema = set.schema("work").unwrap();
        let cur_pin = set.pin("work").unwrap().clone();
        let old_pin = ont_core::schema::SchemaPin {
            domain: "work".into(),
            version: 1,
            sha256: "b".repeat(64),
        };
        let ref_id = |nk: &str| {
            json!({
                "object_type": "intent",
                "namespace": {"instance": "test", "account": "root"},
                "native_key": nk
            })
        };
        let rows = vec![
            spy_row(
                1,
                "k01_match",
                "public",
                Coverage::Complete,
                5000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-1"))),
                    ("status".into(), Knowledge::Value(json!("open"))),
                    ("owner".into(), Knowledge::Value(json!("alice"))),
                ]),
            ),
            spy_row(
                2,
                "k02_other",
                "public",
                Coverage::Complete,
                5000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-2"))),
                    ("status".into(), Knowledge::Value(json!("open"))),
                    ("owner".into(), Knowledge::Value(json!("bob"))),
                ]),
            ),
            spy_row(
                3,
                "k03_partial",
                "public",
                Coverage::Partial,
                5000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-2"))),
                    ("status".into(), Knowledge::Value(json!("open"))),
                ]),
            ),
            spy_row(
                4,
                "k04_stale",
                "public",
                Coverage::Complete,
                900,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-2"))),
                    ("status".into(), Knowledge::Value(json!("open"))),
                ]),
            ),
            spy_row(
                5,
                "k05_old_pin",
                "public",
                Coverage::Complete,
                5000,
                old_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-2"))),
                    ("status".into(), Knowledge::Value(json!("open"))),
                ]),
            ),
            spy_row(
                6,
                "k06_missing_ref",
                "public",
                Coverage::Complete,
                5000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Missing),
                    ("status".into(), Knowledge::Value(json!("open"))),
                ]),
            ),
            spy_row(
                7,
                "k07_unknown_status",
                "public",
                Coverage::Complete,
                5000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-2"))),
                    ("status".into(), Knowledge::Unknown),
                ]),
            ),
            spy_row(
                8,
                "k08_r11_null_owner",
                "public",
                Coverage::Complete,
                5000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-2"))),
                    ("status".into(), Knowledge::Value(json!("open"))),
                ]),
            ),
            spy_row(
                9,
                "k09_hidden",
                "private",
                Coverage::Complete,
                5000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-1"))),
                    ("status".into(), Knowledge::Value(json!("open"))),
                ]),
            ),
            spy_row(
                10,
                "k10_retracted",
                "public",
                Coverage::Complete,
                5000,
                cur_pin.clone(),
                true,
                BTreeMap::new(),
            ),
            // An earlier version declared `status` an integer.
            spy_row(
                11,
                "k11_old_type",
                "public",
                Coverage::Complete,
                5000,
                old_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-2"))),
                    ("status".into(), Knowledge::Value(json!(7))),
                ]),
            ),
            spy_row(
                12,
                "k12_old_pin_match",
                "public",
                Coverage::Complete,
                5000,
                old_pin,
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-1"))),
                    ("status".into(), Knowledge::Value(json!("closed"))),
                    ("state".into(), Knowledge::Value(json!(3))),
                    ("flag".into(), Knowledge::Value(json!(true))),
                ]),
            ),
        ];

        // The keys and the basis's scanned and qualified of both readers.
        let run_diff = |filter: Filter, expect_pushdown: bool| {
            let ctx = Context::new(PathBuf::new(), 1000);
            let principal = crate::principal::Principal::bind(&set).unwrap();
            let req = SearchRequest {
                op: None,
                object_type: "request".into(),
                filter: Some(filter),
                limit: Some(50),
                continuation: None,
            };
            let legacy_spy = PushdownSpy {
                rows: rows.clone(),
                enable_pushdown_filter: false,
                seen_pushdowns: std::cell::RefCell::new(Vec::new()),
                heads_by_keys_calls: std::cell::Cell::new(0),
                forbid_scans: false,
            };
            let pushed_spy = PushdownSpy {
                rows: rows.clone(),
                enable_pushdown_filter: true,
                seen_pushdowns: std::cell::RefCell::new(Vec::new()),
                heads_by_keys_calls: std::cell::Cell::new(0),
                forbid_scans: false,
            };
            let legacy_rd = SqlRead {
                set: &set,
                source: Some((&legacy_spy, schema)),
                null_rule: true,
                window: 100,
            };
            let pushed_rd = SqlRead {
                set: &set,
                source: Some((&pushed_spy, schema)),
                null_rule: true,
                window: 100,
            };
            let a_legacy =
                search::read_search(&ctx, &req, 50, SCAN_LIMIT, &legacy_rd, &principal).unwrap();
            let a_pushed =
                search::read_search(&ctx, &req, 50, SCAN_LIMIT, &pushed_rd, &principal).unwrap();
            let (Answer::Enveloped { result: rl, .. }, Answer::Enveloped { result: rp, .. }) =
                (a_legacy, a_pushed)
            else {
                panic!("expected enveloped answers");
            };
            assert_eq!(rp, rl, "differential R6 mismatch for {:?}", req.filter);
            let seen = pushed_spy.seen_pushdowns.borrow();
            assert!(!seen.is_empty());
            assert_eq!(
                seen[0].is_some(),
                expect_pushdown,
                "pushdown eligibility mismatch for {:?}: {:?}",
                req.filter,
                seen[0]
            );
            let keys: Vec<String> = rp["objects"]
                .as_array()
                .unwrap()
                .iter()
                .map(|o| o["id"]["native_key"].as_str().unwrap().to_string())
                .collect();
            (
                keys,
                rp["basis"]["scanned"].as_u64().unwrap(),
                rp["basis"]["qualified"].as_bool().unwrap(),
            )
        };
        let found = |keys: &[&str], scanned: u64| {
            (keys.iter().map(|k| k.to_string()).collect(), scanned, false)
        };

        // Eligible: Eq on Ref, In on Ref, compound All with <= 4 pushed leaves and no unresolved.
        // Two matches, the partial, the stale and the missing head; not the
        // old version's other heads (k05, k11), whose `intent` is a value.
        assert_eq!(
            run_diff(Filter::Eq("intent".into(), ref_id("int-1")), true),
            found(&["k01_match", "k12_old_pin_match"], 5)
        );
        run_diff(
            Filter::In("intent".into(), vec![ref_id("int-1"), ref_id("int-9")]),
            true,
        );
        run_diff(
            Filter::All(vec![
                Filter::Eq("intent".into(), ref_id("int-1")),
                Filter::Eq("status".into(), json!("open")),
                Filter::Eq("owner".into(), json!("alice")),
                Filter::Ne("p3".into(), json!("x")),
            ]),
            true,
        );
        // Eligible: Eq and In on a scalar the DDL indexes. The head whose
        // `status` is still an integer (k11) stays beside the partial, the
        // stale and the unknown one.
        assert_eq!(
            run_diff(Filter::Eq("status".into(), json!("closed")), true),
            found(&["k12_old_pin_match"], 5)
        );
        assert_eq!(
            run_diff(Filter::In("status".into(), vec![]), true),
            found(&[], 4)
        );
        run_diff(
            Filter::In("status".into(), vec![json!("open"), json!("no\0ne")]),
            true,
        );
        for filter in [
            Filter::In("state".into(), vec![json!(3), json!(-4)]),
            Filter::Eq("flag".into(), json!(true)),
        ] {
            // The stale head is a candidate; every other head has no value (R11).
            assert_eq!(run_diff(filter, true), found(&["k12_old_pin_match"], 2));
        }

        // With R46 narrowing, unindexed leaves (owner, p3, p4) are skipped alone
        // while indexed leaves (intent, status) are still pushed.
        run_diff(
            Filter::All(vec![
                Filter::Eq("intent".into(), ref_id("int-1")),
                Filter::Eq("status".into(), json!("open")),
                Filter::Eq("owner".into(), json!("alice")),
                Filter::Eq("p3".into(), json!("a")),
                Filter::Eq("p4".into(), json!("b")),
            ]),
            true,
        );
        // Ineligible: unresolved clause (direct or nested), a scalar the DDL
        // does not index, a value the index expression cannot hold, array-of-ref Eq.
        run_diff(
            Filter::All(vec![
                Filter::Eq("intent".into(), ref_id("int-1")),
                Filter::NoneOf(vec![Filter::Unresolved("owner".into())]),
            ]),
            false,
        );
        run_diff(Filter::Eq("owner".into(), json!("alice")), false);
        run_diff(Filter::Eq("state".into(), json!(u64::MAX)), false);
        run_diff(Filter::Eq("refs".into(), json!([ref_id("int-1")])), false);
    }

    #[test]
    fn dollar_key_uses_heads_by_keys_fast_path() {
        // spec: specs/ont/read-sql.md#R47
        let set = pushdown_test_set();
        let schema = set.schema("work").unwrap();
        let pin = set.pin("work").unwrap().clone();
        let rows = vec![
            spy_row(
                1,
                "k1",
                "public",
                Coverage::Complete,
                5000,
                pin.clone(),
                false,
                BTreeMap::from([("status".into(), Knowledge::Value(json!("open")))]),
            ),
            spy_row(
                2,
                "k2",
                "public",
                Coverage::Complete,
                5000,
                pin.clone(),
                false,
                BTreeMap::from([("status".into(), Knowledge::Value(json!("closed")))]),
            ),
            spy_row(
                3,
                "k3",
                "public",
                Coverage::Complete,
                5000,
                pin,
                false,
                BTreeMap::from([("status".into(), Knowledge::Value(json!("open")))]),
            ),
        ];
        let spy = PushdownSpy {
            rows,
            enable_pushdown_filter: true,
            seen_pushdowns: std::cell::RefCell::new(Vec::new()),
            heads_by_keys_calls: std::cell::Cell::new(0),
            forbid_scans: true,
        };
        let rd = SqlRead {
            set: &set,
            source: Some((&spy, schema)),
            null_rule: true,
            window: 100,
        };
        let ctx = Context::new(PathBuf::new(), 1000);
        let principal = crate::principal::Principal::bind(&set).unwrap();

        let req = SearchRequest {
            op: None,
            object_type: "request".into(),
            filter: Some(Filter::All(vec![
                Filter::Eq("status".into(), json!("open")),
                Filter::In("$key".into(), vec![json!("k3"), json!("k1"), json!("k2")]),
            ])),
            limit: Some(10),
            continuation: None,
        };
        let Answer::Enveloped { result, .. } =
            search::read_search(&ctx, &req, 10, SCAN_LIMIT, &rd, &principal).unwrap()
        else {
            panic!("expected enveloped answer");
        };
        assert!(spy.heads_by_keys_calls.get() >= 1);
        let got: Vec<&str> = result["objects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"]["native_key"].as_str().unwrap())
            .collect();
        assert_eq!(got, ["k1", "k3"]);
        assert_eq!(result["basis"]["qualified"], json!(true));
    }

    #[test]
    fn false_verdict_does_not_set_used_unresolved_pushed_and_unpushed() {
        // spec: specs/ont/read-sql.md#R11
        // spec: specs/ont/read-sql.md#R46
        let set = pushdown_test_set();
        let schema = set.schema("work").unwrap();
        let pin = set.pin("work").unwrap().clone();
        let ref_id = |nk: &str| {
            json!({
                "object_type": "intent",
                "namespace": {"instance": "test", "account": "root"},
                "native_key": nk
            })
        };
        let base_rows = vec![
            spy_row(
                1,
                "r1_match",
                "public",
                Coverage::Complete,
                5000,
                pin.clone(),
                false,
                BTreeMap::from([
                    ("status".into(), Knowledge::Value(json!("subject"))),
                    ("intent".into(), Knowledge::Value(ref_id("int-1"))),
                ]),
            ),
            spy_row(
                2,
                "r2_aside_missing",
                "public",
                Coverage::Complete,
                5000,
                pin.clone(),
                false,
                BTreeMap::from([
                    ("status".into(), Knowledge::Value(json!("aside"))),
                    ("intent".into(), Knowledge::Missing),
                ]),
            ),
        ];
        let run_both = |rows: &[(_, _)], filter: Filter, expect_pushdown: bool| -> Value {
            let ctx = Context::new(PathBuf::new(), 1000);
            let principal = crate::principal::Principal::bind(&set).unwrap();
            let req = SearchRequest {
                op: None,
                object_type: "request".into(),
                filter: Some(filter),
                limit: Some(50),
                continuation: None,
            };
            let unpushed_spy = PushdownSpy {
                rows: rows.to_vec(),
                enable_pushdown_filter: false,
                seen_pushdowns: std::cell::RefCell::new(Vec::new()),
                heads_by_keys_calls: std::cell::Cell::new(0),
                forbid_scans: false,
            };
            let pushed_spy = PushdownSpy {
                rows: rows.to_vec(),
                enable_pushdown_filter: true,
                seen_pushdowns: std::cell::RefCell::new(Vec::new()),
                heads_by_keys_calls: std::cell::Cell::new(0),
                forbid_scans: false,
            };
            let unpushed_rd = SqlRead {
                set: &set,
                source: Some((&unpushed_spy, schema)),
                null_rule: true,
                window: 100,
            };
            let pushed_rd = SqlRead {
                set: &set,
                source: Some((&pushed_spy, schema)),
                null_rule: true,
                window: 100,
            };
            let Answer::Enveloped { result: rl, .. } =
                search::read_search(&ctx, &req, 50, SCAN_LIMIT, &unpushed_rd, &principal).unwrap()
            else {
                panic!("expected enveloped answer");
            };
            let Answer::Enveloped { result: rp, .. } =
                search::read_search(&ctx, &req, 50, SCAN_LIMIT, &pushed_rd, &principal).unwrap()
            else {
                panic!("expected enveloped answer");
            };
            assert_eq!(rp, rl, "pushed vs unpushed mismatch for {:?}", req.filter);
            assert_eq!(
                pushed_spy
                    .seen_pushdowns
                    .borrow()
                    .first()
                    .is_some_and(Option::is_some),
                expect_pushdown,
                "pushdown eligibility mismatch for {:?}",
                req.filter
            );
            rp
        };
        let keys = |r: &Value| -> Vec<String> {
            r["objects"]
                .as_array()
                .unwrap()
                .iter()
                .map(|o| o["id"]["native_key"].as_str().unwrap().to_string())
                .collect()
        };

        // Pushed conjunction false by `status` on r2_aside_missing: qualified true.
        let conj = Filter::All(vec![
            Filter::Eq("status".into(), json!("subject")),
            Filter::Eq("intent".into(), ref_id("int-1")),
        ]);
        let r = run_both(&base_rows, conj.clone(), true);
        assert_eq!(keys(&r), ["r1_match"], "{r}");
        assert_eq!(r["basis"]["unresolved_excluded"], json!(0), "{r}");
        assert_eq!(r["basis"]["qualified"], json!(true), "{r}");

        // `any` form: True OR Unknown = True (qualified false, unresolved_excluded 0).
        let r = run_both(
            &base_rows,
            Filter::Any(vec![
                Filter::Eq("status".into(), json!("aside")),
                Filter::Eq("intent".into(), ref_id("int-1")),
            ]),
            false,
        );
        assert_eq!(keys(&r), ["r1_match", "r2_aside_missing"], "{r}");
        assert_eq!(r["basis"]["unresolved_excluded"], json!(0), "{r}");
        assert_eq!(r["basis"]["qualified"], json!(false), "{r}");

        // `none` form: NOT (True OR Unknown) = False (qualified true, unresolved_excluded 0).
        let r = run_both(
            &base_rows,
            Filter::NoneOf(vec![Filter::Any(vec![
                Filter::Eq("status".into(), json!("aside")),
                Filter::Eq("intent".into(), ref_id("int-1")),
            ])]),
            false,
        );
        assert_eq!(keys(&r), Vec::<String>::new(), "{r}");
        assert_eq!(r["basis"]["unresolved_excluded"], json!(0), "{r}");
        assert_eq!(r["basis"]["qualified"], json!(true), "{r}");

        // `none` form: NOT (False AND Unknown) = True (qualified false, unresolved_excluded 0).
        let r = run_both(
            &base_rows,
            Filter::NoneOf(vec![Filter::All(vec![
                Filter::Eq("status".into(), json!("subject")),
                Filter::Eq("intent".into(), ref_id("int-1")),
            ])]),
            false,
        );
        assert_eq!(keys(&r), ["r2_aside_missing"], "{r}");
        assert_eq!(r["basis"]["unresolved_excluded"], json!(0), "{r}");
        assert_eq!(r["basis"]["qualified"], json!(false), "{r}");

        // Same filter with a head where `status` matches and `intent` is missing:
        // qualified false, unresolved_excluded 1.
        let mut with_match = base_rows;
        with_match.push(spy_row(
            3,
            "r3_subject_missing",
            "public",
            Coverage::Complete,
            5000,
            pin,
            false,
            BTreeMap::from([
                ("status".into(), Knowledge::Value(json!("subject"))),
                ("intent".into(), Knowledge::Missing),
            ]),
        ));
        let r = run_both(&with_match, conj, true);
        assert_eq!(keys(&r), ["r1_match"], "{r}");
        assert_eq!(r["basis"]["unresolved_excluded"], json!(1), "{r}");
        assert_eq!(r["basis"]["qualified"], json!(false), "{r}");
    }

    #[test]
    fn narrow_pushdown_partial_skip_and_random_parity() {
        // spec: specs/ont/read-sql.md#R5
        // spec: specs/ont/read-sql.md#R6
        // spec: specs/ont/read-sql.md#R46
        let set = pushdown_test_set();
        let schema = set.schema("work").unwrap();
        let cur_pin = set.pin("work").unwrap().clone();
        let old_pin = ont_core::schema::SchemaPin {
            domain: "work".into(),
            version: 1,
            sha256: "c".repeat(64),
        };
        let ref_id = |instance: &str, ty: &str, nk: &str| {
            json!({
                "object_type": ty,
                "namespace": {"instance": instance, "account": "root"},
                "native_key": nk
            })
        };
        let run_pair = |rows: &[(Head, ont_sql::HistoryRow)], filter: Filter, limit: u64| {
            let ctx = Context::new(PathBuf::new(), 1000);
            let principal = crate::principal::Principal::bind(&set).unwrap();
            let req = SearchRequest {
                op: None,
                object_type: "request".into(),
                filter: Some(filter),
                limit: Some(limit),
                continuation: None,
            };
            let unpushed_spy = PushdownSpy {
                rows: rows.to_vec(),
                enable_pushdown_filter: false,
                seen_pushdowns: std::cell::RefCell::new(Vec::new()),
                heads_by_keys_calls: std::cell::Cell::new(0),
                forbid_scans: false,
            };
            let pushed_spy = PushdownSpy {
                rows: rows.to_vec(),
                enable_pushdown_filter: true,
                seen_pushdowns: std::cell::RefCell::new(Vec::new()),
                heads_by_keys_calls: std::cell::Cell::new(0),
                forbid_scans: false,
            };
            let unpushed_rd = SqlRead {
                set: &set,
                source: Some((&unpushed_spy, schema)),
                null_rule: true,
                window: 100,
            };
            let pushed_rd = SqlRead {
                set: &set,
                source: Some((&pushed_spy, schema)),
                null_rule: true,
                window: 100,
            };
            let Answer::Enveloped { result: ru, .. } = search::read_search_selected(
                &ctx,
                &req,
                None,
                limit as usize,
                SCAN_LIMIT,
                &unpushed_rd,
                &principal,
            )
            .unwrap() else {
                panic!("expected enveloped answer");
            };
            let Answer::Enveloped { result: rp, .. } = search::read_search_selected(
                &ctx,
                &req,
                None,
                limit as usize,
                SCAN_LIMIT,
                &pushed_rd,
                &principal,
            )
            .unwrap() else {
                panic!("expected enveloped answer");
            };
            assert_eq!(rp, ru, "pushed vs unpushed mismatch for {:?}", req.filter);
            let pd = pushed_spy
                .seen_pushdowns
                .borrow()
                .first()
                .cloned()
                .flatten();
            (rp, pd)
        };

        // Named rows: same-key different ns/type, fresh_until == now, u64, ruled out by 5th leaf.
        let r1 = ref_id("test", "intent", "int-1");
        let named_rows = vec![
            spy_row(
                1,
                "k1_match",
                "public",
                Coverage::Complete,
                1000, // fresh_until == now
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(r1.clone())),
                    ("status".into(), Knowledge::Value(json!("open"))),
                    ("state".into(), Knowledge::Value(json!(7))),
                    ("flag".into(), Knowledge::Value(json!(true))),
                    ("owner".into(), Knowledge::Value(json!("alice"))),
                ]),
            ),
            spy_row(
                2,
                "k2_other_ns",
                "public",
                Coverage::Complete,
                2000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    (
                        "intent".into(),
                        Knowledge::Value(ref_id("other", "intent", "int-1")),
                    ),
                    ("status".into(), Knowledge::Value(json!("open"))),
                ]),
            ),
            spy_row(
                3,
                "k3_other_type",
                "public",
                Coverage::Complete,
                2000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    (
                        "intent".into(),
                        Knowledge::Value(ref_id("test", "request", "int-1")),
                    ),
                    ("status".into(), Knowledge::Value(json!("open"))),
                ]),
            ),
            spy_row(
                4,
                "k4_ruled_out_by_owner",
                "public",
                Coverage::Complete,
                1000, // fresh_until == now: SQL keeps, Rust drops!
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(r1.clone())),
                    ("status".into(), Knowledge::Value(json!("open"))),
                    ("state".into(), Knowledge::Value(json!(7))),
                    ("flag".into(), Knowledge::Value(json!(true))),
                    ("owner".into(), Knowledge::Value(json!("bob"))),
                ]),
            ),
        ];

        // u64 leaf is left out alone while status is still pushed.
        let (res, pd) = run_pair(
            &named_rows,
            Filter::All(vec![
                Filter::Eq("state".into(), json!(u64::MAX)),
                Filter::Eq("status".into(), json!("open")),
            ]),
            50,
        );
        let pd = pd.expect("status term must still be pushed");
        assert_eq!(pd.terms.len(), 1);
        assert_eq!(pd.terms[0].property, "status");
        assert_eq!(res["basis"]["matched"], json!(0));
        // k2, k3 have absent state (R11 null -> dropped); k1, k4 have state=7 != u64::MAX -> dropped.
        assert_eq!(res["basis"]["scanned"], json!(0));

        // Two leaves on one property are both pushed.
        let (res, pd) = run_pair(
            &named_rows,
            Filter::All(vec![
                Filter::Eq("status".into(), json!("open")),
                Filter::Eq("status".into(), json!("closed")),
            ]),
            50,
        );
        let pd = pd.expect("both status terms must be pushed");
        assert_eq!(pd.terms.len(), 2);
        assert_eq!(pd.terms[0].property, "status");
        assert_eq!(pd.terms[1].property, "status");
        assert_eq!(res["basis"]["scanned"], json!(0));

        // 5 leaves (4 indexed + 1 unindexed): pushdown caps at 4 terms, Rust still drops k4 by owner.
        let (res, pd) = run_pair(
            &named_rows,
            Filter::All(vec![
                Filter::Eq("intent".into(), r1.clone()),
                Filter::Eq("status".into(), json!("open")),
                Filter::Eq("state".into(), json!(7)),
                Filter::Eq("flag".into(), json!(true)),
                Filter::Eq("owner".into(), json!("alice")),
            ]),
            1,
        );
        let pd = pd.expect("first 4 indexed terms pushed");
        assert_eq!(pd.terms.len(), 4);
        assert_eq!(res["basis"]["matched"], json!(1));
        assert_eq!(res["basis"]["scanned"], json!(1));
        assert!(res["continuation"].is_null());

        // Same-key refs with different namespace or object_type are dropped in Rust
        // (and scanned matches pushed vs unpushed).
        let (res, pd) = run_pair(&named_rows, Filter::Eq("intent".into(), r1), 50);
        assert!(pd.is_some());
        assert_eq!(res["basis"]["matched"], json!(2));
        assert_eq!(res["basis"]["scanned"], json!(2));

        // Deterministic PRNG property test: pushed == unpushed on random heads and filters.
        let mut seed = 0x5EED_CAFE_1234_5678u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut rand_rows = Vec::new();
        for i in 0..32usize {
            let tenant = if next().is_multiple_of(5) {
                "private"
            } else {
                "public"
            };
            let cov = if next().is_multiple_of(4) {
                Coverage::Partial
            } else {
                Coverage::Complete
            };
            let fresh = [999u64, 1000, 1001][(next() % 3) as usize];
            let pin = if next().is_multiple_of(3) {
                old_pin.clone()
            } else {
                cur_pin.clone()
            };
            let mut fields = BTreeMap::new();
            for prop in ["intent", "status", "state", "flag", "owner"] {
                match next() % 11 {
                    0 => {} // absent
                    1 => {
                        fields.insert(prop.into(), Knowledge::Missing);
                    }
                    2 => {
                        fields.insert(prop.into(), Knowledge::Null);
                    }
                    3 => {
                        fields.insert(prop.into(), Knowledge::Blank);
                    }
                    4 => {
                        fields.insert(prop.into(), Knowledge::Unknown);
                    }
                    5 => {
                        fields.insert(prop.into(), Knowledge::NotPerformed);
                    }
                    6 if pin == old_pin => {
                        // Wrong JSON type from an earlier schema version.
                        let wrong = match prop {
                            "state" => json!("not-an-int"),
                            "flag" => json!("not-a-bool"),
                            _ => json!(42),
                        };
                        fields.insert(prop.into(), Knowledge::Value(wrong));
                    }
                    _ => {
                        let v = match prop {
                            "intent" => match next() % 4 {
                                0 => ref_id("test", "intent", "int-1"),
                                1 => ref_id("test", "intent", "int-2"),
                                2 => ref_id("other", "intent", "int-1"),
                                _ => ref_id("test", "request", "int-1"),
                            },
                            "status" => json!(["open", "closed", "aside"][(next() % 3) as usize]),
                            "state" => json!([1i64, 7, -3][(next() % 3) as usize]),
                            "flag" => json!(next().is_multiple_of(2)),
                            _ => json!(["alice", "bob"][(next() % 2) as usize]),
                        };
                        fields.insert(prop.into(), Knowledge::Value(v));
                    }
                }
            }
            rand_rows.push(spy_row(
                (i + 1) as i64,
                &format!("rk{i:02}"),
                tenant,
                cov,
                fresh,
                pin,
                i == 31,
                fields,
            ));
        }
        fn build_f(next: &mut dyn FnMut() -> u64, depth: usize) -> Filter {
            let ref_id = |instance: &str, nk: &str| {
                json!({
                    "object_type": "intent",
                    "namespace": {"instance": instance, "account": "root"},
                    "native_key": nk
                })
            };
            if depth == 0 || (depth < 3 && next().is_multiple_of(3)) {
                let props = ["intent", "status", "state", "flag", "owner"];
                let p = props[(next() % props.len() as u64) as usize];
                let mk_v = |next: &mut dyn FnMut() -> u64| match p {
                    "intent" => match next() % 3 {
                        0 => ref_id("test", "int-1"),
                        1 => ref_id("test", "int-2"),
                        _ => ref_id("other", "int-1"),
                    },
                    "status" => json!(["open", "closed", "aside"][(next() % 3) as usize]),
                    "state" => match next() % 4 {
                        0 => json!(1),
                        1 => json!(7),
                        2 => json!(-3),
                        _ => json!(u64::MAX),
                    },
                    "flag" => json!(next().is_multiple_of(2)),
                    _ => json!(["alice", "bob"][(next() % 2) as usize]),
                };
                return match next() % 6 {
                    0 => Filter::Eq(p.into(), mk_v(next)),
                    1 => Filter::Ne(p.into(), mk_v(next)),
                    2 => {
                        let n = (next() % 4) as usize;
                        Filter::In(p.into(), (0..n).map(|_| mk_v(next)).collect())
                    }
                    3 if p == "status" || p == "state" || p == "owner" => {
                        Filter::Lt(p.into(), mk_v(next))
                    }
                    4 => Filter::Unresolved(p.into()),
                    _ => Filter::Eq(p.into(), mk_v(next)),
                };
            }
            let n = 1 + (next() % 3) as usize;
            let children: Vec<Filter> = (0..n).map(|_| build_f(next, depth - 1)).collect();
            match next() % 3 {
                0 => Filter::All(children),
                1 => Filter::Any(children),
                _ => Filter::NoneOf(children),
            }
        }
        for _ in 0..100 {
            let filter = build_f(&mut next, 3);
            let limit = 1 + (next() % 10);
            let _ = run_pair(&rand_rows, filter, limit);
        }
    }

    fn render_pushdown_test_set() -> SchemaSet {
        let raw = serde_json::to_vec(&json!({
            "format": "ontology-schema/v1",
            "domain": "work",
            "version": 1,
            "namespace": {"instance": "test", "account": "root"},
            "scope_keys": ["tenant"],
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
                        "status": {"type": "string", "required": true},
                        "note": {"type": "string", "required": false}
                    }
                }
            },
            "link_types": {
                "intent_link": {
                    "from": "request",
                    "via": "intent",
                    "to": "intent",
                    "cardinality": "many_to_one",
                    "names": {"forward": "intent_target", "reverse": "requests"}
                }
            },
            "views": {
                "requests_of_intent": {
                    "object_type": "request",
                    "args": ["intent"],
                    "filter": {"eq": ["intent", "$intent"]},
                    "order": [{"property": "status", "direction": "asc"}],
                    "columns": [
                        {"header": "Key", "property": "$key"},
                        {"header": "Status", "property": "status"}
                    ]
                },
                "requests_conj": {
                    "object_type": "request",
                    "args": ["intent"],
                    "filter": {"all": [
                        {"eq": ["intent", "$intent"]},
                        {"eq": ["status", "ready"]}
                    ]},
                    "order": [{"property": "status", "direction": "asc"}],
                    "columns": [
                        {"header": "Key", "property": "$key"},
                        {"header": "Status", "property": "status"}
                    ]
                }
            },
            "grants": [{
                "principal": "agent",
                "scope": {"tenant": "public"},
                "read": ["intent", "request"],
                "derive": ["intent", "request"],
                "actions": []
            }]
        }))
        .unwrap();
        let checked = ont_core::schema::Schema::check_bytes(&raw, &BTreeSet::new()).unwrap();
        SchemaSet::new(vec![checked]).unwrap()
    }

    #[test]
    fn render_pushes_down_single_ref_eq_while_around_and_aggregate_do_not() {
        // spec: specs/ont/read-sql.md#R6
        // spec: specs/ont/read-sql.md#R46
        // spec: specs/ont/read.md#R32
        let set = render_pushdown_test_set();
        let schema = set.schema("work").unwrap();
        let pin = set.pin("work").unwrap().clone();
        let ref_id = json!({
            "object_type": "intent",
            "namespace": {"instance": "test", "account": "root"},
            "native_key": "int-1"
        });
        let rows = vec![spy_row(
            1,
            "r1",
            "public",
            Coverage::Complete,
            5000,
            pin,
            false,
            BTreeMap::from([
                ("intent".into(), Knowledge::Value(ref_id.clone())),
                ("status".into(), Knowledge::Value(json!("ready"))),
            ]),
        )];
        let ctx = Context::new(PathBuf::new(), 1000);
        let principal = crate::principal::Principal::bind(&set).unwrap();

        // render: must ask the store for a projected page WITH a 1-term pushdown on `intent`.
        let render_spy = PushdownSpy {
            rows: rows.clone(),
            enable_pushdown_filter: true,
            seen_pushdowns: std::cell::RefCell::new(Vec::new()),
            heads_by_keys_calls: std::cell::Cell::new(0),
            forbid_scans: false,
        };
        let render_rd = SqlRead {
            set: &set,
            source: Some((&render_spy, schema)),
            null_rule: false,
            window: 100,
        };
        let render_req = RenderRequest::parse(
            json!({"op": "render", "view": "requests_of_intent", "args": {"intent": "int-1"}})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        let Answer::Plain(r_ans) =
            crate::render::read_render(&ctx, &render_req, &render_rd, &principal).unwrap()
        else {
            panic!("expected plain render answer");
        };
        assert_eq!(r_ans["rows"], json!(1), "{r_ans}");
        let render_pds = render_spy.seen_pushdowns.borrow();
        let pd = render_pds
            .first()
            .and_then(Option::as_ref)
            .expect("render must ask the store for a page WITH a pushdown");
        assert_eq!(pd.terms.len(), 1, "{pd:?}");
        assert_eq!(pd.terms[0].property, "intent");
        assert_eq!(pd.terms[0].form, PushdownForm::Ref);
        assert_eq!(pd.terms[0].values, vec!["int-1"]);

        // around with the exact same filter: must ask without a pushdown.
        let around_spy = PushdownSpy {
            rows: rows.clone(),
            enable_pushdown_filter: true,
            seen_pushdowns: std::cell::RefCell::new(Vec::new()),
            heads_by_keys_calls: std::cell::Cell::new(0),
            forbid_scans: false,
        };
        let around_rd = SqlRead {
            set: &set,
            source: Some((&around_spy, schema)),
            null_rule: false,
            window: 100,
        };
        let around_req = crate::around::AroundRequest::parse(
            json!({
                "op": "search_around",
                "from": {"object_type": "request", "where": {"eq": ["intent", ref_id]}},
                "path": ["intent_target"]
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let _ = crate::around::read_around(&ctx, &around_req, &around_rd, &principal).unwrap();
        assert!(
            around_spy
                .seen_pushdowns
                .borrow()
                .iter()
                .all(Option::is_none),
            "around must not push down: {:?}",
            around_spy.seen_pushdowns.borrow()
        );

        // aggregate with the exact same filter: must ask without a pushdown.
        let agg_spy = PushdownSpy {
            rows,
            enable_pushdown_filter: true,
            seen_pushdowns: std::cell::RefCell::new(Vec::new()),
            heads_by_keys_calls: std::cell::Cell::new(0),
            forbid_scans: false,
        };
        let agg_rd = SqlRead {
            set: &set,
            source: Some((&agg_spy, schema)),
            null_rule: true,
            window: 100,
        };
        let filter = Filter::Eq("intent".into(), ref_id);
        let plan = crate::aggregate::Plan {
            object_type: "request",
            filter: Some(&filter),
            group_by: Vec::new(),
            metrics: vec![crate::aggregate::Metric::Count],
            sql: true,
        };
        let _ = crate::aggregate::read_plan(&ctx, &plan, &agg_rd, &principal).unwrap();
        assert!(
            agg_spy.seen_pushdowns.borrow().iter().all(Option::is_none),
            "aggregate must not push down: {:?}",
            agg_spy.seen_pushdowns.borrow()
        );
    }

    /// Test wrapper that disables `CandidateCondition::narrow` on candidate scans.
    struct UnnarrowedRead<'a>(&'a SqlRead<'a>);

    impl AroundSource for UnnarrowedRead<'_> {
        fn schema_set(&self) -> &SchemaSet {
            AroundSource::schema_set(self.0)
        }
        fn head_access(&self, id: &Id) -> Result<Option<HeadAccess>, StoreRefusal> {
            AroundSource::head_access(self.0, id)
        }
        fn candidate_access(
            &self,
            ty: &str,
            condition: Option<&CandidateCondition>,
            now: u64,
            limit: usize,
            after: Option<&Id>,
            scopes: &[Scope],
        ) -> Result<Vec<HeadAccess>, StoreRefusal> {
            let off = condition.map(|c| CandidateCondition {
                property: c.property.clone(),
                values: c.values.clone(),
                used: c.used.clone(),
                absent: c.absent,
                has_unresolved: c.has_unresolved,
                fit: c.fit,
                narrow: false,
                necessary: c.necessary.clone(),
            });
            self.0
                .candidates(ty, off.as_ref(), now, limit, after, scopes, None)
        }
        fn head_after_access(
            &self,
            access: &HeadAccess,
        ) -> Result<Option<SchemaHead>, StoreRefusal> {
            self.0.head_after_access(access)
        }
        fn heads_after_access(
            &self,
            accesses: &[HeadAccess],
        ) -> Vec<Result<Option<SchemaHead>, StoreRefusal>> {
            self.0.heads_after_access(accesses)
        }
        fn null_rule(&self) -> bool {
            AroundSource::null_rule(self.0)
        }
    }

    #[test]
    fn render_narrow_equals_unnarrowed_across_head_kinds() {
        // spec: specs/ont/read-sql.md#R5
        // spec: specs/ont/read-sql.md#R6
        // spec: specs/ont/read.md#R32
        let set = render_pushdown_test_set();
        let schema = set.schema("work").unwrap();
        let cur_pin = set.pin("work").unwrap().clone();
        let old_pin = ont_core::schema::SchemaPin {
            domain: "work".into(),
            version: 1,
            sha256: "c".repeat(64),
        };
        let ref_id = |nk: &str| {
            json!({
                "object_type": "intent",
                "namespace": {"instance": "test", "account": "root"},
                "native_key": nk
            })
        };
        let rows = vec![
            // match
            spy_row(
                1,
                "k1_match",
                "public",
                Coverage::Complete,
                5000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-1"))),
                    ("status".into(), Knowledge::Value(json!("ready"))),
                ]),
            ),
            // no match (second leaf false, first leaf matches)
            spy_row(
                2,
                "k2_no_match",
                "public",
                Coverage::Complete,
                5000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-1"))),
                    ("status".into(), Knowledge::Value(json!("other"))),
                ]),
            ),
            // no match (first leaf missing, second leaf false -> ruled out by narrow)
            spy_row(
                3,
                "k3_missing_first_false_second",
                "public",
                Coverage::Complete,
                5000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Missing),
                    ("status".into(), Knowledge::Value(json!("other"))),
                ]),
            ),
            // explicit missing
            spy_row(
                4,
                "k4_explicit_missing",
                "public",
                Coverage::Complete,
                5000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Missing),
                    ("status".into(), Knowledge::Missing),
                ]),
            ),
            // absent optional ref property (ontology-owned, null_rule=false in render)
            spy_row(
                5,
                "k5_absent",
                "public",
                Coverage::Complete,
                5000,
                cur_pin.clone(),
                false,
                BTreeMap::from([("status".into(), Knowledge::Value(json!("ready")))]),
            ),
            // partial coverage
            spy_row(
                6,
                "k6_partial",
                "public",
                Coverage::Partial,
                5000,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-2"))),
                    ("status".into(), Knowledge::Value(json!("other"))),
                ]),
            ),
            // stale head
            spy_row(
                7,
                "k7_stale",
                "public",
                Coverage::Complete,
                999,
                cur_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(ref_id("int-2"))),
                    ("status".into(), Knowledge::Value(json!("other"))),
                ]),
            ),
            // value of another JSON type (earlier schema version)
            spy_row(
                8,
                "k8_wrong_type",
                "public",
                Coverage::Complete,
                5000,
                old_pin.clone(),
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(json!("not-a-ref"))),
                    ("status".into(), Knowledge::Value(json!(42))),
                ]),
            ),
            // corrupt ref value (malformed object without id fields)
            spy_row(
                9,
                "k9_corrupt_value",
                "public",
                Coverage::Complete,
                5000,
                old_pin,
                false,
                BTreeMap::from([
                    ("intent".into(), Knowledge::Value(json!({"bad": true}))),
                    ("status".into(), Knowledge::Missing),
                ]),
            ),
        ];

        let ctx = Context::new(PathBuf::new(), 1000);
        let principal = crate::principal::Principal::bind(&set).unwrap();
        let req = RenderRequest::parse(
            json!({"op": "render", "view": "requests_conj", "args": {"intent": "int-1"}})
                .to_string()
                .as_bytes(),
        )
        .unwrap();

        let spy = PushdownSpy {
            rows: rows.clone(),
            enable_pushdown_filter: true,
            seen_pushdowns: std::cell::RefCell::new(Vec::new()),
            heads_by_keys_calls: std::cell::Cell::new(0),
            forbid_scans: false,
        };
        let rd = SqlRead {
            set: &set,
            source: Some((&spy, schema)),
            null_rule: false,
            window: 100,
        };
        let Answer::Plain(narrow_ans) =
            crate::render::read_render(&ctx, &req, &rd, &principal).unwrap()
        else {
            panic!("expected plain render answer");
        };
        let Answer::Plain(off_ans) =
            crate::render::read_render(&ctx, &req, &UnnarrowedRead(&rd), &principal).unwrap()
        else {
            panic!("expected plain render answer");
        };
        assert_eq!(narrow_ans, off_ans);
        assert_eq!(narrow_ans["rows"], json!(1));
        assert_eq!(
            narrow_ans["markdown"].as_str().unwrap(),
            off_ans["markdown"].as_str().unwrap()
        );
        assert!(
            spy.seen_pushdowns
                .borrow()
                .first()
                .is_some_and(Option::is_some),
            "render must push down conjunction terms"
        );

        // Also check corrupt payload (`head_row` fails `store_failure`):
        // - on a non-false head, both narrow on and off fail `store_failure`.
        // - on a definitely-false head, narrow on skips the payload read (R5).
        struct CorruptRowSpy {
            inner: PushdownSpy,
            bad_seq: i64,
        }
        impl DomainRead for CorruptRowSpy {
            fn head(&self, object_type: &str, key: &str) -> Result<Option<Head>, ont_sql::Refusal> {
                self.inner.head(object_type, key)
            }
            fn history(
                &self,
                object_type: &str,
                key: &str,
            ) -> Result<Vec<ont_sql::HistoryRow>, ont_sql::Refusal> {
                self.inner.history(object_type, key)
            }
            fn head_row(&self, head: &Head) -> Result<ont_sql::HistoryRow, ont_sql::Refusal> {
                if head.sequence == self.bad_seq {
                    return Err(ont_sql::Refusal {
                        code: "store_failure",
                        violations: Vec::new(),
                    });
                }
                self.inner.head_row(head)
            }
            fn heads_by_keys(
                &self,
                keys: &[(&str, &str)],
            ) -> Result<Vec<ont_sql::HeadWithRow>, ont_sql::Refusal> {
                Ok(keys
                    .iter()
                    .map(|(ty, k)| match self.head(ty, k)? {
                        Some(h) => Ok(Some((h.clone(), self.head_row(&h)?))),
                        None => Ok(None),
                    })
                    .collect())
            }
            fn head_access(
                &self,
                object_type: &str,
                key: &str,
            ) -> Result<Option<ont_sql::HeadAccess>, ont_sql::Refusal> {
                self.inner.head_access(object_type, key)
            }
            fn scan_heads(
                &self,
                object_type: &str,
                after_key: Option<&str>,
                limit: usize,
            ) -> Result<Vec<ont_sql::HeadAccess>, ont_sql::Refusal> {
                self.inner.scan_heads(object_type, after_key, limit)
            }
            fn live_keys(
                &self,
                object_type: &str,
                limit: usize,
            ) -> Result<Vec<String>, ont_sql::Refusal> {
                self.inner.live_keys(object_type, limit)
            }
            fn object_view_page(
                &self,
                object_type: &str,
                after_key: Option<&str>,
                limit: usize,
            ) -> Result<Vec<ObjectViewRow>, ont_sql::Refusal> {
                self.inner.object_view_page(object_type, after_key, limit)
            }
            fn object_view_projected_page(
                &self,
                object_type: &str,
                after_key: Option<&str>,
                limit: usize,
                props: &[&str],
                pushdown: Option<&ont_sql::CandidatePushdown>,
            ) -> Result<Option<Vec<ObjectViewRow>>, ont_sql::Refusal> {
                self.inner.object_view_projected_page(
                    object_type,
                    after_key,
                    limit,
                    props,
                    pushdown,
                )
            }
            fn latest_install_provenance(
                &self,
            ) -> Result<ont_sql::InstallProvenance, ont_sql::Refusal> {
                self.inner.latest_install_provenance()
            }
            fn history_page(
                &self,
                before_seq: Option<i64>,
                limit: usize,
            ) -> Result<Vec<ont_sql::HistoryRow>, ont_sql::Refusal> {
                self.inner.history_page(before_seq, limit)
            }
            fn action_log_page(
                &self,
                query: &ont_sql::ActionLogQuery,
                limit: usize,
            ) -> Result<Vec<ont_sql::AppliedAction>, ont_sql::Refusal> {
                self.inner.action_log_page(query, limit)
            }
            fn refused_actions_page(
                &self,
                query: &ont_sql::RefusedActionsQuery,
                limit: usize,
            ) -> Result<Vec<ont_sql::RefusedAction>, ont_sql::Refusal> {
                self.inner.refused_actions_page(query, limit)
            }
            fn types_read(
                &self,
                schema: &Schema,
                def: &FunctionDef,
            ) -> Result<BTreeSet<String>, ont_sql::SelectRefusal> {
                self.inner.types_read(schema, def)
            }
            fn run_select(
                &self,
                schema: &Schema,
                def: &FunctionDef,
                args: &BTreeMap<String, Value>,
                now: u64,
            ) -> Result<ont_sql::SelectRows, ont_sql::SelectRefusal> {
                self.inner.run_select(schema, def, args, now)
            }
            fn action_count(&self) -> Result<usize, ont_sql::Refusal> {
                self.inner.action_count()
            }
            fn find_action(
                &self,
                action_id: &str,
            ) -> Result<Option<ont_sql::LoggedAction>, ont_sql::Refusal> {
                self.inner.find_action(action_id)
            }
            fn last_applied_seq(&self) -> Result<Option<u64>, ont_sql::Refusal> {
                self.inner.last_applied_seq()
            }
        }
        let corrupt_match = CorruptRowSpy {
            inner: PushdownSpy {
                rows: rows.clone(),
                enable_pushdown_filter: true,
                seen_pushdowns: std::cell::RefCell::new(Vec::new()),
                heads_by_keys_calls: std::cell::Cell::new(0),
                forbid_scans: false,
            },
            bad_seq: 1, // k1_match
        };
        let cm_rd = SqlRead {
            set: &set,
            source: Some((&corrupt_match, schema)),
            null_rule: false,
            window: 100,
        };
        assert!(matches!(
            crate::render::read_render(&ctx, &req, &cm_rd, &principal),
            Err(Failure::Internal(i)) if i.code == "store_failure"
        ));
        assert!(matches!(
            crate::render::read_render(&ctx, &req, &UnnarrowedRead(&cm_rd), &principal),
            Err(Failure::Internal(i)) if i.code == "store_failure"
        ));

        let corrupt_false = CorruptRowSpy {
            inner: PushdownSpy {
                rows,
                enable_pushdown_filter: true,
                seen_pushdowns: std::cell::RefCell::new(Vec::new()),
                heads_by_keys_calls: std::cell::Cell::new(0),
                forbid_scans: false,
            },
            bad_seq: 3, // k3_missing_first_false_second
        };
        let cf_rd = SqlRead {
            set: &set,
            source: Some((&corrupt_false, schema)),
            null_rule: false,
            window: 100,
        };
        let Answer::Plain(cf_narrow) =
            crate::render::read_render(&ctx, &req, &cf_rd, &principal).unwrap()
        else {
            panic!("expected plain render answer");
        };
        assert_eq!(cf_narrow["markdown"], narrow_ans["markdown"]);
        assert!(matches!(
            crate::render::read_render(&ctx, &req, &UnnarrowedRead(&cf_rd), &principal),
            Err(Failure::Internal(i)) if i.code == "store_failure"
        ));
    }
}
