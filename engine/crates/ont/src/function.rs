//! `ont fn`: call a function a domain declares (`specs/ont/fn.md`).
//!
//! The engine knows only the declaration: the parameters, the program's
//! path, the bound on the answer's bytes and the time limit. It finds the
//! function among the domains `describe` lists for the caller, checks the
//! parameters as `action validate` checks an action's, checks the program
//! file, starts it in its own process group with a cleared environment and
//! the parameters on standard input, and reads its answer within the bounds.
//!
//! No listener and no threads: the program's three pipes are served by one
//! `poll` loop in the calling thread. A program over its time or its answer
//! bound has its process group killed before it is reaped.
//!
//! A function of kind sql (`specs/ont/fn.md` R23 to R32) has no program: on
//! the second store core (`--sql-store DIR`) its one SELECT runs in a read
//! snapshot of its domain's file through `ont_sql::run_select`, its answer is
//! built from the rows by its declared `returns`, and every call after the
//! find appends one `fn_calls` row; the present core refuses it.
use crate::action::{DeclaredParameter, base_type, check_parameter_values, valid_date};
use crate::principal::{
    EngineIdentity, GrantView, Principal, RoleResolver, holding_roles, not_granted, role_checked,
};
use crate::{Answer, Context, Failure, READ_ONLY_ENV, Refusal, internal};
use ont_core::schema::{FunctionDef, FunctionKind, PropertyType, ScalarType, Schema, SchemaSet};
use ont_sql::{DomainRead, SelectRefusal, SelectRows, SqlCell, StoreBackend};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// `PATH` of the program when the caller has none.
const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// The bytes of a program's standard error kept for its last line, and the
/// largest error object relayed from it (`specs/ont/fn.md` R33).
const STDERR_TAIL_BYTES: usize = 4096;

/// A call: the function's name, the domain when several declare it, and the
/// parameters (the arguments of the MCP tool `ont_fn`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FnRequest {
    pub name: String,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub parameters: Option<Value>,
}
impl FnRequest {
    /// Parse the arguments of `ont_fn`: `{"name", "domain"?, "parameters"?}`.
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        object(bytes)?;
        crate::cli::parse_request(bytes)
    }
    /// Parse the standard input of `ont fn <name>`:
    /// `{"parameters"?, "domain"?}`.
    pub fn parse_stdin(name: &str, bytes: &[u8]) -> Result<Self, Refusal> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Stdin {
            #[serde(default)]
            domain: Option<String>,
            #[serde(default)]
            parameters: Option<Value>,
        }
        object(bytes)?;
        let input: Stdin = crate::cli::parse_request(bytes)?;
        Ok(Self {
            name: name.to_string(),
            domain: input.domain,
            parameters: input.parameters,
        })
    }
}

/// A request is one JSON object (serde would also read a struct from an
/// array).
fn object(bytes: &[u8]) -> Result<(), Refusal> {
    match crate::cli::parse_request::<Value>(bytes)? {
        Value::Object(_) => Ok(()),
        _ => Err(Refusal::input("invalid_request", "", "one JSON object")),
    }
}

/// How the program ended, as the pump saw it.
enum Ended {
    Exited {
        status: ExitStatus,
        answer: Vec<u8>,
        stderr_bytes: u64,
        /// The last [`STDERR_TAIL_BYTES`] of standard error.
        stderr_tail: Vec<u8>,
    },
    TooLarge,
    TimedOut,
}

/// The domain and the declaration of the function `req` names among the
/// domains `describe` lists for the caller (`specs/ont/fn.md` R5).
pub(crate) fn find(set: &SchemaSet, req: &FnRequest) -> Result<(String, FunctionDef), Failure> {
    let principal = Principal::bind(set)?;
    let declaring: Vec<String> = principal
        .view()
        .domains()
        .into_iter()
        .filter(|d| {
            set.schema(d)
                .is_some_and(|s| s.functions.contains_key(&req.name))
        })
        .collect();
    let domain = match &req.domain {
        Some(d) if declaring.contains(d) => d.clone(),
        Some(_) => return Err(unknown_function()),
        None => match declaring.as_slice() {
            [] => return Err(unknown_function()),
            [one] => one.clone(),
            _ => {
                return Err(Refusal::input(
                    "function_ambiguous",
                    "/domain",
                    "one of the domains that declare the function",
                )
                .with("domains", json!(declaring))
                .into());
            }
        },
    };
    let Some(def) = set
        .schema(&domain)
        .and_then(|s| s.functions.get(&req.name))
        .cloned()
    else {
        return Err(unknown_function());
    };
    Ok((domain, def))
}

/// The parameters of a call checked against the declaration
/// (`specs/ont/fn.md` R6).
pub(crate) fn check_parameters(
    schema: &Schema,
    def: &FunctionDef,
    req: &FnRequest,
) -> Result<BTreeMap<String, Value>, Failure> {
    let declared: Vec<DeclaredParameter<'_>> = def
        .parameters
        .iter()
        .map(|(name, p)| DeclaredParameter {
            name,
            ty: &p.ty,
            required: p.required,
            max_bytes: None,
        })
        .collect();
    let mut supplied = req.parameters.clone().unwrap_or_else(|| json!({}));
    for d in &declared {
        if let Some(value) = supplied.get_mut(d.name)
            && let Some(first) = first_second(schema, d.ty, value)
        {
            *value = first;
        }
    }
    check_parameter_values(schema, &declared, &supplied, "describe")
}

/// A plain date given where a UTC time is declared, as the date's first
/// second (`specs/ont/fn.md` R45): seconds for a timestamp, the
/// `...T00:00:00Z` text for a string value type that admits that form and not
/// the date.
fn first_second(schema: &Schema, ty: &PropertyType, value: &Value) -> Option<Value> {
    let date = value.as_str().filter(|s| valid_date(s))?;
    match base_type(schema, ty)? {
        ScalarType::Timestamp => Some(json!(epoch_seconds(date)?)),
        ScalarType::String if matches!(ty, PropertyType::ValueType(_)) => {
            let time = json!(format!("{date}T00:00:00Z"));
            (schema.validate_value(ty, value).is_err() && schema.validate_value(ty, &time).is_ok())
                .then_some(time)
        }
        _ => None,
    }
}

/// The seconds from 1970 to the start of a valid `YYYY-MM-DD` of 1970 or later.
fn epoch_seconds(date: &str) -> Option<u64> {
    let mut parts = date.split('-').map(|p| p.parse::<u64>().ok());
    let (y, m, d) = (parts.next()??, parts.next()??, parts.next()??);
    // Days from civil, with the year starting in March.
    let y = if m <= 2 { y.checked_sub(1)? } else { y };
    let day_of_year = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days = y * 365 + y / 4 - y / 100 + y / 400 + day_of_year;
    Some(days.checked_sub(719_468)? * 86_400)
}

/// The `key=value` arguments of `ont fn NAME` (`specs/ont/fn.md` R44), each
/// read by its declared type, added to the request's parameters. A function
/// that is not found, or a name it does not declare, keeps the text, for the
/// call to refuse.
pub(crate) fn add_arguments(
    req: &mut FnRequest,
    pairs: &[String],
    dir: &Path,
) -> Result<(), Failure> {
    let refuse = |rule| Failure::from(Refusal::input("invalid_request", "/parameters", rule));
    let mut object = match req.parameters.take() {
        None => serde_json::Map::new(),
        Some(Value::Object(object)) => object,
        Some(_) => return Err(refuse("a JSON object")),
    };
    let store = crate::sql::open_read_only(dir)?;
    let set = store.schema_set();
    let found = find(set, req).ok();
    for pair in pairs {
        let Some((key, text)) = pair.split_once('=') else {
            return Err(refuse("key=value arguments"));
        };
        let base = found.as_ref().and_then(|(domain, def)| {
            let ty = &def.parameters.get(key)?.ty;
            let schema = set.schema(domain)?;
            Some(base_type(schema, ty))
        });
        let parsed = match base {
            // An array, a struct or a reference is written as JSON.
            Some(None) => serde_json::from_str(text).ok(),
            Some(Some(ScalarType::Integer | ScalarType::Timestamp)) => {
                serde_json::from_str::<serde_json::Number>(text)
                    .ok()
                    .map(Value::Number)
            }
            Some(Some(ScalarType::Boolean)) => text.parse::<bool>().ok().map(Value::Bool),
            _ => None,
        };
        let value = parsed.unwrap_or_else(|| json!(text));
        if object.insert(key.to_string(), value).is_some() {
            return Err(refuse("each parameter supplied once"));
        }
    }
    req.parameters = Some(Value::Object(object));
    Ok(())
}

/// The refusal of a call by its role and grant in a role-checked domain
/// (`specs/ont/fn.md` R21), else the call's resolved role, when a grant
/// that applies lists the function; `roles_store` names the roles file
/// beside it.
pub(crate) fn grant_refusal(
    ctx: &Context,
    identity: &EngineIdentity,
    set: &SchemaSet,
    schema: &Schema,
    name: &str,
    roles_store: &Path,
) -> Result<Result<Option<String>, Refusal>, Failure> {
    let roles = RoleResolver::new(roles_store, &identity.principal, ctx.role.as_deref());
    match roles.resolve(schema) {
        Err(refusal) => Ok(Err(refusal)),
        Ok(role) => {
            let principal = Principal::bind_role(set, role)?;
            if principal.view().functions(&schema.domain).contains(name) {
                return Ok(Ok(role.map(str::to_string)));
            }
            let roles = holding_roles(schema, |g| g.functions.iter().any(|f| f == name));
            Ok(Err(not_granted(&roles)))
        }
    }
}

/// The read grant of a function of kind sql in a role-checked domain
/// (`specs/ont/fn.md` R40): every type of `types` (the types whose views
/// its text reads, [`ont_sql::types_read`]) must be read by an entry of
/// `view` in the schema's domain whose grant's scope is `{}`; the first
/// that is not, in name order, is `not_granted` with `object_type`. A
/// refusal, never a filter; outside a role-checked domain nothing is
/// checked.
pub(crate) fn select_granted(
    view: &GrantView,
    schema: &Schema,
    types: &BTreeSet<String>,
) -> Result<(), Refusal> {
    if !role_checked(schema) {
        return Ok(());
    }
    let readable: BTreeSet<&String> = view
        .entries
        .iter()
        .filter(|e| {
            e.domain == schema.domain
                && matches!(&e.scope, ont_core::Scope::Domain { keys, .. } if keys.is_empty())
        })
        .flat_map(|e| e.read.iter())
        .collect();
    match types.iter().find(|t| !readable.contains(t)) {
        Some(t) => {
            let roles = holding_roles(schema, |g| g.scope.is_empty() && g.read.contains(t));
            Err(not_granted(&roles).with("object_type", json!(t)))
        }
        None => Ok(()),
    }
}

fn unknown_function() -> Failure {
    Refusal::input(
        "unknown_function",
        "/name",
        "a function of a domain listed by describe",
    )
    .into()
}

/// The first condition on the program file that fails, else `Ok`.
pub fn program_condition(program: &str) -> Result<(), &'static str> {
    let path = Path::new(program);
    if !path.is_absolute() {
        return Err("not_absolute");
    }
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err("not_found"),
        Err(_) => return Err("not_accessible"),
    };
    if !meta.is_file() {
        return Err("not_regular_file");
    }
    if meta.permissions().mode() & 0o111 == 0
        || rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_err()
    {
        return Err("not_executable");
    }
    let real_uid = rustix::process::getuid().as_raw();
    if meta.uid() != 0 && meta.uid() != real_uid {
        return Err("owner_not_trusted");
    }
    if meta.mode() & 0o022 != 0 {
        return Err("writable_by_group_or_others");
    }
    Ok(())
}

/// The program's whole environment: `PATH`, `HOME` and `LANG` (the caller's
/// values, else defaults), the store (`ONT_FN_STORE`, or `ONT_FN_SQL_STORE`
/// on the second core), the function's name, read only.
fn environment(
    store_var: &'static str,
    store: &Path,
    name: &str,
) -> Vec<(&'static str, std::ffi::OsString)> {
    let inherited = |key: &str, default: &str| {
        std::env::var_os(key)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| default.into())
    };
    vec![
        ("PATH", inherited("PATH", DEFAULT_PATH)),
        ("HOME", inherited("HOME", "/")),
        ("LANG", inherited("LANG", "C.UTF-8")),
        (store_var, store.as_os_str().to_owned()),
        ("ONT_FN_NAME", name.into()),
        (READ_ONLY_ENV, "1".into()),
    ]
}

fn set_nonblocking(fd: impl AsFd) -> std::io::Result<()> {
    let flags = rustix::fs::fcntl_getfl(&fd)?;
    rustix::fs::fcntl_setfl(&fd, flags | rustix::fs::OFlags::NONBLOCK)?;
    Ok(())
}

/// Kill the program's process group (the program is not reaped yet, so its
/// id still names the group) and reap the program.
fn kill_group(child: &mut Child) {
    let _ = rustix::process::kill_process_group(
        rustix::process::Pid::from_child(child),
        rustix::process::Signal::KILL,
    );
    let _ = child.kill();
    let _ = child.wait();
}

/// Read what is ready on `pipe` into `sink` (`None`: discard, count only).
/// Returns `Ok(true)` at end of file.
fn drain(
    pipe: &mut impl Read,
    buf: &mut [u8],
    sink: Option<&mut Vec<u8>>,
    count: &mut u64,
) -> std::io::Result<bool> {
    let mut sink = sink;
    loop {
        match pipe.read(buf) {
            Ok(0) => return Ok(true),
            Ok(n) => {
                *count += n as u64;
                if let Some(s) = sink.as_deref_mut() {
                    s.extend_from_slice(&buf[..n]);
                }
                // One read per readiness keeps the bound check timely.
                return Ok(false);
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(false),
            Err(e) => return Err(e),
        }
    }
}

/// Serve the program's pipes until it ends, its answer passes
/// `answer_bytes`, or `deadline` passes.
fn pump(
    child: &mut Child,
    input: &[u8],
    answer_bytes: u64,
    deadline: Instant,
) -> Result<Ended, Failure> {
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    for result in [
        stdin.as_ref().map(set_nonblocking),
        stdout.as_ref().map(set_nonblocking),
        stderr.as_ref().map(set_nonblocking),
    ]
    .into_iter()
    .flatten()
    {
        if result.is_err() {
            kill_group(child);
            return Err(Failure::Internal(internal!("function_pipe_failed")));
        }
    }
    let mut pending = input;
    let mut answer = Vec::new();
    let mut stderr_tail = Vec::new();
    let (mut answer_count, mut stderr_bytes) = (0u64, 0u64);
    let mut buf = vec![0u8; 65_536];
    while stdout.is_some() || stderr.is_some() {
        if pending.is_empty() {
            stdin = None;
        }
        let now = Instant::now();
        if now >= deadline {
            kill_group(child);
            return Ok(Ended::TimedOut);
        }
        let left = deadline - now;
        let timeout = Timespec {
            tv_sec: left.as_secs() as _,
            tv_nsec: left.subsec_nanos() as _,
        };
        let (write_ready, out_ready, err_ready) = {
            let mut fds = Vec::with_capacity(3);
            let mut slots = [usize::MAX; 3];
            if let Some(fd) = &stdin {
                slots[0] = fds.len();
                fds.push(PollFd::new(fd, PollFlags::OUT));
            }
            if let Some(fd) = &stdout {
                slots[1] = fds.len();
                fds.push(PollFd::new(fd, PollFlags::IN));
            }
            if let Some(fd) = &stderr {
                slots[2] = fds.len();
                fds.push(PollFd::new(fd, PollFlags::IN));
            }
            match poll(&mut fds, Some(&timeout)) {
                Ok(_) => {}
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => {
                    drop(fds);
                    kill_group(child);
                    return Err(Failure::Internal(internal!("function_poll_failed")));
                }
            }
            let ready = |slot: usize| slot != usize::MAX && !fds[slot].revents().is_empty();
            (ready(slots[0]), ready(slots[1]), ready(slots[2]))
        };
        if write_ready && let Some(pipe) = stdin.as_mut() {
            match pipe.write(pending) {
                Ok(n) => pending = &pending[n..],
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                // The program closed its standard input: nothing more to give.
                Err(_) => pending = &[],
            }
        }
        if out_ready && let Some(pipe) = stdout.as_mut() {
            match drain(pipe, &mut buf, Some(&mut answer), &mut answer_count) {
                Ok(true) => stdout = None,
                Ok(false) => {}
                Err(_) => stdout = None,
            }
            if answer_count > answer_bytes {
                kill_group(child);
                return Ok(Ended::TooLarge);
            }
        }
        if err_ready && let Some(pipe) = stderr.as_mut() {
            match drain(pipe, &mut buf, Some(&mut stderr_tail), &mut stderr_bytes) {
                Ok(true) | Err(_) => stderr = None,
                Ok(false) => {}
            }
            if stderr_tail.len() > STDERR_TAIL_BYTES {
                stderr_tail.drain(..stderr_tail.len() - STDERR_TAIL_BYTES);
            }
        }
    }
    drop(stdin);
    // Both outputs are closed: wait for the exit within the time left.
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return Ok(Ended::Exited {
                    status,
                    answer,
                    stderr_bytes,
                    stderr_tail,
                });
            }
            Ok(None) => {}
            Err(_) => {
                kill_group(child);
                return Err(Failure::Internal(internal!("function_wait_failed")));
            }
        }
        let now = Instant::now();
        if now >= deadline {
            kill_group(child);
            return Ok(Ended::TimedOut);
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(2)));
    }
}

/// The error of a program's last non-empty standard error line
/// (`specs/ont/fn.md` R33): from a JSON object of at most 4,096 compact bytes,
/// the strings `code`, `field` and `hint` of it, or of its member `error`;
/// none without a `code`. Nothing else the program wrote is relayed.
fn stderr_error(tail: &[u8]) -> Option<Value> {
    let line = tail.split(|b| *b == b'\n').rev().find(|l| !l.is_empty())?;
    let value: Value = serde_json::from_slice(line).ok()?;
    if value.to_string().len() > STDERR_TAIL_BYTES {
        return None;
    }
    let error = [Some(&value), value.get("error")]
        .into_iter()
        .flatten()
        .find(|v| v.get("code").is_some_and(Value::is_string))?;
    let kept: serde_json::Map<String, Value> = ["code", "field", "hint"]
        .into_iter()
        .filter_map(|k| {
            Some((
                k.to_string(),
                error.get(k).filter(|v| v.is_string())?.clone(),
            ))
        })
        .collect();
    Some(Value::Object(kept))
}

/// Run the function `req` names on the SQL store directory `ctx.store`.
pub fn call(ctx: &Context, req: &FnRequest) -> Result<Answer, Failure> {
    call_sql(ctx, req, &ctx.store)
}

/// Start the program of a function and read its answer within its bounds
/// (`specs/ont/fn.md` R7 to R13, R33); `store` is the store's variable and
/// path in its environment.
fn run_program(
    name: &str,
    domain: &str,
    def: &FunctionDef,
    parameters: &Value,
    store: (&'static str, &Path),
) -> Result<Answer, Failure> {
    let named = |r: Refusal| -> Failure {
        r.with("function", json!(name))
            .with("domain", json!(domain))
            .into()
    };
    if let Err(condition) = program_condition(&def.program) {
        return Err(named(
            Refusal::new("function_program_unusable").with("detail", json!(condition)),
        ));
    }
    let input = parameters.to_string().into_bytes();
    let start = Instant::now();
    let deadline = start + Duration::from_millis(def.timeout_ms);
    let mut child = match Command::new(&def.program)
        .env_clear()
        .envs(environment(store.0, store.1, name))
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
    {
        Ok(child) => child,
        Err(_) => {
            return Err(named(
                Refusal::new("function_program_unusable").with("detail", json!("start_failed")),
            ));
        }
    };
    let ended = pump(&mut child, &input, def.answer_bytes, deadline)?;
    let elapsed_ms = start.elapsed().as_millis() as u64;
    match ended {
        Ended::TimedOut => Err(named(
            Refusal::new("function_timeout").with("timeout_ms", json!(def.timeout_ms)),
        )),
        Ended::TooLarge => Err(named(
            Refusal::new("function_answer_too_large").with("answer_bytes", json!(def.answer_bytes)),
        )),
        Ended::Exited {
            status,
            stderr_bytes,
            stderr_tail,
            ..
        } if !status.success() => {
            let mut refusal = Refusal::new("function_failed").with(
                "detail",
                json!({"exit":status.code(),"stderr_bytes":stderr_bytes}),
            );
            if let Some(error) = stderr_error(&stderr_tail) {
                refusal = refusal.with("error", error);
            }
            Err(named(refusal))
        }
        Ended::Exited { answer, .. } => match serde_json::from_slice::<Value>(&answer) {
            Ok(answer) => Ok(Answer::Plain(json!({
                "function":name,
                "domain":domain,
                "answer":answer,
                "elapsed_ms":elapsed_ms
            }))),
            Err(_) => Err(named(
                Refusal::new("function_answer_not_json").with("bytes", json!(answer.len())),
            )),
        },
    }
}

/// Build the `fn_calls` row for one completed or refused call after `find`
/// (`specs/ont/fn.md` R32).
pub(crate) fn build_fn_call(
    ctx: &Context,
    identity: &EngineIdentity,
    req: &FnRequest,
    def: &FunctionDef,
    result: &Result<Answer, Failure>,
    elapsed_ms: u64,
    action_seq: Option<u64>,
) -> ont_sql::FnCall {
    let answer = match result {
        Ok(Answer::Plain(line)) => Ok(line.get("answer").cloned().unwrap_or(Value::Null)),
        Ok(_) => Err("store_failure".to_string()),
        Err(Failure::Refused(r)) => Err(r.code.to_string()),
        Err(Failure::Internal(i)) => Err(i.code.to_string()),
    };
    let text = match def.kind {
        FunctionKind::Sql => &def.sql,
        FunctionKind::Program => &def.program,
    };
    let parameters = req.parameters.clone().unwrap_or_else(|| json!({}));
    ont_sql::FnCall {
        function: req.name.clone(),
        kind: def.kind.as_str().to_string(),
        text_sha256: crate::sha256_hex(text.as_bytes()),
        actor: crate::action::actor_json(ctx, identity, &None, &None),
        called_at: ctx.now,
        parameters_sha256: crate::sha256_hex(
            crate::action::canonical_string(&parameters).as_bytes(),
        ),
        answer,
        elapsed_ms,
        action_seq,
    }
}

/// `ont --sql-store DIR fn NAME` (`specs/ont/fn.md` R28 to R32): the
/// function found among the store's domains, its grant checked with the
/// roles file `DIR/roles.json` (no `refusals.jsonl` line), its parameters
/// checked; kind sql runs its SELECT in one read snapshot of its domain's
/// file, kind program starts its program after a snapshot gave the last
/// applied action. Every answer or refusal after the find appends one
/// `fn_calls` row, unless the call is read only; a failed append leaves the
/// answer as it is.
pub fn call_sql(ctx: &Context, req: &FnRequest, dir: &Path) -> Result<Answer, Failure> {
    let store = crate::sql::open_read_only(dir)?;
    let set = store.schema_set().clone();
    let (domain, def) = find(&set, req)?;
    let found = Instant::now();
    // The actor of the row: the one identity this call uses.
    let identity = ctx.identity()?;
    let mut action_seq = None;
    let result = call_found_in(
        ctx,
        &identity,
        req,
        dir,
        &store,
        None,
        true,
        (&set, &domain, &def),
        &mut action_seq,
    );
    if !ctx.read_only {
        let call = build_fn_call(
            ctx,
            &identity,
            req,
            &def,
            &result,
            found.elapsed().as_millis() as u64,
            action_seq,
        );
        // The answer never depends on the append (R32, R42); skip silently on
        // EROFS/EACCES. On PostgreSQL ROW SHARE is taken on schema_installs.
        let _ = store.log_fn_calls(&domain, std::slice::from_ref(&call), false, || Ok(()));
    }
    result.map_err(|f| crate::usage::attach_command_hint(crate::usage::Command::Fn, f))
}

/// The call after the find: R21, R6, then the body of its kind. Shared by
/// `ont fn` (`shared_snapshot = None, allow_program = true`) and `ont read`
/// (`shared_snapshot = Some(&snap), allow_program = false`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn call_found_in(
    ctx: &Context,
    identity: &EngineIdentity,
    req: &FnRequest,
    dir: &Path,
    store: &crate::backend::Store,
    shared_snapshot: Option<&crate::backend::Snapshot>,
    allow_program: bool,
    (set, domain, def): (&SchemaSet, &str, &FunctionDef),
    action_seq: &mut Option<u64>,
) -> Result<Answer, Failure> {
    let named = |r: Refusal| -> Failure {
        r.with("function", json!(req.name))
            .with("domain", json!(domain))
            .into()
    };
    let Some(schema) = set.schema(domain) else {
        return Err(unknown_function());
    };
    let mut role = None;
    if role_checked(schema) {
        crate::action::check_actor_bounds(ctx, &None, &None)?;
        // The roles file is DIR/roles.json (`principal::roles_path` of a path in DIR).
        let roles_store = dir.join(crate::principal::ROLES_FILE);
        role =
            grant_refusal(ctx, identity, set, schema, &req.name, &roles_store)?.map_err(named)?;
    }
    let checked = check_parameters(schema, def, req)?;
    if !allow_program && def.kind == FunctionKind::Program {
        return Err(named(
            Refusal::new("function_kind_not_in_list").with("kind", json!("program")),
        ));
    }
    let start = Instant::now();
    let owned_snapshot = match shared_snapshot {
        Some(_) => None,
        None => Some(store.snapshot(domain).map_err(crate::sql::sql_err)?),
    };
    let snapshot = match (shared_snapshot, owned_snapshot.as_ref()) {
        (Some(s), _) => s,
        (None, Some(s)) => s,
        (None, None) => return Err(Failure::Internal(internal!("store_failure"))),
    };
    *action_seq = snapshot.last_applied_seq().map_err(crate::sql::sql_err)?;
    if def.kind == FunctionKind::Program {
        drop(owned_snapshot);
        return run_program(
            &req.name,
            domain,
            def,
            &json!(checked),
            ("ONT_FN_SQL_STORE", store.dir()),
        );
    }
    // The views the text reads, each read by a grant that applies to the
    // call's role (R40), before the SELECT runs.
    let types = snapshot
        .types_read(schema, def)
        .map_err(|r| named(select_refusal(r)))?;
    let principal = Principal::bind_role(set, role.as_deref())?;
    select_granted(principal.view(), schema, &types).map_err(named)?;
    let rows = snapshot.run_select(schema, def, &checked, ctx.now);
    drop(owned_snapshot);
    let answer = sql_function_answer(schema, def, rows).map_err(named)?;
    Ok(Answer::Plain(json!({
        "function":req.name,
        "domain":domain,
        "answer":answer,
        "elapsed_ms":start.elapsed().as_millis() as u64
    })))
}

/// The answer of a function of kind sql from the result of its SELECT
/// (`specs/ont/fn.md` R29, R30): a refusal of the SELECT, the rows built by
/// the declared `returns`, the type held, the bound on its bytes. A refusal
/// names neither the function nor its domain; `call_sql` and a call inside
/// an action (`specs/ont/action-sql.md` R22) each add their members.
pub(crate) fn sql_function_answer(
    schema: &Schema,
    def: &FunctionDef,
    rows: Result<SelectRows, SelectRefusal>,
) -> Result<Value, Refusal> {
    let rows = rows.map_err(select_refusal)?;
    let returns = def.returns.as_ref().ok_or_else(|| {
        Refusal::new("function_answer_invalid").with("detail", json!({"returns":null}))
    })?;
    let answer = sql_answer(schema, returns, &rows)
        .map_err(|detail| Refusal::new("function_answer_invalid").with("detail", detail))?;
    if let Err(violation) = schema.validate_value(returns, &answer) {
        return Err(Refusal::new("function_answer_invalid")
            .with("detail", json!({"violation":violation.code})));
    }
    if answer.to_string().len() as u64 > def.answer_bytes {
        return Err(
            Refusal::new("function_answer_too_large").with("answer_bytes", json!(def.answer_bytes))
        );
    }
    Ok(answer)
}

/// The refusal of a SELECT that gave no rows (`specs/ont/fn.md` R29).
pub(crate) fn select_refusal(refusal: SelectRefusal) -> Refusal {
    let sql_refused = |detail: Value| Refusal::new("function_sql_refused").with("detail", detail);
    match refusal {
        SelectRefusal::Denied { action, name } => sql_refused(json!({"denied":action,"name":name})),
        SelectRefusal::Prepare(message) => sql_refused(json!({"prepare":message})),
        SelectRefusal::Step(message) => sql_refused(json!({"step":message})),
        SelectRefusal::RowBound => {
            Refusal::new("function_row_bound").with("rows", json!(ont_sql::MAX_SELECT_ROWS))
        }
        SelectRefusal::StepBound => {
            Refusal::new("function_step_bound").with("steps", json!(ont_sql::MAX_SELECT_STEPS))
        }
    }
}

/// The scalar a type rests on: its own, or its value type's base; none for
/// a reference, an array or a struct.
fn scalar_base(schema: &Schema, ty: &PropertyType) -> Option<ScalarType> {
    match ty {
        PropertyType::Scalar(s) => Some(*s),
        PropertyType::ValueType(vt) => schema.value_types.get(&vt.value_type).map(|d| d.base),
        _ => None,
    }
}

/// The answer of a function of kind sql from its rows by its returned type
/// (`specs/ont/fn.md` R30); `Err` is the `detail` of
/// `function_answer_invalid`.
fn sql_answer(schema: &Schema, returns: &PropertyType, rows: &SelectRows) -> Result<Value, Value> {
    if let PropertyType::Array(element) = returns {
        let mut items = Vec::with_capacity(rows.rows.len());
        for row in &rows.rows {
            items.push(row_value(schema, &element.array, &rows.columns, row)?);
        }
        return Ok(Value::Array(items));
    }
    match rows.rows.as_slice() {
        [row] => row_value(schema, returns, &rows.columns, row),
        other => Err(json!({"rows":other.len()})),
    }
}

/// One row: an object of its columns for a struct type (NULL cells left
/// out), else its one column.
fn row_value(
    schema: &Schema,
    ty: &PropertyType,
    columns: &[String],
    row: &[SqlCell],
) -> Result<Value, Value> {
    if let PropertyType::Struct(st) = ty {
        let mut object = serde_json::Map::new();
        let mut seen = std::collections::BTreeSet::new();
        for (name, cell) in columns.iter().zip(row) {
            if !seen.insert(name.as_str()) {
                return Err(json!({"column":name}));
            }
            if *cell == SqlCell::Null {
                continue;
            }
            object.insert(
                name.clone(),
                cell_value(schema, st.struct_.get(name), name, cell)?,
            );
        }
        return Ok(Value::Object(object));
    }
    match (columns, row) {
        ([name], [cell]) => cell_value(schema, Some(ty), name, cell),
        _ => Err(json!({"columns":columns.len()})),
    }
}

/// One cell as the JSON value of its type (R30).
fn cell_value(
    schema: &Schema,
    ty: Option<&PropertyType>,
    column: &str,
    cell: &SqlCell,
) -> Result<Value, Value> {
    let invalid = || json!({"column":column});
    let base = ty.and_then(|t| scalar_base(schema, t));
    Ok(match cell {
        SqlCell::Null => Value::Null,
        SqlCell::Integer(i) if base == Some(ScalarType::Boolean) && (*i == 0 || *i == 1) => {
            Value::Bool(*i == 1)
        }
        SqlCell::Integer(i) => json!(i),
        SqlCell::Real(r) => serde_json::Number::from_f64(*r)
            .map(Value::Number)
            .ok_or_else(invalid)?,
        SqlCell::Text(text)
            if ty.is_some_and(|t| {
                matches!(
                    t,
                    PropertyType::Array(_) | PropertyType::Struct(_) | PropertyType::Ref(_)
                )
            }) =>
        {
            serde_json::from_str(text).map_err(|_| invalid())?
        }
        SqlCell::Text(text) => Value::String(text.clone()),
        SqlCell::Blob => return Err(invalid()),
    })
}
