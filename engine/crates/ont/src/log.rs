//! `log`: the action log read, and the refusal records of `apply`.
//!
//! Applied rows come from the store's `action_log` table; refused rows from
//! `refusals.jsonl` beside the store, which `crate::action::apply_action`
//! appends to (`specs/ont/action.md` "Refusal records" and `specs/ont/log.md` "Reading the action log").
use crate::principal::GrantView;
use crate::refusal::{io, open_store, st};
use crate::{Answer, Context, Failure, Refusal};
use ont_core::Id;
use ont_core::schema::{SchemaSet, valid_name};
use ont_store::schema_mode::{ActionLogEntry, SchemaRead};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

/// Rows of the table, or lines of the file, examined per call.
pub const SCAN_LIMIT: usize = 10_000;
pub const DEFAULT_LIMIT: u64 = 100;
pub const MAX_LIMIT: u64 = 1_000;
/// A refusal line longer than this is skipped without being held.
const MAX_LINE: u64 = 1_048_576;
const CHUNK: u64 = 65_536;
const PAGE: usize = 256;
const CONTINUATION_PREFIX: &str = "l1:";

/// The file `name` beside the store: the store's directory, or the current
/// directory when the store path has none.
fn beside(store: &Path, name: &str) -> PathBuf {
    match store.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(name),
        _ => PathBuf::from(name),
    }
}

/// The file of refusal records beside the store.
pub fn refusals_path(store: &Path) -> PathBuf {
    beside(store, "refusals.jsonl")
}

/// Append one line to `refusals.jsonl` under an exclusive lock on
/// `refusals.jsonl.lock`. Returns whether it was written; a failure is
/// silent, so the refusal's answer never changes.
pub(crate) fn append_refusal(store: &Path, line: &str) -> bool {
    append_line(store, "refusals.jsonl", line)
}

/// Append one line to the file `name` beside the store under an exclusive
/// lock on `<name>.lock`: both opened without following a link and created
/// 0600; nothing is written to a file of another mode or owner. An
/// incomplete last line gets its newline first. Returns whether it was
/// written; every failure is silent.
fn append_line(store: &Path, name: &str, line: &str) -> bool {
    append_at(
        &beside(store, name),
        &beside(store, &format!("{name}.lock")),
        line,
    )
}

/// Append one line to `busy.jsonl` in the second core's directory `dir`
/// (`specs/ont/action-sql.md` R18), with the rules of `append_line`: the
/// lock `busy.jsonl.lock`, no link followed, 0600, the caller's uid, a
/// newline first after an incomplete line. Returns whether it was written.
pub(crate) fn append_busy(dir: &Path, line: &str) -> bool {
    append_at(&dir.join(BUSY_FILE), &dir.join(BUSY_LOCK), line)
}

/// The file of `store_busy` refusals in the second core's directory and its lock.
pub(crate) const BUSY_FILE: &str = "busy.jsonl";
pub(crate) const BUSY_LOCK: &str = "busy.jsonl.lock";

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

/// The capture switch beside the store (`specs/ont/log.md` "Capture").
const CAPTURE_SWITCH: &str = "capture.on";
/// The capture file beside the store; its lock is `capture.jsonl.lock`.
const CAPTURE_FILE: &str = "capture.jsonl";
/// The bytes of the switch file that are read.
const CAPTURE_SWITCH_BYTES: u64 = 4_096;
/// A full capture line longer than this loses its `request` and `answer`.
const CAPTURE_MAX_LINE: usize = 1_048_576;

/// Where rule (c) of the capture's domain finds the name a request names
/// (`specs/ont/log.md` R28).
#[derive(Debug, Clone, Copy)]
pub(crate) enum CaptureName<'a> {
    /// `object_type`, among the object types.
    ObjectType,
    /// `id.object_type`, among the object types.
    Id,
    /// `action_type`, among the action types.
    ActionType,
    /// The function's name, given by the command (`fn <name>`) or else the
    /// request's `name`, among the functions.
    Function(Option<&'a str>),
    /// `view`, among the views.
    View,
    /// The operation names nothing rule (c) reads.
    Unnamed,
}

/// One capturable call while the switch is on (`specs/ont/log.md`
/// "Capture"): started just before the request is read, finished with the
/// built answer. Nothing in it can change an answer.
pub(crate) struct Capture {
    store: PathBuf,
    domains: std::collections::BTreeSet<String>,
    entry: &'static str,
    operation: String,
    started: std::time::Instant,
}

/// The installed schema set, opened at most once per line.
struct Installed<'a> {
    store: &'a Path,
    set: Option<Option<SchemaSet>>,
}
impl Installed<'_> {
    fn get(&mut self) -> Option<&SchemaSet> {
        let store = self.store;
        self.set
            .get_or_insert_with(|| {
                let mut opened = open_store(store, false).ok()?;
                opened.schema_set().ok().cloned()
            })
            .as_ref()
    }
}

/// The domains a switch file names; none when its text cannot be opened,
/// read or decoded.
fn switch_domains(path: &Path) -> std::collections::BTreeSet<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC).bits() as i32)
        .open(path);
    let mut bytes = Vec::new();
    let read = opened.and_then(|f| f.take(CAPTURE_SWITCH_BYTES).read_to_end(&mut bytes));
    match (read, String::from_utf8(bytes)) {
        (Ok(_), Ok(text)) => text
            .split('\n')
            .map(|l| l.trim_matches(|c: char| c.is_ascii_whitespace()))
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Default::default(),
    }
}

/// Bytes as JSON, or else as a JSON string of their lossy UTF-8 text.
fn json_or_text(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(bytes).into_owned()))
}

/// The domain of a call, by the first rule that applies (R27).
fn capture_domain(
    answer: &Value,
    request: &Value,
    name: CaptureName<'_>,
    installed: &mut Installed<'_>,
) -> Option<String> {
    if let Some(Value::Object(schema)) = answer.get("schema")
        && schema.len() == 1
        && let Some(domain) = schema.keys().next()
    {
        return Some(domain.clone());
    }
    if let Some(Value::String(domain)) = request.get("domain") {
        return Some(domain.clone());
    }
    let text = |key: &str| request.get(key).and_then(Value::as_str);
    let wanted = match name {
        CaptureName::ObjectType => text("object_type"),
        CaptureName::Id => request
            .get("id")
            .and_then(|id| id.get("object_type"))
            .and_then(Value::as_str),
        CaptureName::ActionType => text("action_type"),
        CaptureName::Function(given) => given.or_else(|| text("name")),
        CaptureName::View => text("view"),
        CaptureName::Unnamed => None,
    }?;
    let set = installed.get()?;
    let mut declaring = set
        .pins()
        .keys()
        .filter_map(|domain| set.schema(domain))
        .filter(|schema| match name {
            CaptureName::ObjectType | CaptureName::Id => schema.object_types.contains_key(wanted),
            CaptureName::ActionType => schema.action_types.contains_key(wanted),
            CaptureName::Function(_) => schema.functions.contains_key(wanted),
            CaptureName::View => schema.views.get(wanted).is_some(),
            CaptureName::Unnamed => false,
        });
    let first = declaring.next()?;
    if declaring.next().is_some() {
        return None;
    }
    Some(first.domain.clone())
}

/// The schema pin of the domain: the answer's envelope entry, else the
/// installed one, else null (R24).
fn capture_schema(answer: &Value, domain: &str, installed: &mut Installed<'_>) -> Value {
    if let Some(entry) = answer.get("schema").and_then(|s| s.get(domain)) {
        let member = |key: &str| entry.get(key).cloned().unwrap_or(Value::Null);
        return json!({"sha256":member("sha256"),"version":member("version")});
    }
    match installed.get().and_then(|set| set.pin(domain)) {
        Some(pin) => json!({"sha256":pin.sha256,"version":pin.version}),
        None => Value::Null,
    }
}

/// The text of a full line, or of its stand-in without `request` and
/// `answer` when it is over the bound (R26).
fn full_line(mut line: Map<String, Value>) -> Option<String> {
    let text = serde_json::to_string(&line).ok()?;
    if text.len() <= CAPTURE_MAX_LINE {
        return Some(text);
    }
    line.insert("request".into(), Value::Null);
    line.insert("answer".into(), Value::Null);
    line.insert("omitted_bytes".into(), json!(text.len()));
    serde_json::to_string(&line).ok()
}

impl Capture {
    /// The one `lstat` of the switch: `None` while it is off (not a regular
    /// file, or not there). Nothing else is done while it is off.
    pub(crate) fn start(store: &Path, entry: &'static str, operation: String) -> Option<Self> {
        let switch = beside(store, CAPTURE_SWITCH);
        let meta = std::fs::symlink_metadata(&switch).ok()?;
        if !meta.file_type().is_file() {
            return None;
        }
        Some(Self {
            store: store.to_path_buf(),
            domains: switch_domains(&switch),
            entry,
            operation,
            started: std::time::Instant::now(),
        })
    }

    /// The request bytes an entry received, as the line records them.
    pub(crate) fn request(bytes: &[u8]) -> Value {
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return json!({});
        }
        json_or_text(bytes)
    }

    /// Finish a process call: its answer is its stdout line, or for an
    /// internal failure the object MCP builds from its stderr.
    pub(crate) fn finish_outcome(
        self,
        stdin: &[u8],
        outcome: &crate::cli::Outcome,
        name: CaptureName<'_>,
    ) {
        let answer = if outcome.stdout.is_empty() {
            json!({"status":"internal","code":outcome.stderr.trim()}).to_string()
        } else {
            outcome.stdout.trim_end_matches('\n').to_string()
        };
        self.finish(Self::request(stdin), &answer, outcome.code, name);
    }

    /// Append the line of one call; a line that cannot be built or written
    /// is dropped.
    pub(crate) fn finish(self, request: Value, answer: &str, exit: i32, name: CaptureName<'_>) {
        let elapsed_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let answer = json_or_text(answer.as_bytes());
        let mut installed = Installed {
            store: &self.store,
            set: None,
        };
        let domain = capture_domain(&answer, &request, name, &mut installed);
        let listed = domain.as_ref().filter(|d| self.domains.contains(*d));
        let text = match listed {
            None => serde_json::to_string(
                &json!({"domain":domain,"entry":self.entry,"operation":self.operation}),
            )
            .ok(),
            Some(domain) => {
                let schema = capture_schema(&answer, domain, &mut installed);
                let mut line = Map::new();
                line.insert("answer".into(), answer);
                line.insert("at".into(), json!(crate::cli::now_seconds()));
                line.insert("domain".into(), json!(domain));
                line.insert("elapsed_ms".into(), json!(elapsed_ms));
                line.insert("entry".into(), json!(self.entry));
                line.insert("exit".into(), json!(exit));
                line.insert("operation".into(), json!(self.operation));
                line.insert("request".into(), request);
                line.insert("schema".into(), schema);
                full_line(line)
            }
        };
        if let Some(text) = text {
            append_line(&self.store, CAPTURE_FILE, &text);
        }
    }
}

/// A reader that passes each read through unchanged and keeps a copy of the
/// bytes read: the process entry's standard input while the switch is on.
pub(crate) struct CaptureTee<R> {
    inner: R,
    bytes: Vec<u8>,
}
impl<R> CaptureTee<R> {
    pub(crate) fn new(inner: R) -> Self {
        Self {
            inner,
            bytes: Vec::new(),
        }
    }
    pub(crate) fn copied(&self) -> &[u8] {
        &self.bytes
    }
}
impl<R: std::io::Read> std::io::Read for CaptureTee<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if let Some(read) = buf.get(..n) {
            self.bytes.extend_from_slice(read);
        }
        Ok(n)
    }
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
    pub parameters: Option<bool>,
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
    since: Option<u64>,
    until: Option<u64>,
    actor: BTreeMap<String, String>,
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
        Ok(Self {
            refused,
            action_type: req.action_type.clone(),
            since: time("/since", &req.since)?,
            until: time("/until", &req.until)?,
            actor: req.actor.clone().unwrap_or_default(),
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

/// What one call collected.
#[derive(Default)]
struct Page {
    rows: Vec<Value>,
    continuation: Option<String>,
    withheld: u64,
    skipped: u64,
    scan_limited: bool,
}

fn answer(set: &SchemaSet, revision: u64, page: Page) -> Answer {
    Answer::Enveloped {
        pins: set.pins().clone(),
        revision,
        result: json!({
            "rows":page.rows,
            "continuation":page.continuation,
            "withheld":page.withheld,
            "skipped":page.skipped,
            "scan_limited":page.scan_limited
        }),
    }
}

/// `ont log`: applied actions from the table or recorded refusals from
/// `refusals.jsonl`, newest first, admitted row by row.
pub fn log(ctx: &Context, req: &LogRequest) -> Result<Answer, Failure> {
    read_log(ctx, req, SCAN_LIMIT)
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

pub(crate) fn read_log(
    ctx: &Context,
    req: &LogRequest,
    scan_limit: usize,
) -> Result<Answer, Failure> {
    let limit = limit_of(req)?;
    let filter = Filter::from(req)?;
    let position = req
        .continuation
        .as_deref()
        .map(|t| decode_continuation(t, filter.refused))
        .transpose()?;
    let mut store = open_store(&ctx.store, false)?;
    if filter.refused {
        let set = st!(store.schema_set()).clone();
        let principal = crate::principal::Principal::bind(&set)?;
        let page = read_refused(
            &refusals_path(&ctx.store),
            &filter,
            &set,
            principal.view(),
            position,
            limit,
            scan_limit,
        )?;
        return Ok(answer(&set, principal.revision()?, page));
    }
    st!(store.read_schema(|tx| {
        let set = tx.schema_set();
        let principal = crate::principal::Principal::bind(set)?;
        let page = read_applied(
            tx,
            &filter,
            set,
            principal.view(),
            position,
            limit,
            scan_limit,
        )?;
        Ok(answer(set, principal.revision()?, page))
    }))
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

fn read_applied(
    tx: &SchemaRead<'_>,
    filter: &Filter,
    set: &SchemaSet,
    view: &GrantView,
    position: Option<u64>,
    limit: usize,
    scan_limit: usize,
) -> Result<Page, Failure> {
    let mut page = Page::default();
    let mut cursor = position.map(|p| p as i64);
    let mut buffer: VecDeque<(i64, ActionLogEntry)> = VecDeque::new();
    let mut examined = 0usize;
    loop {
        if page.rows.len() == limit || examined == scan_limit {
            if buffer.is_empty() {
                buffer.extend(st!(tx.action_log_before(cursor, 1)));
            }
            if let (false, Some(seq)) = (buffer.is_empty(), cursor) {
                page.continuation = Some(encode_continuation(false, seq as u64));
                page.scan_limited = page.rows.len() < limit;
            }
            return Ok(page);
        }
        if buffer.is_empty() {
            let want = PAGE.min(scan_limit - examined);
            buffer.extend(st!(tx.action_log_before(cursor, want)));
        }
        let Some((seq, entry)) = buffer.pop_front() else {
            return Ok(page);
        };
        examined += 1;
        cursor = Some(seq);
        if !filter.matches(&entry.action_type, entry.submitted_at, &entry.actor) {
            continue;
        }
        let edits = entry.edits.as_array().map(Vec::as_slice);
        if !edits.is_some_and(|edits| admits(set, view, &entry.domain, &entry.action_type, edits)) {
            page.withheld += 1;
            continue;
        }
        page.rows.push(applied_row(&entry, filter.parameters));
    }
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

/// `l1:a<S>` or `l1:a<S>:<D>` for applied rows (R19).
fn decode_sql_continuation(token: &str) -> Result<SqlPosition, Failure> {
    let (head, after) = match token
        .strip_prefix(CONTINUATION_PREFIX)
        .and_then(|t| t.strip_prefix('a'))
        .and_then(|t| t.split_once(':'))
    {
        Some((digits, domain)) => {
            if !valid_name(domain) {
                return Err(invalid_continuation());
            }
            (
                format!("{CONTINUATION_PREFIX}a{digits}"),
                Some(domain.to_string()),
            )
        }
        None => (token.to_string(), None),
    };
    let seq = decode_continuation(&head, false)?;
    Ok(SqlPosition {
        seq: i64::try_from(seq).map_err(|_| invalid_continuation())?,
        after,
    })
}

/// `ont --sql-store DIR log` (`specs/ont/read-sql.md` R17 to R22, R33): the
/// request is checked before `open`; applied rows come from one snapshot of
/// each domain file, refused rows from `DIR/refusals.jsonl`, or with
/// `action_id` from the files' refused rows.
pub(crate) fn read_log_sql(
    ctx: &Context,
    req: &LogRequest,
    additions: &LogAdditions,
    dir: &Path,
    open: impl FnOnce() -> Result<ont_sql::Store, Failure>,
) -> Result<Answer, Failure> {
    let limit = limit_of(req)?;
    let mut filter = Filter::from(req)?;
    let (refused_at, applied_at) = match req.continuation.as_deref() {
        None => (None, None),
        Some(t) if filter.refused => (Some(decode_continuation(t, true)?), None),
        Some(t) => (None, Some(decode_sql_continuation(t)?)),
    };
    if filter.refused {
        let given = [
            ("/object", additions.object.is_some()),
            ("/basis", additions.basis),
        ];
        if let Some((field, _)) = given.iter().find(|(_, given)| *given) {
            return Err(
                Refusal::input("invalid_request", field, "filters applied rows only").into(),
            );
        }
        // The refused rows of one action id are one page (R33).
        if additions.action_id.is_some() && refused_at.is_some() {
            return Err(invalid_continuation());
        }
    }
    let store = open()?;
    let set = store.schema_set();
    // The read's binding (`read-sql.md` R35): the one domain asked, when
    // installed, else every one.
    let role = crate::sql::read_role(
        ctx,
        dir,
        &crate::sql::domain_schemas(set, additions.domain.as_deref()),
    )?;
    let principal = crate::principal::Principal::bind_read(set, role.as_deref())?;
    // The functions the applying grants list in each role-checked domain
    // (R33): a row naming another is withheld.
    let applying = GrantView::for_role(set, role.as_deref())?;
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
        let domains: Vec<&str> = match &additions.domain {
            Some(d) => vec![d.as_str()],
            None => store.domains(),
        };
        let page = read_refused_by_id(
            &store,
            &domains,
            &filter,
            set,
            principal.view(),
            action_id,
            limit,
        )?;
        return Ok(answer(set, principal.revision()?, page));
    }
    if filter.refused {
        let page = read_refused(
            &dir.join("refusals.jsonl"),
            &filter,
            set,
            principal.view(),
            refused_at,
            limit,
            SCAN_LIMIT,
        )?;
        return Ok(answer(set, principal.revision()?, page));
    }
    let domains: Vec<&str> = match &additions.domain {
        Some(d) => vec![d.as_str()],
        None => store.domains(),
    };
    // Every snapshot is taken before the first row is read (R18).
    let mut streams = Vec::with_capacity(domains.len());
    for domain in domains {
        let snapshot = store.snapshot(domain).map_err(crate::sql::sql_err)?;
        let searched = additions.object.as_ref().is_none_or(|id| {
            set.schema(domain)
                .is_some_and(|s| s.namespace == id.namespace)
        });
        let (bound, inclusive) = match &applied_at {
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
    let page = read_applied_sql(
        &mut streams,
        &filter,
        additions,
        (set, principal.view(), &function_grants),
        limit,
        SCAN_LIMIT,
    )?;
    Ok(answer(set, principal.revision()?, page))
}

/// The applied rows of one domain file, newest first.
struct Stream<'a> {
    domain: &'a str,
    snapshot: ont_sql::Snapshot,
    /// The rows still to read have a `seq` below this, or equal to it when
    /// `inclusive`.
    bound: i64,
    inclusive: bool,
    /// The rows read: `seq`, the entry and the row's logged `functions`
    /// (`read-sql.md` R34).
    buffer: VecDeque<(i64, ActionLogEntry, Value)>,
    done: bool,
}

fn sql_db(e: ont_sql::rusqlite::Error) -> Failure {
    match e {
        ont_sql::rusqlite::Error::SqliteFailure(f, _)
            if f.code == ont_sql::rusqlite::ErrorCode::DatabaseBusy =>
        {
            Refusal::new("store_busy").into()
        }
        _ => Failure::Internal(crate::internal!("store_failure")),
    }
}

impl Stream<'_> {
    /// Fill an empty buffer with up to `want` rows of the SQL selection (R18).
    fn fill(&mut self, additions: &LogAdditions, want: usize) -> Result<(), Failure> {
        use ont_sql::rusqlite::types::Value as Sql;
        if self.done || !self.buffer.is_empty() {
            return Ok(());
        }
        let mut sql = format!(
            "SELECT seq,action_id,action_type,domain,schema_domain,schema_version,actor,submitted_at,parameters,basis,edits,outcome,functions \
             FROM action_log WHERE outcome='applied' AND seq {} ?1",
            if self.inclusive { "<=" } else { "<" }
        );
        let mut args = vec![Sql::Integer(self.bound)];
        if let Some(action_id) = &additions.action_id {
            args.push(Sql::Text(action_id.clone()));
            sql.push_str(&format!(" AND action_id = ?{}", args.len()));
        }
        if let Some(id) = &additions.object {
            args.push(Sql::Text(id.object_type.clone()));
            args.push(Sql::Text(id.native_key.clone()));
            sql.push_str(&format!(
                " AND seq IN (SELECT e.action_seq FROM action_edits e JOIN history h ON h.sequence = e.history_sequence WHERE h.type = ?{} AND h.key = ?{})",
                args.len() - 1,
                args.len()
            ));
        }
        args.push(Sql::Integer(i64::try_from(want).unwrap_or(i64::MAX)));
        sql.push_str(&format!(" ORDER BY seq DESC LIMIT ?{}", args.len()));
        let connection = self.snapshot.connection();
        let mut stmt = connection.prepare(&sql).map_err(sql_db)?;
        let raw = stmt
            .query_map(ont_sql::rusqlite::params_from_iter(args), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, String>(10)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, String>(12)?,
                ))
            })
            .map_err(sql_db)?;
        let failure = || Failure::Internal(crate::internal!("store_failure"));
        let json = |text: &str| serde_json::from_str::<Value>(text).map_err(|_| failure());
        for row in raw {
            let (
                seq,
                action_id,
                action_type,
                domain,
                schema_domain,
                version,
                actor,
                at,
                p,
                b,
                e,
                o,
                functions,
            ) = row.map_err(sql_db)?;
            self.buffer.push_back((
                seq,
                ActionLogEntry {
                    action_id,
                    action_type,
                    domain,
                    schema_domain,
                    schema_version: u64::try_from(version).map_err(|_| failure())?,
                    actor: json(&actor)?,
                    submitted_at: u64::try_from(at).map_err(|_| failure())?,
                    parameters: json(&p)?,
                    basis: json(&b)?,
                    edits: json(&e)?,
                    outcome: o,
                },
                json(&functions)?,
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
    additions: &LogAdditions,
    want: usize,
) -> Result<Option<usize>, Failure> {
    let mut best: Option<(usize, i64)> = None;
    for (i, stream) in streams.iter_mut().enumerate() {
        stream.fill(additions, want)?;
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
            let next = next_stream(streams, additions, 1)?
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
        let Some(i) = next_stream(streams, additions, want)? else {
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
        if !filter.matches(&entry.action_type, entry.submitted_at, &entry.actor) {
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
fn read_refused_by_id(
    store: &ont_sql::Store,
    domains: &[&str],
    filter: &Filter,
    set: &SchemaSet,
    view: &GrantView,
    action_id: &str,
    limit: usize,
) -> Result<Page, Failure> {
    let mut snapshots = Vec::with_capacity(domains.len());
    for domain in domains {
        let snapshot = store.snapshot(domain).map_err(crate::sql::sql_err)?;
        snapshots.push((*domain, snapshot));
    }
    let failure = || Failure::Internal(crate::internal!("store_failure"));
    let mut page = Page::default();
    let mut found: Vec<(i64, &str, Vec<u8>)> = Vec::new();
    let bound = i64::try_from(SCAN_LIMIT).unwrap_or(i64::MAX);
    for (domain, snapshot) in &snapshots {
        let mut stmt = snapshot
            .connection()
            .prepare(
                "SELECT seq,action_type,actor,submitted_at,parameters,code,failed,request_id,schema_version \
                 FROM action_log WHERE outcome='refused' AND request_id IS NOT NULL ORDER BY seq DESC LIMIT ?1",
            )
            .map_err(sql_db)?;
        let raw = stmt
            .query_map([bound], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, i64>(8)?,
                ))
            })
            .map_err(sql_db)?;
        let mut read = 0usize;
        for row in raw {
            let (seq, action_type, actor, at, parameters, code, failed, request_id, version) =
                row.map_err(sql_db)?;
            read += 1;
            let actor: Value = serde_json::from_str(&actor).map_err(|_| failure())?;
            let Some(client) = actor.get("client").and_then(Value::as_str) else {
                continue;
            };
            let agent = actor.get("agent").and_then(Value::as_str);
            if crate::action::request_action_id(client, agent, &request_id) != action_id {
                continue;
            }
            // The row as the refusal line of `action.md` R93.
            let mut line = Map::new();
            line.insert("action_type".into(), json!(action_type));
            line.insert("actor".into(), actor);
            if let Some(code) = code {
                line.insert("code".into(), json!(code));
            }
            line.insert("domain".into(), json!(domain));
            if let Some(failed) = failed {
                let failed: Value = serde_json::from_str(&failed).map_err(|_| failure())?;
                line.insert("failed".into(), failed);
            }
            line.insert("outcome".into(), json!("refused"));
            let parameters: Value = serde_json::from_str(&parameters).map_err(|_| failure())?;
            line.insert("parameters".into(), parameters);
            line.insert("request_id".into(), json!(request_id));
            line.insert("schema_version".into(), json!(version));
            line.insert("submitted_at".into(), json!(at));
            let bytes = serde_json::to_vec(&Value::Object(line)).map_err(|_| failure())?;
            found.push((seq, domain, bytes));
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

/// Reads `refusals.jsonl` backwards, one complete line at a time.
struct Backward {
    file: std::fs::File,
    buf: Vec<u8>,
    start: u64,
}
impl Backward {
    /// The position of the last newline before `before`.
    fn rfind_newline(&mut self, mut before: u64) -> std::io::Result<Option<u64>> {
        loop {
            if before == 0 {
                return Ok(None);
            }
            if !(self.start < before && before <= self.start + self.buf.len() as u64) {
                let s = before.saturating_sub(CHUNK);
                self.buf.resize((before - s) as usize, 0);
                self.file.read_exact_at(&mut self.buf, s)?;
                self.start = s;
            }
            let rel = (before - self.start) as usize;
            if let Some(i) = self.buf[..rel].iter().rposition(|b| *b == b'\n') {
                return Ok(Some(self.start + i as u64));
            }
            before = self.start;
        }
    }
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
    for key in ["failed", "request_id"] {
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

fn read_refused(
    path: &Path,
    filter: &Filter,
    set: &SchemaSet,
    view: &GrantView,
    position: Option<u64>,
    limit: usize,
    scan_limit: usize,
) -> Result<Page, Failure> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut page = Page::default();
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC).bits() as i32)
        .open(path);
    let file = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(page),
        Err(_) => {
            return Err(Failure::Internal(crate::internal!(
                "refusals_log_unreadable"
            )));
        }
    };
    let len = io!(file.metadata(), "refusals_log_unreadable").len();
    let mut reader = Backward {
        file,
        buf: Vec::new(),
        start: 0,
    };
    let end = position.map_or(len, |p| p.min(len));
    // The newline that ends the next line to read; an incomplete last line
    // (no newline yet) is not read.
    let mut line_end = io!(reader.rfind_newline(end), "refusals_log_unreadable");
    let mut examined = 0usize;
    loop {
        let Some(nl) = line_end else {
            return Ok(page);
        };
        if page.rows.len() == limit || examined == scan_limit {
            // The next call reads the lines that end at or before `nl`.
            page.continuation = Some(encode_continuation(true, nl + 1));
            page.scan_limited = page.rows.len() < limit;
            return Ok(page);
        }
        let start = io!(reader.rfind_newline(nl), "refusals_log_unreadable").map_or(0, |p| p + 1);
        examined += 1;
        line_end = start.checked_sub(1);
        if nl - start > MAX_LINE {
            page.skipped += 1;
            continue;
        }
        let mut line = vec![0u8; (nl - start) as usize];
        io!(
            reader.file.read_exact_at(&mut line, start),
            "refusals_log_unreadable"
        );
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
        let mut row = row;
        // A refused row of a type the schema no longer defines has no edits
        // to judge its parameters by: they are never returned.
        if !defines(set, &domain, &action_type)
            && let Some(row) = row.as_object_mut()
        {
            row.remove("parameters");
            row.insert("parameters_withheld".into(), json!(true));
        }
        page.rows.push(row);
    }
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
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("store.sqlite");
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
        let ctx = Context::new(store, 1000);
        let result = |req: &LogRequest| match read_log(&ctx, req, 2) {
            Ok(Answer::Enveloped { result, .. }) => result,
            _ => panic!("log failed"),
        };
        let mut req = LogRequest {
            action_type: Some("none".into()),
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
    fn capture_requests_and_switch_text() {
        // spec: specs/ont/log.md#R15
        // spec: specs/ont/log.md#R20
        assert_eq!(Capture::request(b" \n\t"), json!({}));
        assert_eq!(Capture::request(b""), json!({}));
        assert_eq!(Capture::request(br#"{"a":1}"#), json!({"a":1}));
        assert_eq!(Capture::request(b"{not json"), json!("{not json"));
        assert_eq!(Capture::request(b"\xff{"), json!("\u{fffd}{"));
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("ont-capture-unit-{}-{nonce}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let switch = dir.join("capture.on");
        let domains = |bytes: &[u8]| {
            let _ = std::fs::write(&switch, bytes);
            switch_domains(&switch).into_iter().collect::<Vec<_>>()
        };
        assert_eq!(domains(b" one \n\n\ttwo\r\n  \n"), ["one", "two"]);
        assert!(domains(b"one\n\xff\n").is_empty());
        let mut long = vec![b' '; 4_096];
        long.extend_from_slice(b"\nbeyond\n");
        assert!(domains(&long).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_a_line_over_its_bound_omits_request_and_answer() {
        // spec: specs/ont/log.md#R26
        // spec: specs/ont/log.md#R19
        let line = |size: usize| {
            let mut line = Map::new();
            line.insert("answer".into(), json!("a".repeat(size)));
            line.insert("at".into(), json!(1));
            line.insert("domain".into(), json!("d"));
            line.insert("request".into(), json!({"z":1,"b":2}));
            line
        };
        let small = full_line(line(10)).unwrap_or_default();
        assert_eq!(
            small,
            r#"{"answer":"aaaaaaaaaa","at":1,"domain":"d","request":{"b":2,"z":1}}"#
        );
        let big = line(CAPTURE_MAX_LINE);
        let full = serde_json::to_string(&big).unwrap_or_default();
        let text = full_line(big).unwrap_or_default();
        let value: Value = serde_json::from_str(&text).unwrap_or_default();
        assert_eq!(
            value,
            json!({"answer":null,"at":1,"domain":"d","request":null,"omitted_bytes":full.len()})
        );
        assert!(full.len() > CAPTURE_MAX_LINE);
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
