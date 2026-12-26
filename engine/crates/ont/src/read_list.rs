//! `ont [--sql-store DIR] read`: answer 1 to 32 reads of one domain over one
//! store open and one snapshot (`specs/ont/read-sql.md` R48, `fn.md` R28/R29/R32).
use crate::function::{FnRequest, build_fn_call, call_found_in, find as find_fn};
use crate::principal::Principal;
use crate::sql::{SqlGetRequest, SqlSearchRequest, open_read_only, parse_log_request, read_role};
use crate::usage::Command;
use crate::{Answer, Context, Failure, MAX_REQUEST, Refusal};
use ont_core::schema::Schema;
use ont_sql::{DomainRead, DomainWrite, FnCall, StoreBackend};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

/// Maximum byte length of the whole `ont read` request on standard input.
pub(crate) const MAX_READ_LIST_BYTES: usize = 262_144;
/// Maximum number of reads in one `ont read` list.
pub(crate) const MAX_READ_LIST_ITEMS: usize = 32;
/// Elapsed time budget checked before each read in a list.
const READ_LIST_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum JSON nesting depth accepted by the outer raw-slice scanner.
const MAX_JSON_DEPTH: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadOp {
    Get,
    Search,
    Log,
    Fn,
}

impl ReadOp {
    fn command(self) -> Command {
        match self {
            ReadOp::Get => Command::Get,
            ReadOp::Search => Command::Search,
            ReadOp::Log => Command::Log,
            ReadOp::Fn => Command::Fn,
        }
    }
}

struct ReadItem<'a> {
    op: ReadOp,
    name: Option<String>,
    request: &'a [u8],
}

struct ReadListRequest<'a> {
    domain: String,
    reads: Vec<ReadItem<'a>>,
}

/// Minimal RFC 8259 scanner that validates syntax and duplicate/unknown keys
/// on the outer envelope and items while keeping each item's `request` as its
/// original raw byte slice.
struct Scanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Scanner<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn expect(&mut self, ch: u8, field: &str) -> Result<(), Refusal> {
        match self.peek() {
            Some(b) if b == ch => {
                self.pos += 1;
                Ok(())
            }
            _ => Err(Refusal::input(
                "invalid_request",
                field,
                "one valid JSON value",
            )),
        }
    }

    fn scan_string_range(&mut self, field: &str) -> Result<(usize, usize), Refusal> {
        let start = self.pos;
        self.expect(b'"', field)?;
        while let Some(&b) = self.bytes.get(self.pos) {
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok((start, self.pos));
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = self.bytes.get(self.pos).copied().ok_or_else(|| {
                        Refusal::input("invalid_request", field, "one valid JSON value")
                    })?;
                    match esc {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => self.pos += 1,
                        b'u' => {
                            let hex =
                                self.bytes.get(self.pos + 1..self.pos + 5).ok_or_else(|| {
                                    Refusal::input("invalid_request", field, "one valid JSON value")
                                })?;
                            if !hex.iter().all(u8::is_ascii_hexdigit) {
                                return Err(Refusal::input(
                                    "invalid_request",
                                    field,
                                    "one valid JSON value",
                                ));
                            }
                            self.pos += 5;
                        }
                        _ => {
                            return Err(Refusal::input(
                                "invalid_request",
                                field,
                                "one valid JSON value",
                            ));
                        }
                    }
                }
                0x00..=0x1f => {
                    return Err(Refusal::input(
                        "invalid_request",
                        field,
                        "one valid JSON value",
                    ));
                }
                _ => self.pos += 1,
            }
        }
        Err(Refusal::input(
            "invalid_request",
            field,
            "one valid JSON value",
        ))
    }

    fn parse_string(&mut self, field: &str) -> Result<String, Refusal> {
        let (start, end) = self.scan_string_range(field)?;
        serde_json::from_slice(&self.bytes[start..end])
            .map_err(|_| Refusal::input("invalid_request", field, "one valid JSON value"))
    }

    fn scan_number(&mut self, field: &str) -> Result<(), Refusal> {
        let bad = || Refusal::input("invalid_request", field, "one valid JSON value");
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return Err(bad()),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(bad());
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(bad());
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        Ok(())
    }

    fn scan_literal(&mut self, lit: &[u8], field: &str) -> Result<(), Refusal> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(Refusal::input(
                "invalid_request",
                field,
                "one valid JSON value",
            ))
        }
    }

    fn scan_value(&mut self, field: &str, depth: usize) -> Result<(usize, usize), Refusal> {
        if depth > MAX_JSON_DEPTH {
            return Err(Refusal::input(
                "invalid_request",
                field,
                "JSON nesting depth exceeded",
            ));
        }
        self.skip_ws();
        let start = self.pos;
        match self.peek() {
            Some(b'"') => {
                self.scan_string_range(field)?;
            }
            Some(b'{') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                } else {
                    loop {
                        self.skip_ws();
                        self.scan_string_range(field)?;
                        self.skip_ws();
                        self.expect(b':', field)?;
                        self.scan_value(field, depth + 1)?;
                        self.skip_ws();
                        match self.peek() {
                            Some(b',') => self.pos += 1,
                            Some(b'}') => {
                                self.pos += 1;
                                break;
                            }
                            _ => {
                                return Err(Refusal::input(
                                    "invalid_request",
                                    field,
                                    "one valid JSON value",
                                ));
                            }
                        }
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                } else {
                    loop {
                        self.scan_value(field, depth + 1)?;
                        self.skip_ws();
                        match self.peek() {
                            Some(b',') => self.pos += 1,
                            Some(b']') => {
                                self.pos += 1;
                                break;
                            }
                            _ => {
                                return Err(Refusal::input(
                                    "invalid_request",
                                    field,
                                    "one valid JSON value",
                                ));
                            }
                        }
                    }
                }
            }
            Some(b't') => self.scan_literal(b"true", field)?,
            Some(b'f') => self.scan_literal(b"false", field)?,
            Some(b'n') => self.scan_literal(b"null", field)?,
            Some(b'-' | b'0'..=b'9') => self.scan_number(field)?,
            _ => {
                return Err(Refusal::input(
                    "invalid_request",
                    field,
                    "one valid JSON value",
                ));
            }
        }
        Ok((start, self.pos))
    }
}

fn parse_item<'a>(s: &mut Scanner<'a>, index: usize) -> Result<ReadItem<'a>, Refusal> {
    let base = format!("/reads/{index}");
    s.skip_ws();
    if s.peek() != Some(b'{') {
        return Err(Refusal::input("invalid_request", &base, "a JSON object"));
    }
    s.pos += 1;
    let mut seen = BTreeSet::new();
    let mut op: Option<ReadOp> = None;
    let mut name: Option<String> = None;
    let mut name_present = false;
    let mut request: Option<&'a [u8]> = None;

    s.skip_ws();
    if s.peek() != Some(b'}') {
        loop {
            s.skip_ws();
            let key = s.parse_string(&base)?;
            let field = crate::input::pointer(&base, &key);
            if !seen.insert(key.clone()) {
                return Err(Refusal::input(
                    "invalid_request",
                    &field,
                    "field must occur only once",
                ));
            }
            s.skip_ws();
            s.expect(b':', &field)?;
            s.skip_ws();
            match key.as_str() {
                "op" => {
                    if s.peek() != Some(b'"') {
                        return Err(Refusal::input(
                            "invalid_request",
                            &field,
                            "get, search, log or fn",
                        ));
                    }
                    let v = s.parse_string(&field)?;
                    op = Some(match v.as_str() {
                        "get" => ReadOp::Get,
                        "search" => ReadOp::Search,
                        "log" => ReadOp::Log,
                        "fn" => ReadOp::Fn,
                        _ => {
                            return Err(Refusal::input(
                                "invalid_request",
                                &field,
                                "get, search, log or fn",
                            ));
                        }
                    });
                }
                "name" => {
                    name_present = true;
                    if s.peek() != Some(b'"') {
                        return Err(Refusal::input(
                            "invalid_request",
                            &field,
                            "a non-empty string",
                        ));
                    }
                    let v = s.parse_string(&field)?;
                    if v.is_empty() {
                        return Err(Refusal::input(
                            "invalid_request",
                            &field,
                            "a non-empty string",
                        ));
                    }
                    name = Some(v);
                }
                "request" => {
                    let (start, end) = s.scan_value(&field, 1)?;
                    let slice = &s.bytes[start..end];
                    if slice.len() > MAX_REQUEST {
                        return Err(Refusal::input(
                            "invalid_request",
                            &field,
                            "at most 65536 JSON bytes",
                        ));
                    }
                    request = Some(slice);
                }
                _ => {
                    return Err(Refusal::input(
                        "invalid_request",
                        &field,
                        "field is not allowed in this object",
                    ));
                }
            }
            s.skip_ws();
            match s.peek() {
                Some(b',') => s.pos += 1,
                Some(b'}') => {
                    s.pos += 1;
                    break;
                }
                _ => {
                    return Err(Refusal::input(
                        "invalid_request",
                        &base,
                        "one valid JSON value",
                    ));
                }
            }
        }
    } else {
        s.pos += 1;
    }

    let op = op.ok_or_else(|| {
        Refusal::input("invalid_request", &format!("{base}/op"), "required field")
    })?;
    match op {
        ReadOp::Fn if name.is_none() => {
            return Err(Refusal::input(
                "invalid_request",
                &format!("{base}/name"),
                "required field",
            ));
        }
        ReadOp::Fn => {}
        _ if name_present => {
            return Err(Refusal::input(
                "invalid_request",
                &format!("{base}/name"),
                "field is not allowed in this object",
            ));
        }
        _ => {}
    }
    let request = request.ok_or_else(|| {
        Refusal::input(
            "invalid_request",
            &format!("{base}/request"),
            "required field",
        )
    })?;
    Ok(ReadItem { op, name, request })
}

fn parse_read_list(bytes: &[u8]) -> Result<ReadListRequest<'_>, Refusal> {
    if bytes.len() > MAX_READ_LIST_BYTES {
        return Err(Refusal::input(
            "invalid_request",
            "",
            "readable JSON request of at most 262144 bytes",
        ));
    }
    let mut s = Scanner::new(bytes);
    s.skip_ws();
    if s.peek() != Some(b'{') {
        return Err(Refusal::input("invalid_request", "", "one JSON object"));
    }
    s.pos += 1;
    let mut seen = BTreeSet::new();
    let mut domain: Option<String> = None;
    let mut reads: Option<Vec<ReadItem<'_>>> = None;

    s.skip_ws();
    if s.peek() != Some(b'}') {
        loop {
            s.skip_ws();
            let key = s.parse_string("")?;
            let field = crate::input::pointer("", &key);
            if !seen.insert(key.clone()) {
                return Err(Refusal::input(
                    "invalid_request",
                    &field,
                    "field must occur only once",
                ));
            }
            s.skip_ws();
            s.expect(b':', &field)?;
            s.skip_ws();
            match key.as_str() {
                "domain" => {
                    if s.peek() != Some(b'"') {
                        return Err(Refusal::input(
                            "invalid_request",
                            "/domain",
                            "a non-empty string",
                        ));
                    }
                    let v = s.parse_string("/domain")?;
                    if v.is_empty() {
                        return Err(Refusal::input(
                            "invalid_request",
                            "/domain",
                            "a non-empty string",
                        ));
                    }
                    domain = Some(v);
                }
                "reads" => {
                    if s.peek() != Some(b'[') {
                        return Err(Refusal::input(
                            "invalid_request",
                            "/reads",
                            "1 to 32 read items",
                        ));
                    }
                    s.pos += 1;
                    s.skip_ws();
                    let mut items = Vec::new();
                    if s.peek() != Some(b']') {
                        loop {
                            if items.len() >= MAX_READ_LIST_ITEMS {
                                return Err(Refusal::input(
                                    "invalid_request",
                                    "/reads",
                                    "1 to 32 read items",
                                ));
                            }
                            items.push(parse_item(&mut s, items.len())?);
                            s.skip_ws();
                            match s.peek() {
                                Some(b',') => s.pos += 1,
                                Some(b']') => {
                                    s.pos += 1;
                                    break;
                                }
                                _ => {
                                    return Err(Refusal::input(
                                        "invalid_request",
                                        "/reads",
                                        "one valid JSON value",
                                    ));
                                }
                            }
                        }
                    } else {
                        s.pos += 1;
                    }
                    if items.is_empty() {
                        return Err(Refusal::input(
                            "invalid_request",
                            "/reads",
                            "1 to 32 read items",
                        ));
                    }
                    reads = Some(items);
                }
                _ => {
                    return Err(Refusal::input(
                        "invalid_request",
                        &field,
                        "field is not allowed in this object",
                    ));
                }
            }
            s.skip_ws();
            match s.peek() {
                Some(b',') => s.pos += 1,
                Some(b'}') => {
                    s.pos += 1;
                    break;
                }
                _ => {
                    return Err(Refusal::input(
                        "invalid_request",
                        "",
                        "one valid JSON value",
                    ));
                }
            }
        }
    } else {
        s.pos += 1;
    }

    s.skip_ws();
    if s.pos != s.bytes.len() {
        return Err(Refusal::input(
            "invalid_request",
            "",
            "one valid JSON value",
        ));
    }

    let domain =
        domain.ok_or_else(|| Refusal::input("invalid_request", "/domain", "required field"))?;
    let reads =
        reads.ok_or_else(|| Refusal::input("invalid_request", "/reads", "required field"))?;
    Ok(ReadListRequest { domain, reads })
}

fn item_answer(result: Result<Answer, Failure>, cmd: Command, now: u64) -> Value {
    match result {
        Err(Failure::Internal(i)) => json!({
            "exit": 1,
            "answer": {
                "status": "internal",
                "code": format!("{}@{}:{}", i.code, i.file, i.line),
            }
        }),
        other => {
            let outcome = crate::cli::render(
                other.map_err(|f| crate::usage::attach_command_hint(cmd, f)),
                now,
            );
            let answer: Value = serde_json::from_str(outcome.stdout.trim()).unwrap_or(Value::Null);
            json!({
                "exit": outcome.code,
                "answer": answer,
            })
        }
    }
}

fn ensure_role<'a>(
    cache: &'a mut Option<Option<String>>,
    ctx: &Context,
    dir: &Path,
    list_schema: Option<&Schema>,
) -> Result<Option<&'a str>, Failure> {
    if cache.is_none() {
        *cache = Some(read_role(ctx, dir, list_schema.as_slice())?);
    }
    Ok(cache.as_ref().and_then(|o| o.as_deref()))
}

fn ensure_principal<'a>(
    cache: &'a mut Option<Principal>,
    role_cache: &mut Option<Option<String>>,
    ctx: &Context,
    dir: &Path,
    set: &ont_core::schema::SchemaSet,
    list_schema: Option<&Schema>,
) -> Result<&'a Principal, Failure> {
    if cache.is_none() {
        let role = ensure_role(role_cache, ctx, dir, list_schema)?;
        *cache = Some(Principal::bind_read(set, role)?);
    }
    cache
        .as_ref()
        .ok_or(Failure::Internal(crate::internal!("authority_failure")))
}

/// Answer `ont [--sql-store DIR] read`.
pub(crate) fn read_list(ctx: &Context, bytes: &[u8], dir: &Path) -> Result<Answer, Failure> {
    let start = Instant::now();
    let timeout = crate::test_read_list_timeout().unwrap_or(READ_LIST_TIMEOUT);
    let req = parse_read_list(bytes)?;
    let store = open_read_only(dir)?;
    let snapshot = store.snapshot(&req.domain).map_err(crate::sql::sql_err)?;
    let domain_set = store
        .schema_set()
        .only_domain(&req.domain)
        .ok_or(Failure::Internal(crate::internal!("store_failure")))?;
    let list_schema: Option<&Schema> = domain_set.schema(&req.domain);
    let immutable_domains: BTreeSet<String> = store
        .immutable_domains()
        .iter()
        .filter(|d| *d == &req.domain)
        .cloned()
        .collect();

    let mut cached_role: Option<Option<String>> = None;
    let mut cached_principal: Option<Principal> = None;
    let mut unbound_principal: Option<Principal> = None;

    let mut answers = Vec::with_capacity(req.reads.len());
    let mut fn_calls: Vec<FnCall> = Vec::new();
    let identity = if req.reads.iter().any(|r| r.op == ReadOp::Fn) {
        Some(ctx.identity()?)
    } else {
        None
    };

    for (idx, item) in req.reads.iter().enumerate() {
        if start.elapsed() >= timeout {
            let refusal = Refusal::new("read_list_timeout")
                .with("timeout_ms", json!(timeout.as_millis() as u64));
            answers.push(item_answer(Err(refusal.into()), item.op.command(), ctx.now));
            crate::run_test_read_hook(idx);
            continue;
        }
        let result = snapshot.in_read(
            || match item.op {
                ReadOp::Get => {
                    let (get_req, history) = SqlGetRequest::parse_checked(item.request)?;
                    let schema = domain_set.schema_of(&get_req.id.object_type);
                    let principal = if schema.is_some() {
                        ensure_principal(
                            &mut cached_principal,
                            &mut cached_role,
                            ctx,
                            dir,
                            &domain_set,
                            list_schema,
                        )?
                    } else {
                        if unbound_principal.is_none() {
                            unbound_principal = Some(Principal::bind_read(&domain_set, None)?);
                        }
                        unbound_principal
                            .as_ref()
                            .ok_or(Failure::Internal(crate::internal!("authority_failure")))?
                    };
                    let opened = schema.map(|s| (&snapshot, s));
                    crate::sql::get_in(
                        ctx,
                        &get_req,
                        history,
                        &domain_set,
                        &immutable_domains,
                        opened,
                        principal,
                    )
                }
                ReadOp::Search => {
                    let (search_req, limit) = SqlSearchRequest::parse_checked(item.request)?;
                    let schema = domain_set
                        .schema_of(&search_req.object_type)
                        .or_else(|| domain_set.schema_of_interface(&search_req.object_type));
                    let principal = if schema.is_some() {
                        ensure_principal(
                            &mut cached_principal,
                            &mut cached_role,
                            ctx,
                            dir,
                            &domain_set,
                            list_schema,
                        )?
                    } else {
                        if unbound_principal.is_none() {
                            unbound_principal = Some(Principal::bind_read(&domain_set, None)?);
                        }
                        unbound_principal
                            .as_ref()
                            .ok_or(Failure::Internal(crate::internal!("authority_failure")))?
                    };
                    let opened = schema.map(|s| (&snapshot, s));
                    crate::sql::search_in(
                        ctx,
                        search_req,
                        limit,
                        &domain_set,
                        &immutable_domains,
                        opened,
                        principal,
                    )
                }
                ReadOp::Log => {
                    let (log_req, additions) = parse_log_request(item.request)?;
                    let prepared = crate::log::prepare_log_sql(&log_req, &additions)?;
                    let role = ensure_role(&mut cached_role, ctx, dir, list_schema)?;
                    if let Some(d) = additions.domain.as_deref()
                        && d != req.domain
                    {
                        return crate::log::read_log_in_prepared(
                            prepared,
                            &additions,
                            &domain_set,
                            role,
                            &[],
                        );
                    }
                    let snaps: [(&str, &dyn DomainRead); 1] =
                        [(req.domain.as_str(), &snapshot as &dyn DomainRead)];
                    crate::log::read_log_in_prepared(
                        prepared,
                        &additions,
                        &domain_set,
                        role,
                        &snaps,
                    )
                }
                ReadOp::Fn => {
                    let name = item.name.as_deref().unwrap_or("");
                    let fn_req = FnRequest::parse_stdin(name, item.request)?;
                    let (domain, def) = find_fn(&domain_set, &fn_req)?;
                    let found = Instant::now();
                    let Some(id) = identity.as_ref() else {
                        return Err(Failure::Internal(crate::internal!("store_failure")));
                    };
                    let mut action_seq = None;
                    let res = call_found_in(
                        ctx,
                        id,
                        &fn_req,
                        dir,
                        &store,
                        Some(&snapshot),
                        false,
                        (&domain_set, &domain, &def),
                        &mut action_seq,
                    );
                    if !ctx.read_only {
                        fn_calls.push(build_fn_call(
                            ctx,
                            id,
                            &fn_req,
                            &def,
                            &res,
                            found.elapsed().as_millis() as u64,
                            action_seq,
                        ));
                    }
                    res
                }
            },
            Result::is_err,
        )?;
        answers.push(item_answer(result, item.op.command(), ctx.now));
        crate::run_test_read_hook(idx);
    }

    // Drop the snapshot before opening the write transaction for fn_calls.
    drop(snapshot);
    if !ctx.read_only && !fn_calls.is_empty() {
        let _ = store.write_domain(&req.domain, |w| {
            for call in &fn_calls {
                if w.begin_step().is_ok() {
                    let ok = w.log_fn_call(call).is_ok();
                    let _ = w.end_step(ok);
                }
            }
            Ok(())
        });
    }

    Ok(Answer::Plain(json!({
        "status": "ok",
        "answers": answers,
    })))
}
