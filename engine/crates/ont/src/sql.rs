//! `get`, `search`, `around`, `aggregate`, `log`, `describe`, `render` and
//! `backup` on the second store core, `ont-sql` (`specs/ont/read-sql.md`):
//! the readers of the present core run over [`SqlRead`], one snapshot of one
//! domain's file a request; candidates are chosen by SQL over the view
//! `object_<type>`. Added here only: `history` and `select` in get, `select`
//! in search, `limit: 0`, the null rule of search (R11) and of aggregate
//! (R16), the metrics and keys of aggregate (R13 to R15), the filters of log
//! (R17 to R21), `about` and `names` of describe (R27, R28) and the copies of
//! each domain's file (R30, R31).
use crate::aggregate::{Bucket, GroupKey, MAX_GROUP_KEYS, Metric, Plan};
use crate::around::{AroundRequest, AroundSource, MAX_HOPS};
use crate::describe::DescribeRequest;
use crate::get::{GetRequest, GetSource};
use crate::render::RenderRequest;
use crate::search::{self, DEFAULT_LIMIT, Filter, MAX_LIMIT, SCAN_LIMIT, SearchRequest};
use crate::{Answer, Context, Failure, Internal, Refusal};
use ont_core::schema::{ObjectType, Schema, SchemaPin, SchemaSet, valid_name};
use ont_core::{Coverage, Id, Knowledge, Observation, Scope};
use ont_sql::rusqlite::params;
use ont_sql::{Head, Snapshot as SqlSnapshot, Store};
use ont_store::schema_mode::{
    CandidateCondition, HeadAccess, InstallProvenance, MAX_HISTORY_OBSERVATIONS, SchemaHead,
    SchemaHistory, SchemaObservation, StoreRefusal,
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
const PAGE: i64 = 256;

/// The get request of the SQL core: `GetRequest` and `history`, `select`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SqlGetRequest {
    #[serde(default)]
    op: Option<String>,
    id: Id,
    #[serde(default)]
    history: Option<u64>,
    #[serde(default)]
    select: Option<Vec<String>>,
}
impl SqlGetRequest {
    fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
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
}

/// The search request of the SQL core: `SearchRequest`'s members and `select`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SqlSearchRequest {
    #[serde(default)]
    op: Option<String>,
    object_type: String,
    #[serde(rename = "where", default)]
    filter: Option<Filter>,
    #[serde(default)]
    limit: Option<u64>,
    #[serde(default)]
    continuation: Option<String>,
    #[serde(default)]
    select: Option<Vec<String>>,
}
impl SqlSearchRequest {
    fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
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

/// A refusal of `ont-sql` as an answer: `store_failure` is internal and
/// located at the caller, `schema_violation` carries its violations.
#[track_caller]
pub(crate) fn sql_err(e: ont_sql::Refusal) -> Failure {
    match e.code {
        "store_failure" => {
            let at = std::panic::Location::caller();
            Failure::Internal(Internal {
                code: "store_failure",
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

/// Open the directory (R3).
#[track_caller]
fn open(dir: &Path) -> Result<Store, Failure> {
    match Store::open(dir) {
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

/// `get` (R2, R8, R9): the present core's reader over the snapshot.
pub(crate) fn get(ctx: &Context, request: &[u8], dir: &Path) -> Result<Answer, Failure> {
    let req = SqlGetRequest::parse(request)?;
    let history = match req.history {
        None => MAX_HISTORY,
        Some(n) if n > MAX_HISTORY => {
            return Err(limit_too_large("/history", "integer from 0 to 100"));
        }
        Some(n) => n,
    };
    check_select_form(req.select.as_deref())?;
    let store = open(dir)?;
    let set = store.schema_set();
    let opened = snapshot(&store, set.schema_of(&req.id.object_type))?;
    let source = SqlRead {
        set,
        source: opened.as_ref().map(|(s, schema)| (s, *schema)),
        null_rule: false,
        window: usize::try_from(history.max(1)).unwrap_or(MAX_HISTORY_OBSERVATIONS),
    };
    let get = GetRequest {
        op: req.op.clone(),
        id: req.id.clone(),
    };
    let mut answer = crate::get::read_get(ctx, &get, &source)?;
    if let Some(names) = req.select.as_deref() {
        search::check_select(Some(names), |name| {
            set.properties(&req.id.object_type)
                .is_some_and(|props| props.contains_key(name))
        })?;
        if let Answer::Enveloped { result, .. } = &mut answer {
            select_observations(result, names);
        }
    }
    Ok(answer)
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

/// `search` (R2, R9, R10, R11): the present core's reader, the null rule on.
pub(crate) fn search(ctx: &Context, request: &[u8], dir: &Path) -> Result<Answer, Failure> {
    let req = SqlSearchRequest::parse(request)?;
    let limit = match req.limit {
        None => DEFAULT_LIMIT,
        Some(n) if n > MAX_LIMIT => {
            return Err(limit_too_large("/limit", "integer from 1 to 1000"));
        }
        Some(n) => n,
    } as usize;
    check_select_form(req.select.as_deref())?;
    let store = open(dir)?;
    let set = store.schema_set();
    let schema = set
        .schema_of(&req.object_type)
        .or_else(|| set.schema_of_interface(&req.object_type));
    let opened = snapshot(&store, schema)?;
    let source = SqlRead {
        set,
        source: opened.as_ref().map(|(s, schema)| (s, *schema)),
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
    } = req;
    let search = SearchRequest {
        op,
        object_type,
        filter,
        limit: given,
        continuation,
    };
    search::read_search_selected(ctx, &search, select.as_deref(), limit, SCAN_LIMIT, &source)
}

/// `around` (R2, R10): the present core's reader, ont-store's candidates.
pub(crate) fn around(ctx: &Context, request: &[u8], dir: &Path) -> Result<Answer, Failure> {
    let req = AroundRequest::parse(request)?;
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
    let store = open(dir)?;
    let set = store.schema_set();
    let schema = set
        .schema_of(&req.from.object_type)
        .or_else(|| set.schema_of_interface(&req.from.object_type));
    let opened = snapshot(&store, schema)?;
    let source = SqlRead {
        set,
        source: opened.as_ref().map(|(s, schema)| (s, *schema)),
        null_rule: false,
        window: MAX_HISTORY_OBSERVATIONS,
    };
    crate::around::read_around(ctx, &req, &source)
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

/// `aggregate` (R13 to R16): the request is checked before the open, then
/// the present core's reader runs over the snapshot with the null rule.
pub(crate) fn aggregate(ctx: &Context, request: &[u8], dir: &Path) -> Result<Answer, Failure> {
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
    let store = open(dir)?;
    let set = store.schema_set();
    let opened = snapshot(&store, set.schema_of(&req.object_type))?;
    let source = SqlRead {
        set,
        source: opened.as_ref().map(|(s, schema)| (s, *schema)),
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
    crate::aggregate::read_plan(ctx, &plan, &source)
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
    parameters: Option<bool>,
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
}

/// `log` (R17 to R22): applied rows from the `action_log` of each domain
/// file, refused rows from `DIR/refusals.jsonl`.
pub(crate) fn log(_ctx: &Context, request: &[u8], dir: &Path) -> Result<Answer, Failure> {
    let req: SqlLogRequest = crate::cli::parse_request(request)?;
    let SqlLogRequest {
        outcome,
        action_type,
        since,
        until,
        actor,
        parameters,
        limit,
        continuation,
        object,
        action_id,
        domain,
        basis,
    } = req;
    let log = crate::log::LogRequest {
        outcome,
        action_type,
        since,
        until,
        actor,
        parameters,
        limit,
        continuation,
    };
    let additions = crate::log::LogAdditions {
        object,
        action_id,
        domain,
        basis: basis.unwrap_or(false),
    };
    crate::log::read_log_sql(&log, &additions, dir, || open(dir))
}

/// `render` (R24): the view's schema is the first, in pin order, whose
/// `views` holds the view; the present core's reader runs over one snapshot
/// of that schema's domain, with no null rule in the view's filter.
pub(crate) fn render(ctx: &Context, req: &RenderRequest, dir: &Path) -> Result<Answer, Failure> {
    let store = open(dir)?;
    let set = store.schema_set();
    let schema = set
        .pins()
        .keys()
        .filter_map(|d| set.schema(d))
        .find(|s| s.views.contains_key(&req.view));
    let opened = snapshot(&store, schema)?;
    let source = SqlRead {
        set,
        source: opened.as_ref().map(|(s, schema)| (s, *schema)),
        null_rule: false,
        window: MAX_HISTORY_OBSERVATIONS,
    };
    crate::render::read_render(ctx, req, &source)
}

/// The describe request of the SQL core (R26): `DescribeRequest`'s members
/// and `about`, `names`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SqlDescribeRequest {
    #[serde(default)]
    op: Option<String>,
    #[serde(default)]
    domain: Option<String>,
    #[serde(default)]
    object_type: Option<String>,
    #[serde(default)]
    about: Option<String>,
    #[serde(default)]
    names: Option<bool>,
}

/// SQLITE_BUSY is `store_busy`, any other SQLite error `store_failure`.
#[track_caller]
fn sqlite_err(e: ont_sql::rusqlite::Error) -> Failure {
    match e {
        ont_sql::rusqlite::Error::SqliteFailure(f, _)
            if f.code == ont_sql::rusqlite::ErrorCode::DatabaseBusy =>
        {
            Refusal::new("store_busy").into()
        }
        _ => sql_err(ont_sql::Refusal {
            code: "store_failure",
            violations: Vec::new(),
        }),
    }
}

/// `describe` (R26 to R28): the request is checked before the open; the
/// provenance is each domain's latest install, read in its own snapshot.
pub(crate) fn describe(ctx: &Context, request: &[u8], dir: &Path) -> Result<Answer, Failure> {
    let _ = ctx;
    let req: SqlDescribeRequest = crate::cli::parse_request(request)?;
    if req.op.as_deref().is_some_and(|op| op != "describe") {
        return Err(
            Refusal::input("invalid_request", "/op", "must be describe when non-null").into(),
        );
    }
    if req.object_type.is_some() && req.about.is_some() {
        return Err(Refusal::input(
            "invalid_request",
            "/about",
            "object_type or about, not both",
        )
        .into());
    }
    let store = open(dir)?;
    let mut provenance = BTreeMap::new();
    for domain in store.domains() {
        let snapshot = match store.snapshot(domain) {
            Ok(snapshot) => snapshot,
            Err(e) => return Err(sql_err(e)),
        };
        let row = match snapshot.connection().query_row(
            "SELECT source_repository,source_commit,source_path FROM schema_installs ORDER BY version DESC LIMIT 1",
            [],
            |r| {
                Ok(InstallProvenance {
                    repository: r.get(0)?,
                    commit: r.get(1)?,
                    path: r.get(2)?,
                })
            },
        ) {
            Ok(row) => row,
            Err(e) => return Err(sqlite_err(e)),
        };
        provenance.insert(domain.to_string(), row);
    }
    let SqlDescribeRequest {
        op,
        domain,
        object_type,
        about,
        names,
    } = req;
    let describe = DescribeRequest {
        op,
        domain,
        object_type,
    };
    crate::describe::read_describe(
        &describe,
        store.schema_set(),
        &provenance,
        about.as_deref(),
        names.unwrap_or(false),
    )
}

/// `backup` (R30, R31): one verified copy of each domain's file under
/// `DIR/backup`, then the newest three of each domain kept.
pub(crate) fn backup(ctx: &Context, dir: &Path) -> Result<Answer, Failure> {
    crate::refuse_read_only(ctx)?;
    let store = open(dir)?;
    let revision = crate::principal::fresh_revision()?;
    let pins = store.schema_set().pins().clone();
    let (files, retention_failure) = crate::backup::take_domains(&store, dir, ctx.now)?;
    Ok(Answer::Enveloped {
        pins,
        revision,
        result: json!({"files":files,"retention_failure":retention_failure}),
    })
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
    source: Option<(&'a SqlSnapshot, &'a Schema)>,
    /// The null rule of R11 in the candidates and the filter of search.
    null_rule: bool,
    /// The newest observations a history keeps (R8), at least 1.
    window: usize,
}

/// A row of the view, with what the candidate rule reads.
struct Row {
    key: String,
    scope: Scope,
    fields: BTreeMap<String, Knowledge>,
    coverage: Coverage,
    fresh_until: u64,
    pin: SchemaPin,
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

    /// A stored scope: a `Scope::Domain` of the snapshot's domain.
    fn scope(raw: &str, schema: &Schema) -> Result<Scope, StoreRefusal> {
        let scope: Scope = serde_json::from_str(raw).map_err(|_| store_failure())?;
        match &scope {
            Scope::Domain { domain, .. } if *domain == schema.domain => Ok(scope),
            _ => Err(store_failure()),
        }
    }

    /// One page of the view `object_<ty>` after `after`, in key order.
    fn rows(
        snapshot: &SqlSnapshot,
        schema: &Schema,
        ty: &str,
        after: &str,
    ) -> Result<Vec<Row>, StoreRefusal> {
        if !valid_name(ty) {
            return Err(store_failure());
        }
        let sql = format!(
            "SELECT o._key, o._scope, hd.fields, hi.coverage, hi.fresh_until, hi.schema_version, s.sha256 \
             FROM \"object_{ty}\" o JOIN heads hd ON hd.sequence=o._sequence \
             JOIN history hi ON hi.sequence=o._sequence \
             JOIN schema_installs s ON s.version=hi.schema_version \
             WHERE o._key > ?1 ORDER BY o._key LIMIT ?2"
        );
        let db = |e: ont_sql::rusqlite::Error| match e {
            ont_sql::rusqlite::Error::SqliteFailure(f, _)
                if f.code == ont_sql::rusqlite::ErrorCode::DatabaseBusy =>
            {
                StoreRefusal::busy()
            }
            _ => store_failure(),
        };
        let connection = snapshot.connection();
        let mut stmt = connection.prepare(&sql).map_err(db)?;
        let raw = stmt
            .query_map(params![after, PAGE], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })
            .map_err(db)?;
        let mut rows = Vec::new();
        for r in raw {
            let (key, scope, fields, coverage, fresh_until, version, sha256) = r.map_err(db)?;
            rows.push(Row {
                key,
                scope: Self::scope(&scope, schema)?,
                fields: serde_json::from_str(&fields).map_err(|_| store_failure())?,
                coverage: serde_json::from_value(Value::String(coverage))
                    .map_err(|_| store_failure())?,
                fresh_until: u64::try_from(fresh_until).map_err(|_| store_failure())?,
                pin: SchemaPin {
                    domain: schema.domain.clone(),
                    version: u64::try_from(version).map_err(|_| store_failure())?,
                    sha256,
                },
            });
        }
        Ok(rows)
    }

    /// Whether a live head is a candidate for `condition` (R6): exactly the
    /// heads ont-store's projection lists.
    fn candidate(
        &self,
        ty: &ObjectType,
        condition: &CandidateCondition,
        row: &Row,
        now: u64,
    ) -> bool {
        let current = self.set.pin(&row.pin.domain) == Some(&row.pin);
        let exact = row.coverage == Coverage::Complete && current;
        let declared = |p: &String| ty.properties.contains_key(p);
        if declared(&condition.property)
            && exact
            && let Some(Knowledge::Value(v)) = row.fields.get(&condition.property)
        {
            let have = format!("v{v}");
            if condition.values.iter().any(|x| format!("v{x}") == have) {
                return true;
            }
        }
        let nulls = if self.null_rule {
            search::null_properties(Some(ty), &row.fields)
        } else {
            BTreeSet::new()
        };
        for p in condition
            .used
            .iter()
            .chain(std::iter::once(&condition.property))
            .filter(|p| declared(p))
        {
            match row.fields.get(p) {
                Some(Knowledge::Value(_)) => {
                    if !exact {
                        return true;
                    }
                }
                _ => {
                    if condition.absent && !nulls.contains(p) {
                        return true;
                    }
                }
            }
        }
        row.fresh_until < now
    }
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
    /// `window` of those, the head last (R7, R8).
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
        let Some(last) = rows.last() else {
            return Err(store_failure());
        };
        if last.revision != head.revision || last.sequence != head.sequence {
            return Err(store_failure());
        }
        let schema_pin = last.schema.clone();
        let folded = ont_sql::fold(&rows);
        let keep = rows
            .len()
            .min(MAX_HISTORY_OBSERVATIONS)
            .min(self.window.max(1));
        let older = rows.len() - keep;
        let observations: Vec<SchemaObservation> = rows
            .iter()
            .zip(folded)
            .skip(older)
            .map(|(row, observation)| SchemaObservation {
                observation,
                ingested_at: row.ingested_at,
                schema_pin: row.schema.clone(),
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
        if now > ont_store::NEVER_STALE {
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
        let mut cursor = after.map(|id| id.native_key.clone()).unwrap_or_default();
        loop {
            let rows = Self::rows(snapshot, schema, ty, &cursor)?;
            let Some(last) = rows.last() else {
                return Ok(out);
            };
            cursor = last.key.clone();
            for row in rows {
                if !scopes.iter().any(|s| s.matches(&row.scope)) {
                    continue;
                }
                if let Some(c) = condition
                    && !self.candidate(ty_def, c, &row, now)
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
    fn null_rule(&self) -> bool {
        self.null_rule
    }
}
