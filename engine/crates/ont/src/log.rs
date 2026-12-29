//! `log`: the action log read over `ont-sql` (`action_log` table, both
//! `applied` and `refused` rows) and the `busy.jsonl` overflow append.
use crate::principal::GrantView;
use crate::store_types::ActionLogEntry;
use crate::{Answer, Context, Failure, Refusal};
use ont_core::Id;
use ont_core::schema::{SchemaSet, valid_name};
use ont_sql::{ActionLogQuery, DomainRead, RefusedActionsQuery, StoreBackend};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::os::unix::fs::FileExt;
use std::path::Path;

/// Rows of the table examined per call.
pub const SCAN_LIMIT: usize = 10_000;
pub const DEFAULT_LIMIT: u64 = 100;
pub const MAX_LIMIT: u64 = 1_000;
const PAGE: usize = 256;
const CONTINUATION_PREFIX: &str = "l1:";

/// Append one line to `busy.jsonl` in the SQL store directory `dir`
/// (`specs/ont/action-sql.md` R18): under an exclusive lock on
/// `busy.jsonl.lock`, no link followed, mode 0600, caller's uid, a newline
/// first after an incomplete line. Returns whether it was written.
pub(crate) fn append_busy(dir: &Path, line: &str) -> bool {
    append_at(&dir.join(BUSY_FILE), &dir.join(BUSY_LOCK), line)
}

/// The file of `store_busy` refusals in the second core's directory and its lock.
pub(crate) const BUSY_FILE: &str = "busy.jsonl";
pub(crate) const BUSY_LOCK: &str = "busy.jsonl.lock";
pub(crate) const BUSY_NEW: &str = "busy.jsonl.new";

/// `append_line` at `path` under the lock file `lock_path`.
fn append_at(path: &Path, lock_path: &Path, line: &str) -> bool {
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let flags = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC).bits() as i32;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .mode(0o600)
        .custom_flags(flags)
        .open(lock_path);
    let Ok(lock) = lock else { return false };
    if rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive).is_err() {
        return false;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .mode(0o600)
        .custom_flags(flags)
        .open(path);
    let Ok(mut file) = file else { return false };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    let caller_uid = std::fs::metadata("/proc/self")
        .map(|m| m.uid())
        .unwrap_or(u32::MAX);
    if meta.permissions().mode() & 0o777 != 0o600 || meta.uid() != caller_uid {
        return false;
    }
    let mut bytes = Vec::with_capacity(line.len() + 2);
    if meta.len() > 0 {
        let mut last = [0u8];
        if file.read_exact_at(&mut last, meta.len() - 1).is_err() {
            return false;
        }
        if last[0] != b'\n' {
            bytes.push(b'\n');
        }
    }
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    file.write_all(&bytes).is_ok()
}

/// The request of `ont log` and `ont_log`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogRequest {
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub action_type: Option<String>,
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub until: Option<String>,
    #[serde(default)]
    pub actor: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub actor_trust: Option<String>,
    #[serde(default)]
    pub parameters: Option<bool>,
    #[serde(default)]
    pub param_intent_key: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub continuation: Option<String>,
}
impl LogRequest {
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        crate::cli::parse_request(bytes)
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` as seconds; `None` when not of that form or not a
/// real time.
fn parse_utc(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    let form = b.len() == 20
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        });
    if !form {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s[r].parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let secs = n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?;
    // Days from 1970-01-01 of the proleptic Gregorian date (civil algorithm).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let total = u64::try_from(days * 86_400 + secs).ok()?;
    // The round trip rejects a day, hour or minute out of range.
    (crate::action::utc_string(total) == s).then_some(total)
}

struct Filter {
    refused: bool,
    action_type: Option<String>,
    param_intent_key: Option<String>,
    since: Option<u64>,
    until: Option<u64>,
    actor: BTreeMap<String, String>,
    actor_trust: Option<String>,
    parameters: bool,
    /// The one domain of the second core's `domain` (`read-sql.md` R20).
    domain: Option<String>,
}
impl Filter {
    fn from(req: &LogRequest) -> Result<Self, Failure> {
        let refused = match req.outcome.as_deref() {
            None | Some("applied") => false,
            Some("refused") => true,
            Some(_) => {
                return Err(
                    Refusal::input("invalid_request", "/outcome", "applied or refused").into(),
                );
            }
        };
        let time = |field: &str, value: &Option<String>| -> Result<Option<u64>, Failure> {
            match value {
                None => Ok(None),
                Some(s) => parse_utc(s).map(Some).ok_or_else(|| {
                    Refusal::input(
                        "invalid_request",
                        field,
                        "UTC time of the form 2026-11-17T00:00:00Z",
                    )
                    .into()
                }),
            }
        };
        let actor_trust = match req.actor_trust.as_deref() {
            None => None,
            Some(v @ ("uid" | "door" | "self_reported")) => Some(v.to_string()),
            Some(_) => {
                return Err(Refusal::input(
                    "invalid_request",
                    "/actor_trust",
                    "uid, door, or self_reported",
                )
                .into());
            }
        };
        Ok(Self {
            refused,
            action_type: req.action_type.clone(),
            param_intent_key: req.param_intent_key.clone(),
            since: time("/since", &req.since)?,
            until: time("/until", &req.until)?,
            actor: req.actor.clone().unwrap_or_default(),
            actor_trust,
            parameters: req.parameters.unwrap_or(false),
            domain: None,
        })
    }
    fn matches(&self, action_type: &str, submitted_at: u64, actor: &Value) -> bool {
        self.action_type.as_deref().is_none_or(|t| t == action_type)
            && self.since.is_none_or(|s| submitted_at >= s)
            && self.until.is_none_or(|u| submitted_at < u)
            && self
                .actor
                .iter()
                .all(|(k, v)| actor.get(k).and_then(Value::as_str) == Some(v.as_str()))
            && self
                .actor_trust
                .as_deref()
                .is_none_or(|t| actor.get("actor_trust").and_then(Value::as_str) == Some(t))
    }
    /// Exact JSON string equality on `parameters.intent.native_key` (MF-7).
    fn matches_parameters(&self, parameters: &Value) -> bool {
        self.param_intent_key.as_deref().is_none_or(|key| {
            parameters
                .get("intent")
                .and_then(|v| v.get("native_key"))
                .and_then(Value::as_str)
                == Some(key)
        })
    }
}

/// Whether the installed schema defines the action type in its domain.
fn defines(set: &SchemaSet, domain: &str, action_type: &str) -> bool {
    set.schema(domain)
        .is_some_and(|s| s.action_types.contains_key(action_type))
}

/// The admission of one row (`specs/ont/log.md` "Reading the action log").
fn admits(
    set: &SchemaSet,
    view: &GrantView,
    domain: &str,
    action_type: &str,
    edits: &[Value],
) -> bool {
    if defines(set, domain, action_type)
        && !view
            .entries
            .iter()
            .any(|e| e.domain == domain && e.actions.contains(action_type))
    {
        return false;
    }
    edits.iter().all(|edit| {
        let Some(ty) = edit["id"]["object_type"].as_str() else {
            return false;
        };
        set.schema_of(ty).is_some_and(|schema| {
            view.entries
                .iter()
                .any(|e| e.domain == schema.domain && e.read.contains(ty))
        })
    })
}

fn encode_continuation(refused: bool, position: u64) -> String {
    format!(
        "{CONTINUATION_PREFIX}{}{position}",
        if refused { 'r' } else { 'a' }
    )
}
fn decode_continuation(token: &str, refused: bool) -> Result<u64, Failure> {
    let digits = token
        .strip_prefix(CONTINUATION_PREFIX)
        .and_then(|t| t.strip_prefix(if refused { 'r' } else { 'a' }));
    digits
        .filter(|d| !d.is_empty() && d.len() <= 19 && d.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|d| d.parse::<u64>().ok())
        .filter(|p| refused || i64::try_from(*p).is_ok())
        .ok_or_else(|| {
            Refusal::input(
                "invalid_continuation",
                "/continuation",
                "the continuation of a previous log answer with the same outcome",
            )
            .into()
        })
}

/// Whether `applying` (strictly `GrantView::for_role`, never `for_read`) holds
/// full log visibility for `domain` (`specs/ont/log.md` R35): 100% of domain
/// actions, 100% of domain object-read types plus any cross-domain edit target
/// types referenced by action rules in `domain`, and 100% of functions when
/// `domain` is role-checked.
pub(crate) fn has_full_domain_log_visibility(
    set: &SchemaSet,
    applying: &GrantView,
    function_grants: &BTreeMap<String, BTreeSet<String>>,
    domain: &str,
) -> bool {
    let Some(schema) = set.schema(domain) else {
        return false;
    };
    let granted_actions = applying.action_types(domain);
    if !schema
        .action_types
        .keys()
        .all(|a| granted_actions.contains(a))
    {
        return false;
    }
    let granted_reads = applying.read_types(domain);
    if !schema
        .object_types
        .keys()
        .all(|ty| granted_reads.contains(ty))
    {
        return false;
    }
    for action in schema.action_types.values() {
        for rule in &action.rules {
            let edited = [
                rule.create_object.as_deref(),
                rule.modify_object.as_deref(),
                rule.create_or_modify_object.as_deref(),
                rule.delete_object.as_deref(),
                rule.set_reference.as_ref().map(|r| r.object_type.as_str()),
                rule.clear_reference
                    .as_ref()
                    .map(|r| r.object_type.as_str()),
            ];
            for ty in edited.into_iter().flatten() {
                let readable = set.schema_of(ty).is_some_and(|target_schema| {
                    applying.read_types(&target_schema.domain).contains(ty)
                });
                if !readable {
                    return false;
                }
            }
        }
    }
    if let Some(granted_fns) = function_grants.get(domain)
        && !schema.functions.keys().all(|f| granted_fns.contains(f))
    {
        return false;
    }
    true
}

/// What one call collected.
#[derive(Default)]
struct Page {
    rows: Vec<Value>,
    continuation: Option<String>,
    withheld: u64,
    skipped: u64,
    scan_limited: bool,
    /// `None` when `head_seq` was not requested; `Some(Some(seq))` when
    /// requested and fully visible; `Some(None)` when requested and withheld.
    head_seq: Option<Option<u64>>,
}

fn answer(set: &SchemaSet, revision: u64, page: Page) -> Answer {
    let mut result = json!({
        "rows":page.rows,
        "continuation":page.continuation,
        "withheld":page.withheld,
        "skipped":page.skipped,
        "scan_limited":page.scan_limited
    });
    if let Some(head_seq) = page.head_seq {
        result["head_seq"] = match head_seq {
            Some(seq) => json!(seq),
            None => Value::Null,
        };
    }
    Answer::Enveloped {
        pins: set.pins().clone(),
        revision,
        result,
    }
}

/// `ont log`: applied and refused rows from the SQL store directory `ctx.store`.
pub fn log(ctx: &Context, req: &LogRequest) -> Result<Answer, Failure> {
    read_log_sql(ctx, req, &LogAdditions::default(), &ctx.store, || {
        crate::sql::open_read_only(&ctx.store)
    })
}

/// The request's `limit`, checked as `search` checks it.
fn limit_of(req: &LogRequest) -> Result<usize, Failure> {
    Ok(match req.limit {
        None => DEFAULT_LIMIT,
        Some(0) => {
            return Err(
                Refusal::input("invalid_request", "/limit", "integer from 1 to 1000").into(),
            );
        }
        Some(n) if n > MAX_LIMIT => {
            return Err(
                Refusal::input("limit_too_large", "/limit", "integer from 1 to 1000").into(),
            );
        }
        Some(n) => n,
    } as usize)
}

fn applied_row(e: &ActionLogEntry, parameters: bool) -> Value {
    let mut row = json!({
        "action_type":e.action_type,"domain":e.domain,"actor":e.actor,
        "submitted_at":crate::action::utc_string(e.submitted_at),"outcome":e.outcome,
        "action_id":e.action_id,"edits":e.edits
    });
    if parameters {
        row["parameters"] = e.parameters.clone();
    }
    row
}

/// What the second core adds to a log request (`specs/ont/read-sql.md` R17).
#[derive(Debug, Clone, Default)]
pub(crate) struct LogAdditions {
    /// Only the applied rows with an edit of this object (R18).
    pub(crate) object: Option<Id>,
    pub(crate) action_id: Option<String>,
    /// Only the rows of this readable domain (R18, R20).
    pub(crate) domain: Option<String>,
    /// Each applied row with its logged `basis` (R21).
    pub(crate) basis: bool,
    /// Include `head_seq` (the highest applied `seq` across queried domains)
    /// when the caller holds full domain log visibility (`log.md` R35).
    pub(crate) head_seq: bool,
}

/// The applied rows to read: below `seq`, and with `after` the rows of
/// `seq` itself in a domain after that one (R19).
struct SqlPosition {
    seq: i64,
    after: Option<String>,
}

fn invalid_continuation() -> Failure {
    Refusal::input(
        "invalid_continuation",
        "/continuation",
        "the continuation of a previous log answer with the same outcome",
    )
    .into()
}

/// `l1:a<S>` / `l1:a<S>:<D>` for applied rows, `l1:r<S>` / `l1:r<S>:<D>` for
/// refused rows (R19).
fn decode_sql_continuation(token: &str, refused: bool) -> Result<SqlPosition, Failure> {
    let tag = if refused { 'r' } else { 'a' };
    let (head, after) = match token
        .strip_prefix(CONTINUATION_PREFIX)
        .and_then(|t| t.strip_prefix(tag))
        .and_then(|t| t.split_once(':'))
    {
        Some((digits, domain)) => {
            if !valid_name(domain) {
                return Err(invalid_continuation());
            }
            (
                format!("{CONTINUATION_PREFIX}{tag}{digits}"),
                Some(domain.to_string()),
            )
        }
        None => (token.to_string(), None),
    };
    let seq = decode_continuation(&head, refused)?;
    Ok(SqlPosition {
        seq: i64::try_from(seq).map_err(|_| invalid_continuation())?,
        after,
    })
}

/// `ont [--sql-store DIR] log` (`specs/ont/read-sql.md` R17 to R21, R33): the
/// request is checked before `open`; applied and refused rows both come from
/// one snapshot of each domain file's `action_log` table.
pub(crate) fn read_log_sql(
    ctx: &Context,
    req: &LogRequest,
    additions: &LogAdditions,
    dir: &Path,
    open: impl FnOnce() -> Result<crate::backend::Store, Failure>,
) -> Result<Answer, Failure> {
    read_log_sql_bounded(ctx, req, additions, dir, open, SCAN_LIMIT)
}

/// Pre-open validation of a SQL `log` request (shared by `ont log` and
/// `ont read`).
pub(crate) struct PreparedLog {
    limit: usize,
    filter: Filter,
    position: Option<SqlPosition>,
}

pub(crate) fn prepare_log_sql(
    req: &LogRequest,
    additions: &LogAdditions,
) -> Result<PreparedLog, Failure> {
    let limit = limit_of(req)?;
    let filter = Filter::from(req)?;
    let position = req
        .continuation
        .as_deref()
        .map(|t| decode_sql_continuation(t, filter.refused))
        .transpose()?;
    if filter.refused {
        let given = [
            ("/object", additions.object.is_some()),
            ("/basis", additions.basis),
            ("/head_seq", additions.head_seq),
        ];
        if let Some((field, _)) = given.iter().find(|(_, given)| *given) {
            return Err(
                Refusal::input("invalid_request", field, "filters applied rows only").into(),
            );
        }
        // The refused rows of one action id are one page (R33).
        if additions.action_id.is_some() && position.is_some() {
            return Err(invalid_continuation());
        }
    }
    Ok(PreparedLog {
        limit,
        filter,
        position,
    })
}

/// Shared `log` over already-validated request and opened domain snapshots
/// (called by `ont read` after binding the role in the same order as
/// `ont log`).
pub(crate) fn read_log_in_prepared(
    prepared: PreparedLog,
    additions: &LogAdditions,
    set: &SchemaSet,
    role: Option<&str>,
    snapshots: &[(&str, &dyn DomainRead)],
) -> Result<Answer, Failure> {
    read_log_in_bounded(prepared, additions, set, role, snapshots, SCAN_LIMIT)
}

fn read_log_in_bounded(
    prepared: PreparedLog,
    additions: &LogAdditions,
    set: &SchemaSet,
    role: Option<&str>,
    snapshots: &[(&str, &dyn DomainRead)],
    scan_limit: usize,
) -> Result<Answer, Failure> {
    let PreparedLog {
        limit,
        mut filter,
        position,
    } = prepared;
    let principal = crate::principal::Principal::bind_read(set, role)?;
    // The functions the applying grants list in each role-checked domain
    // (R33): a row naming another is withheld.
    let applying = GrantView::for_role(set, role)?;
    let function_grants: BTreeMap<String, BTreeSet<String>> = set
        .pins()
        .keys()
        .filter_map(|d| set.schema(d))
        .filter(|s| crate::principal::role_checked(s))
        .map(|s| (s.domain.clone(), applying.functions(&s.domain)))
        .collect();
    if let Some(domain) = &additions.domain
        && !principal.view().domains().contains(domain)
    {
        return Err(Refusal::input(
            "unknown_domain",
            "/domain",
            "a readable domain listed by describe",
        )
        .into());
    }
    filter.domain = additions.domain.clone();
    if filter.refused
        && let Some(action_id) = &additions.action_id
    {
        let page = read_refused_by_id(snapshots, &filter, set, principal.view(), action_id, limit)?;
        return Ok(answer(set, principal.revision()?, page));
    }
    if filter.refused {
        let mut streams = Vec::with_capacity(snapshots.len());
        for &(domain, snapshot) in snapshots {
            let (bound, inclusive) = match &position {
                None => (i64::MAX, false),
                Some(p) => (p.seq, p.after.as_deref().is_some_and(|d| domain > d)),
            };
            streams.push(RefusedStream {
                domain,
                snapshot,
                bound,
                inclusive,
                buffer: VecDeque::new(),
                done: false,
            });
        }
        let page = read_refused_sql(
            &mut streams,
            &filter,
            set,
            principal.view(),
            limit,
            scan_limit,
        )?;
        return Ok(answer(set, principal.revision()?, page));
    }
    let mut streams = Vec::with_capacity(snapshots.len());
    for &(domain, snapshot) in snapshots {
        let searched = additions.object.as_ref().is_none_or(|id| {
            set.schema(domain)
                .is_some_and(|s| s.namespace == id.namespace)
        });
        let (bound, inclusive) = match &position {
            None => (i64::MAX, false),
            Some(p) => (p.seq, p.after.as_deref().is_some_and(|d| domain > d)),
        };
        streams.push(Stream {
            domain,
            snapshot,
            bound,
            inclusive,
            buffer: VecDeque::new(),
            done: !searched,
        });
    }
    let head_seq = if additions.head_seq {
        let full_visibility = !streams.is_empty()
            && streams.iter().all(|s| {
                has_full_domain_log_visibility(set, &applying, &function_grants, s.domain)
            });
        if full_visibility {
            let mut max_seq = 0u64;
            for stream in &streams {
                if let Some(seq) = stream
                    .snapshot
                    .last_applied_seq()
                    .map_err(crate::sql::sql_err)?
                {
                    max_seq = max_seq.max(seq);
                }
            }
            Some(Some(max_seq))
        } else {
            Some(None)
        }
    } else {
        None
    };
    let mut page = read_applied_sql(
        &mut streams,
        &filter,
        additions,
        (set, principal.view(), &function_grants),
        limit,
        scan_limit,
    )?;
    page.head_seq = head_seq;
    Ok(answer(set, principal.revision()?, page))
}

fn read_log_sql_bounded(
    ctx: &Context,
    req: &LogRequest,
    additions: &LogAdditions,
    dir: &Path,
    open: impl FnOnce() -> Result<crate::backend::Store, Failure>,
    scan_limit: usize,
) -> Result<Answer, Failure> {
    let prepared = prepare_log_sql(req, additions)?;
    let store = open()?;
    let set = store.schema_set();
    // The read's binding (`read-sql.md` R35): the one domain asked, when
    // installed, else every one.
    let role = crate::sql::read_role(
        ctx,
        dir,
        &crate::sql::domain_schemas(set, additions.domain.as_deref()),
    )?;
    // Validate domain readability before opening snapshots.
    if let Some(domain) = &additions.domain {
        let principal = crate::principal::Principal::bind_read(set, role.as_deref())?;
        if !principal.view().domains().contains(domain) {
            return Err(Refusal::input(
                "unknown_domain",
                "/domain",
                "a readable domain listed by describe",
            )
            .into());
        }
    }
    let domains: Vec<&str> = match &additions.domain {
        Some(d) => vec![d.as_str()],
        None => store.domains(),
    };
    // Every snapshot is taken before the first row is read (R18).
    let mut owned = Vec::with_capacity(domains.len());
    for domain in domains {
        let snapshot = store.snapshot(domain).map_err(crate::sql::sql_err)?;
        owned.push((domain, snapshot));
    }
    let refs: Vec<(&str, &dyn DomainRead)> = owned
        .iter()
        .map(|(d, s)| (*d, s as &dyn DomainRead))
        .collect();
    read_log_in_bounded(prepared, additions, set, role.as_deref(), &refs, scan_limit)
}

/// One refused `action_log` row read from an `ont-sql` domain file.
struct RefusedEntry {
    action_type: String,
    domain: String,
    actor: Value,
    submitted_at: u64,
    parameters: Value,
    code: String,
    failed: Option<Value>,
    field: Option<String>,
    parameter: Option<String>,
    request_id: Option<String>,
}

/// The refused rows of one domain file, newest first.
struct RefusedStream<'a> {
    domain: &'a str,
    snapshot: &'a dyn DomainRead,
    bound: i64,
    inclusive: bool,
    buffer: VecDeque<(i64, RefusedEntry)>,
    done: bool,
}

impl RefusedStream<'_> {
    fn fill(&mut self, filter: &Filter, want: usize) -> Result<(), Failure> {
        if self.done || !self.buffer.is_empty() {
            return Ok(());
        }
        let query = RefusedActionsQuery {
            before_seq: Some(self.bound),
            inclusive: self.inclusive,
            require_request_id: false,
            action_type: filter.action_type.clone(),
            param_intent_key: filter.param_intent_key.clone(),
            since: filter.since,
            until: filter.until,
        };
        let rows = self
            .snapshot
            .refused_actions_page(&query, want)
            .map_err(crate::sql::sql_err)?;
        let failure = || Failure::Internal(crate::internal!("store_failure"));
        for row in rows {
            let code = row.code.ok_or_else(failure)?;
            let field = row
                .basis
                .get("field")
                .and_then(Value::as_str)
                .map(str::to_string);
            let parameter = row
                .basis
                .get("parameter")
                .and_then(Value::as_str)
                .map(str::to_string);
            self.buffer.push_back((
                row.seq,
                RefusedEntry {
                    action_type: row.action_type,
                    domain: row.domain,
                    actor: row.actor,
                    submitted_at: row.submitted_at,
                    parameters: row.parameters,
                    code,
                    failed: row.failed,
                    field,
                    parameter,
                    request_id: row.request_id,
                },
            ));
        }
        match self.buffer.back() {
            Some((seq, _)) => {
                self.bound = *seq;
                self.inclusive = false;
            }
            None => self.done = true,
        }
        Ok(())
    }
}

fn next_refused_stream(
    streams: &mut [RefusedStream<'_>],
    filter: &Filter,
    want: usize,
) -> Result<Option<usize>, Failure> {
    let mut best: Option<(usize, i64)> = None;
    for (i, stream) in streams.iter_mut().enumerate() {
        stream.fill(filter, want)?;
        if let Some((seq, _)) = stream.buffer.front()
            && best.is_none_or(|(_, b)| *seq > b)
        {
            best = Some((i, *seq));
        }
    }
    Ok(best.map(|(i, _)| i))
}

fn refused_sql_row(entry: &RefusedEntry, parameters: bool) -> Value {
    let mut row = Map::new();
    row.insert("action_type".into(), json!(entry.action_type));
    row.insert("domain".into(), json!(entry.domain));
    row.insert("actor".into(), entry.actor.clone());
    row.insert(
        "submitted_at".into(),
        json!(crate::action::utc_string(entry.submitted_at)),
    );
    row.insert("outcome".into(), json!("refused"));
    row.insert("code".into(), json!(entry.code));
    if let Some(failed) = &entry.failed {
        row.insert("failed".into(), failed.clone());
    }
    if let Some(field) = &entry.field {
        row.insert("field".into(), json!(field));
    }
    if let Some(parameter) = &entry.parameter {
        row.insert("parameter".into(), json!(parameter));
    }
    if let Some(request_id) = &entry.request_id {
        row.insert("request_id".into(), json!(request_id));
    }
    if parameters {
        row.insert("parameters".into(), entry.parameters.clone());
    }
    Value::Object(row)
}

fn read_refused_sql(
    streams: &mut [RefusedStream<'_>],
    filter: &Filter,
    set: &SchemaSet,
    view: &GrantView,
    limit: usize,
    scan_limit: usize,
) -> Result<Page, Failure> {
    let mut page = Page::default();
    let mut last: Option<(i64, String)> = None;
    let mut examined = 0usize;
    loop {
        if page.rows.len() == limit || examined == scan_limit {
            let next = next_refused_stream(streams, filter, 1)?
                .and_then(|i| streams.get(i))
                .and_then(|s| s.buffer.front().map(|(seq, _)| *seq));
            if let (Some(next), Some((seq, domain))) = (next, &last) {
                let token = encode_continuation(true, *seq as u64);
                page.continuation = Some(if next < *seq {
                    token
                } else {
                    format!("{token}:{domain}")
                });
                page.scan_limited = page.rows.len() < limit;
            }
            return Ok(page);
        }
        let want = PAGE.min(scan_limit - examined);
        let Some(i) = next_refused_stream(streams, filter, want)? else {
            return Ok(page);
        };
        let Some(stream) = streams.get_mut(i) else {
            return Ok(page);
        };
        let Some((seq, entry)) = stream.buffer.pop_front() else {
            return Ok(page);
        };
        examined += 1;
        last = Some((seq, stream.domain.to_string()));
        if !filter.matches(&entry.action_type, entry.submitted_at, &entry.actor)
            || !filter.matches_parameters(&entry.parameters)
            || filter.domain.as_ref().is_some_and(|d| *d != entry.domain)
        {
            continue;
        }
        if !admits(set, view, &entry.domain, &entry.action_type, &[]) {
            page.withheld += 1;
            continue;
        }
        let mut row = refused_sql_row(&entry, filter.parameters);
        if !defines(set, &entry.domain, &entry.action_type)
            && let Some(row) = row.as_object_mut()
        {
            row.remove("parameters");
            row.insert("parameters_withheld".into(), json!(true));
        }
        page.rows.push(row);
    }
}

/// The applied rows of one domain file, newest first.
struct Stream<'a> {
    domain: &'a str,
    snapshot: &'a dyn DomainRead,
    /// The rows still to read have a `seq` below this, or equal to it when
    /// `inclusive`.
    bound: i64,
    inclusive: bool,
    /// The rows read: `seq`, the entry and the row's logged `functions`
    /// (`read-sql.md` R34).
    buffer: VecDeque<(i64, ActionLogEntry, Value)>,
    done: bool,
}

impl Stream<'_> {
    /// Fill an empty buffer with up to `want` rows of the SQL selection (R18).
    fn fill(
        &mut self,
        filter: &Filter,
        additions: &LogAdditions,
        want: usize,
    ) -> Result<(), Failure> {
        if self.done || !self.buffer.is_empty() {
            return Ok(());
        }
        let query = ActionLogQuery {
            before_seq: Some(self.bound),
            inclusive: self.inclusive,
            action_id: additions.action_id.clone(),
            object: additions
                .object
                .as_ref()
                .map(|id| (id.object_type.clone(), id.native_key.clone())),
            action_type: filter.action_type.clone(),
            outcome: Some("applied".to_string()),
            param_intent_key: filter.param_intent_key.clone(),
            since: filter.since,
            until: filter.until,
        };
        let rows = self
            .snapshot
            .action_log_page(&query, want)
            .map_err(crate::sql::sql_err)?;
        for row in rows {
            self.buffer.push_back((
                row.seq,
                ActionLogEntry {
                    action_id: row.action_id,
                    action_type: row.action_type,
                    domain: row.domain,
                    schema_domain: row.schema_domain,
                    schema_version: row.schema_version,
                    actor: row.actor,
                    submitted_at: row.submitted_at,
                    parameters: row.parameters,
                    basis: row.basis,
                    edits: row.edits,
                    outcome: row.outcome,
                },
                row.functions,
            ));
        }
        match self.buffer.back() {
            Some((seq, _, _)) => {
                self.bound = *seq;
                self.inclusive = false;
            }
            None => self.done = true,
        }
        Ok(())
    }
}

/// The stream whose next row comes first: the greatest `seq`, and for
/// equal `seq` the first domain by name (R19); `None` when every stream is
/// read to its end.
fn next_stream(
    streams: &mut [Stream<'_>],
    filter: &Filter,
    additions: &LogAdditions,
    want: usize,
) -> Result<Option<usize>, Failure> {
    let mut best: Option<(usize, i64)> = None;
    for (i, stream) in streams.iter_mut().enumerate() {
        stream.fill(filter, additions, want)?;
        if let Some((seq, _, _)) = stream.buffer.front()
            && best.is_none_or(|(_, b)| *seq > b)
        {
            best = Some((i, *seq));
        }
    }
    Ok(best.map(|(i, _)| i))
}

/// The applied rows of the streams, merged (R19), admitted by `view` and,
/// in a role-checked domain, by the functions `function_grants` lists for
/// it (`log.md` R33).
#[allow(clippy::type_complexity)]
fn read_applied_sql(
    streams: &mut [Stream<'_>],
    filter: &Filter,
    additions: &LogAdditions,
    (set, view, function_grants): (&SchemaSet, &GrantView, &BTreeMap<String, BTreeSet<String>>),
    limit: usize,
    scan_limit: usize,
) -> Result<Page, Failure> {
    let mut page = Page::default();
    let mut last: Option<(i64, String)> = None;
    let mut examined = 0usize;
    loop {
        if page.rows.len() == limit || examined == scan_limit {
            let next = next_stream(streams, filter, additions, 1)?
                .and_then(|i| streams.get(i))
                .and_then(|s| s.buffer.front().map(|(seq, _, _)| *seq));
            if let (Some(next), Some((seq, domain))) = (next, &last) {
                let token = encode_continuation(false, *seq as u64);
                page.continuation = Some(if next < *seq {
                    token
                } else {
                    format!("{token}:{domain}")
                });
                page.scan_limited = page.rows.len() < limit;
            }
            return Ok(page);
        }
        let want = PAGE.min(scan_limit - examined);
        let Some(i) = next_stream(streams, filter, additions, want)? else {
            return Ok(page);
        };
        let Some(stream) = streams.get_mut(i) else {
            return Ok(page);
        };
        let Some((seq, entry, functions)) = stream.buffer.pop_front() else {
            return Ok(page);
        };
        examined += 1;
        last = Some((seq, stream.domain.to_string()));
        if !filter.matches(&entry.action_type, entry.submitted_at, &entry.actor)
            || !filter.matches_parameters(&entry.parameters)
        {
            continue;
        }
        let edits = entry.edits.as_array().map(Vec::as_slice);
        if !edits.is_some_and(|edits| admits(set, view, &entry.domain, &entry.action_type, edits))
            || !functions_admitted(function_grants, &entry.domain, &functions)
        {
            page.withheld += 1;
            continue;
        }
        let mut row = applied_row(&entry, filter.parameters);
        if additions.basis {
            row["basis"] = entry.basis.clone();
        }
        // The function runs of the action, when it logged any (R34).
        if functions.as_array().is_some_and(|f| !f.is_empty()) {
            row["functions"] = functions;
        }
        page.rows.push(row);
    }
}

/// Whether every function a row's logged `functions` names (each entry's
/// `function`, `action-sql.md` R24) is listed by a grant that applies in
/// the row's domain, when that domain is role-checked (`log.md` R33).
fn functions_admitted(
    function_grants: &BTreeMap<String, BTreeSet<String>>,
    domain: &str,
    functions: &Value,
) -> bool {
    let Some(granted) = function_grants.get(domain) else {
        return true;
    };
    functions.as_array().is_none_or(|entries| {
        entries.iter().all(|entry| {
            entry["function"]
                .as_str()
                .is_some_and(|name| granted.contains(name))
        })
    })
}

/// The refused `action_log` rows of the domain files whose action id, derived
/// as `action.md` R9 from the row's actor and `request_id`, is `action_id`
/// (`read-sql.md` R33): every snapshot taken before the first row, at most
/// `SCAN_LIMIT` rows a file, newest first and then by domain name.
fn read_refused_by_id<'a>(
    snapshots: &[(&'a str, &'a dyn DomainRead)],
    filter: &Filter,
    set: &SchemaSet,
    view: &GrantView,
    action_id: &str,
    limit: usize,
) -> Result<Page, Failure> {
    let failure = || Failure::Internal(crate::internal!("store_failure"));
    let mut page = Page::default();
    let mut found: Vec<(i64, &str, Vec<u8>)> = Vec::new();
    let query = RefusedActionsQuery {
        before_seq: None,
        inclusive: false,
        require_request_id: true,
        action_type: filter.action_type.clone(),
        param_intent_key: filter.param_intent_key.clone(),
        since: filter.since,
        until: filter.until,
    };
    for &(domain, snapshot) in snapshots {
        let rows = snapshot
            .refused_actions_page(&query, SCAN_LIMIT)
            .map_err(crate::sql::sql_err)?;
        let read = rows.len();
        for row in rows {
            if !filter.matches_parameters(&row.parameters) {
                continue;
            }
            let Some(request_id) = row.request_id else {
                continue;
            };
            let Some(client) = row.actor.get("client").and_then(Value::as_str) else {
                continue;
            };
            let agent = row.actor.get("agent").and_then(Value::as_str);
            if crate::action::request_action_id(client, agent, &request_id) != action_id {
                continue;
            }
            // The row as the refusal line of `action.md` R93, plus `field` and
            // `parameter` kept in `action_log.basis` (`read-sql.md` R33).
            let mut line = Map::new();
            line.insert("action_type".into(), json!(row.action_type));
            line.insert("actor".into(), row.actor);
            if let Some(code) = row.code {
                line.insert("code".into(), json!(code));
            }
            line.insert("domain".into(), json!(domain));
            if let Some(failed) = row.failed {
                line.insert("failed".into(), failed);
            }
            if let Some(field) = row.basis.get("field").and_then(Value::as_str) {
                line.insert("field".into(), json!(field));
            }
            if let Some(parameter) = row.basis.get("parameter").and_then(Value::as_str) {
                line.insert("parameter".into(), json!(parameter));
            }
            line.insert("outcome".into(), json!("refused"));
            line.insert("parameters".into(), row.parameters);
            line.insert("request_id".into(), json!(request_id));
            line.insert("schema_version".into(), json!(row.schema_version));
            line.insert("submitted_at".into(), json!(row.submitted_at));
            let bytes = serde_json::to_vec(&Value::Object(line)).map_err(|_| failure())?;
            found.push((row.seq, domain, bytes));
        }
        if read >= SCAN_LIMIT {
            page.scan_limited = true;
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    for (_, _, line) in found {
        let Some((action_type, domain, submitted_at, actor, row)) = refused_row(&line, filter)
        else {
            page.skipped += 1;
            continue;
        };
        if !filter.matches(&action_type, submitted_at, &actor)
            || filter.domain.as_ref().is_some_and(|d| *d != domain)
        {
            continue;
        }
        if !admits(set, view, &domain, &action_type, &[]) {
            page.withheld += 1;
            continue;
        }
        if page.rows.len() == limit {
            page.scan_limited = true;
            break;
        }
        let mut row = row;
        if !defines(set, &domain, &action_type)
            && let Some(row) = row.as_object_mut()
        {
            row.remove("parameters");
            row.insert("parameters_withheld".into(), json!(true));
        }
        page.rows.push(row);
    }
    Ok(page)
}

fn refused_row(line: &[u8], filter: &Filter) -> Option<(String, String, u64, Value, Value)> {
    let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(line) else {
        return None;
    };
    let text = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_string);
    let (action_type, domain, code) = (text("action_type")?, text("domain")?, text("code")?);
    let submitted_at = m.get("submitted_at").and_then(Value::as_u64)?;
    let actor = m.get("actor").filter(|a| a.is_object())?.clone();
    if m.get("outcome").and_then(Value::as_str) != Some("refused") {
        return None;
    }
    let mut row = Map::new();
    row.insert("action_type".into(), json!(action_type));
    row.insert("domain".into(), json!(domain));
    row.insert("actor".into(), actor.clone());
    row.insert(
        "submitted_at".into(),
        json!(crate::action::utc_string(submitted_at)),
    );
    row.insert("outcome".into(), json!("refused"));
    row.insert("code".into(), json!(code));
    for key in ["failed", "field", "parameter", "request_id"] {
        if let Some(v) = m.get(key) {
            row.insert(key.into(), v.clone());
        }
    }
    if filter.parameters {
        row.insert(
            "parameters".into(),
            m.get("parameters").cloned().unwrap_or(Value::Null),
        );
    }
    Some((action_type, domain, submitted_at, actor, Value::Object(row)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_times_parse_only_in_their_one_form() {
        assert_eq!(parse_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_utc("2026-11-17T00:00:00Z"), Some(1_794_873_600));
        assert_eq!(parse_utc("2024-02-29T23:59:59Z"), Some(1_709_251_199));
        for bad in [
            "2026-02-30T00:00:00Z",
            "2026-11-17T24:00:00Z",
            "2026-11-17 00:00:00Z",
            "2026-11-17T00:00:00",
            "1969-12-31T23:59:59Z",
            "+026-11-17T00:00:00Z",
        ] {
            assert_eq!(parse_utc(bad), None, "{bad}");
        }
        assert_eq!(
            crate::action::utc_string(1_794_873_600),
            "2026-11-17T00:00:00Z"
        );
    }

    // The table scan stops at its bound (`specs/ont/log.md` "Reading the action log").
    #[test]
    fn the_table_scan_stops_at_its_bound() {
        // spec: specs/ont/log.md#R8
        // spec: specs/ont/log.md#R9
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ont-log-unit-{}-{nonce}", std::process::id()));
        let store = dir.join("sql");
        std::fs::create_dir_all(&store).unwrap();
        let schema = dir.join("schema.json");
        std::fs::write(
            &schema,
            include_bytes!("../tests/fixtures/action-work.json"),
        )
        .unwrap();
        let s = store.display().to_string();
        let run = |args: &[&str], stdin: &str| {
            let mut all = vec!["--store", &s, "--now", "1000"];
            all.extend_from_slice(args);
            let all: Vec<String> = all.iter().map(|a| a.to_string()).collect();
            crate::run(&all, stdin.as_bytes(), 0, 0)
        };
        assert_eq!(
            run(&["schema", "install", schema.to_str().unwrap()], "").code,
            0
        );
        for n in 0..5 {
            let request = format!(
                r#"{{"action_type":"create_tag","parameters":{{"label":"t{n}"}},"request_id":"t{n}"}}"#
            );
            assert_eq!(run(&["action", "apply"], &request).code, 0);
        }
        let ctx = Context::new(store.clone(), 1000);
        let result = |req: &LogRequest| match read_log_sql_bounded(
            &ctx,
            req,
            &LogAdditions::default(),
            &store,
            || crate::sql::open(&store),
            2,
        ) {
            Ok(Answer::Enveloped { result, .. }) => result,
            _ => panic!("log failed"),
        };
        // Pushed `action_type` filters in SQL and returns 0 rows without hitting scan_limit.
        let pushed_empty = result(&LogRequest {
            action_type: Some("none".into()),
            ..LogRequest::default()
        });
        assert_eq!(pushed_empty["rows"], json!([]));
        assert_eq!(pushed_empty["scan_limited"], false);
        assert_eq!(pushed_empty["continuation"], Value::Null);
        // Unpushed `actor` filter hits the scan bound on the SQL-selected rows.
        let mut req = LogRequest {
            actor: Some(BTreeMap::from([("role".into(), "nobody".into())])),
            ..LogRequest::default()
        };
        let mut calls = Vec::new();
        loop {
            let r = result(&req);
            assert_eq!(r["rows"], json!([]));
            calls.push((r["scan_limited"].clone(), r["continuation"].clone()));
            match r["continuation"].as_str() {
                Some(c) => req.continuation = Some(c.to_string()),
                None => break,
            }
        }
        assert_eq!(
            calls,
            [
                (json!(true), json!("l1:a4")),
                (json!(true), json!("l1:a2")),
                (json!(false), Value::Null)
            ]
        );
        let r = result(&LogRequest {
            limit: Some(2),
            ..LogRequest::default()
        });
        assert_eq!(r["rows"].as_array().map(Vec::len), Some(2));
        assert_eq!(r["scan_limited"], false);
        assert_eq!(r["continuation"], "l1:a4");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn continuations_name_their_outcome() {
        // spec: specs/ont/log.md#R12
        assert_eq!(
            decode_continuation(&encode_continuation(true, 42), true).ok(),
            Some(42)
        );
        assert_eq!(
            decode_continuation(&encode_continuation(false, 7), false).ok(),
            Some(7)
        );
        for (token, refused) in [
            ("l1:a7", true),
            ("l1:r7", false),
            ("l1:a", false),
            ("l1:a-1", false),
            ("l1:a9223372036854775808", false),
            ("c1:61", false),
        ] {
            assert!(decode_continuation(token, refused).is_err(), "{token}");
        }
    }
}
