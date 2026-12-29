//! The command line: argument parsing, stdin, and the only place where the
//! answer line, the exit code and the error text are built.
use crate::action::{
    ActionOptionsRequest, ApplyActionRequest, ApplyBatchRequest, ListActionsRequest,
    ValidateActionRequest,
};
use crate::index::IndexRequest;
use crate::schema::{CommitInstallRequest, InstallRequest};
use crate::{
    Answer, Context, DEFAULT_STORE, Failure, MAX_REQUEST, READ_ONLY_ENV, Refusal, TRUST_LIMIT,
    check_uid, read_only_refusal,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};

/// What the process prints and returns.
#[derive(Debug)]
pub struct Outcome {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}
impl Outcome {
    fn line(value: &Value, code: i32) -> Self {
        Self {
            stdout: format!("{value}\n"),
            stderr: String::new(),
            code,
        }
    }
}

/// Parse a strict JSON request of at most `MAX_REQUEST` bytes.
pub fn parse_request<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, Refusal> {
    crate::input::parse(bytes)
}

struct Cli {
    store: PathBuf,
    store_given: bool,
    /// `--sql-store DIR`: `get`, `search`, `around`, `aggregate`, `log`,
    /// `describe` and `render` read the second core, `backup` copies it,
    /// `action validate`, `action apply`, `action batch`, `scenario`, `fn`
    /// and `index` run on it.
    sql_store: Option<PathBuf>,
    now: Option<u64>,
    version: bool,
    help: bool,
    given_options: Vec<String>,
    source_repository: Option<String>,
    source_commit: Option<String>,
    from_checkout: Option<String>,
    from_commit: Option<String>,
    from_path: Option<String>,
    sources: Vec<String>,
    client: Option<String>,
    door_assertion_fd: Option<String>,
    bind: Option<String>,
    tailscale_socket: Option<String>,
    /// `--allow-host NAME:PORT`, repeatable (`specs/ont/serve.md` R18).
    allow_hosts: Vec<String>,
    command: Vec<String>,
    render_options: std::collections::BTreeMap<String, String>,
    render_args: std::collections::BTreeMap<String, String>,
    /// `--markdown`: `schema plan` answers its Markdown table.
    markdown: bool,
    /// `--full`: `action list` answers the full definitions.
    full: bool,
    /// `--accepted-by KEY`: the request that accepted the plan of a
    /// `schema install` on the second store core.
    accepted_by: Option<String>,
    /// Standard input is a terminal: a command that reads a JSON request
    /// from it is refused before the read (`specs/ont/cli.md` R16).
    stdin_terminal: bool,
    no_prune: bool,
    retire: crate::backup::RetireArgs,
    pg_ddl: crate::pg_ddl::PgDdlArgs,
}

impl Cli {
    /// The `ont-sql` directory this invocation targets:
    /// `--sql-store DIR`, `--store DIR`, or `DEFAULT_STORE`
    /// (`/var/lib/ontology-platform/ont/v2`).
    fn sql_dir(&self) -> &Path {
        self.sql_store.as_deref().unwrap_or(&self.store)
    }
}

/// Refuse explicit `--store` targeting the legacy default file
/// `/var/lib/ontology-platform/ont/ontology.sqlite` (`specs/ont/cli.md` R15).
fn check_legacy_default(cli: &Cli) -> Result<(), Failure> {
    if cli.store_given && crate::schema::is_legacy_default_store(&cli.store) {
        return Err(Refusal::new("store_format_old")
            .with("field", json!("--store"))
            .with("path", json!(cli.store.display().to_string()))
            .with(
                "hint",
                json!(
                    "The legacy single-file store format is no longer supported; use an ont-sql directory store (default /var/lib/ontology-platform/ont/v2)."
                ),
            )
            .into());
    }
    Ok(())
}

fn invalid_argument(argument: &str) -> Refusal {
    let rule = match crate::usage::option(argument) {
        Some("") | None => "a command/option combination listed by ont help".to_string(),
        Some(form) => {
            format!("requires {form}; use the option with its command listed by ont help")
        }
    };
    crate::usage::invalid(argument, &rule)
}

fn parse_args(args: &[String]) -> Result<Cli, Refusal> {
    let mut cli = Cli {
        store: PathBuf::from(DEFAULT_STORE),
        store_given: false,
        sql_store: None,
        now: None,
        version: false,
        help: false,
        given_options: Vec::new(),
        source_repository: None,
        source_commit: None,
        from_checkout: None,
        from_commit: None,
        from_path: None,
        sources: Vec::new(),
        client: None,
        door_assertion_fd: None,
        bind: None,
        tailscale_socket: None,
        allow_hosts: Vec::new(),
        command: Vec::new(),
        render_options: Default::default(),
        render_args: Default::default(),
        markdown: false,
        full: false,
        accepted_by: None,
        stdin_terminal: false,
        no_prune: false,
        retire: Default::default(),
        pg_ddl: Default::default(),
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg.starts_with("--") || arg == "-h" {
            if crate::usage::option(arg).is_none() {
                // An unknown token is not copied: it may contain a secret value.
                return Err(crate::usage::invalid(
                    arg.split('=').next().unwrap_or("option"),
                    "an option listed by ont help",
                ));
            }
            cli.given_options.push(arg.clone());
        }
        match arg.as_str() {
            "--store" => {
                cli.store = PathBuf::from(it.next().ok_or_else(|| invalid_argument("--store"))?);
                cli.store_given = true;
            }
            "--sql-store" => {
                let v = it.next().ok_or_else(|| invalid_argument("--sql-store"))?;
                if v.starts_with("--") {
                    return Err(invalid_argument("--sql-store"));
                }
                let p = PathBuf::from(v);
                cli.pg_ddl.sql_store = Some(p.clone());
                cli.sql_store = Some(p);
            }
            "--now" => {
                let v = it.next().ok_or_else(|| invalid_argument("--now"))?;
                cli.now =
                    Some(v.parse::<u64>().map_err(|_| {
                        crate::usage::invalid("--now", "an unsigned 64-bit integer")
                    })?);
            }
            "--source-repository" => {
                cli.source_repository = Some(
                    it.next()
                        .ok_or_else(|| invalid_argument("--source-repository"))?
                        .clone(),
                );
            }
            "--source-commit" => {
                cli.source_commit = Some(
                    it.next()
                        .ok_or_else(|| invalid_argument("--source-commit"))?
                        .clone(),
                );
            }
            "--from" => {
                cli.from_checkout =
                    Some(it.next().ok_or_else(|| invalid_argument("--from"))?.clone());
            }
            "--commit" => {
                cli.from_commit = Some(
                    it.next()
                        .ok_or_else(|| invalid_argument("--commit"))?
                        .clone(),
                );
            }
            "--path" => {
                cli.from_path = Some(it.next().ok_or_else(|| invalid_argument("--path"))?.clone());
            }
            "--source" => {
                cli.sources.push(
                    it.next()
                        .ok_or_else(|| invalid_argument("--source"))?
                        .clone(),
                );
            }
            "--client" => {
                cli.client = Some(
                    it.next()
                        .ok_or_else(|| invalid_argument("--client"))?
                        .clone(),
                );
            }
            "--door-assertion-fd" => {
                let value = it
                    .next()
                    .ok_or_else(|| invalid_argument("--door-assertion-fd"))?;
                if cli.door_assertion_fd.replace(value.clone()).is_some() {
                    return Err(crate::usage::invalid(
                        "--door-assertion-fd",
                        "option must occur only once",
                    ));
                }
            }
            "--bind" => {
                cli.bind = Some(it.next().ok_or_else(|| invalid_argument("--bind"))?.clone());
            }
            "--tailscale-socket" => {
                cli.tailscale_socket = Some(
                    it.next()
                        .ok_or_else(|| invalid_argument("--tailscale-socket"))?
                        .clone(),
                );
            }
            "--allow-host" => {
                cli.allow_hosts.push(
                    it.next()
                        .ok_or_else(|| invalid_argument("--allow-host"))?
                        .clone(),
                );
            }
            "--write" | "--check" | "--section" | "--preimage-dir" | "--expect-blocks" => {
                let value = it.next().ok_or_else(|| invalid_argument(arg))?;
                if cli
                    .render_options
                    .insert(arg.clone(), value.clone())
                    .is_some()
                {
                    return Err(crate::usage::invalid(arg, "option must occur only once"));
                }
            }
            "--arg" => {
                let value = it.next().ok_or_else(|| invalid_argument(arg))?;
                let (name, value) = value.split_once('=').ok_or_else(|| invalid_argument(arg))?;
                if cli.render_args.insert(name.into(), value.into()).is_some() {
                    return Err(crate::usage::invalid(
                        "--arg",
                        "NAME=VALUE with each NAME supplied once",
                    ));
                }
            }
            "--markdown" => cli.markdown = true,
            "--full" => cli.full = true,
            "--accepted-by" => {
                cli.accepted_by = Some(
                    it.next()
                        .ok_or_else(|| invalid_argument("--accepted-by"))?
                        .clone(),
                );
            }
            "--domain" => {
                let v = it.next().ok_or_else(|| invalid_argument("--domain"))?;
                if v.starts_with("--") {
                    return Err(invalid_argument("--domain"));
                }
                cli.pg_ddl.domain = Some(v.clone());
            }
            "--all-domains" => cli.pg_ddl.all_domains = true,
            "--pg-socket-dir" => {
                let v = it
                    .next()
                    .ok_or_else(|| invalid_argument("--pg-socket-dir"))?;
                if v.starts_with("--") {
                    return Err(invalid_argument("--pg-socket-dir"));
                }
                cli.pg_ddl.pg_socket_dir = Some(v.clone());
            }
            "--pg-port" => {
                let v = it.next().ok_or_else(|| invalid_argument("--pg-port"))?;
                let p =
                    v.parse::<u16>().ok().filter(|p| *p >= 1).ok_or_else(|| {
                        crate::usage::invalid("--pg-port", "integer in 1..=65535")
                    })?;
                cli.pg_ddl.pg_port = Some(p);
            }
            "--pg-database" => {
                let v = it.next().ok_or_else(|| invalid_argument("--pg-database"))?;
                if v.starts_with("--") {
                    return Err(invalid_argument("--pg-database"));
                }
                cli.pg_ddl.pg_database = Some(v.clone());
            }
            "--pg-user" => {
                let v = it.next().ok_or_else(|| invalid_argument("--pg-user"))?;
                if v.starts_with("--") {
                    return Err(invalid_argument("--pg-user"));
                }
                cli.pg_ddl.pg_user = Some(v.clone());
            }
            "--pg-schema" => {
                let v = it.next().ok_or_else(|| invalid_argument("--pg-schema"))?;
                if v.starts_with("--") {
                    return Err(invalid_argument("--pg-schema"));
                }
                cli.pg_ddl.pg_schema = Some(v.clone());
            }
            "--reader-role" => {
                let v = it.next().ok_or_else(|| invalid_argument("--reader-role"))?;
                if v.starts_with("--") {
                    return Err(invalid_argument("--reader-role"));
                }
                cli.pg_ddl.reader_role = Some(v.clone());
            }
            "--expect-legacy" => cli.pg_ddl.expect_legacy = true,
            "--mode" => {
                let v = it.next().ok_or_else(|| invalid_argument("--mode"))?;
                if !matches!(v.as_str(), "phased" | "atomic") {
                    return Err(crate::usage::invalid("--mode", "phased or atomic"));
                }
                cli.pg_ddl.mode = Some(v.clone());
            }
            "--batch-size" => {
                let v = it.next().ok_or_else(|| invalid_argument("--batch-size"))?;
                let n = v
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=5_000).contains(n))
                    .ok_or_else(|| crate::usage::invalid("--batch-size", "integer in 1..=5000"))?;
                cli.pg_ddl.batch_size = Some(n);
            }
            "--batch-sleep-ms" => {
                let v = it
                    .next()
                    .ok_or_else(|| invalid_argument("--batch-sleep-ms"))?;
                let n = v
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n <= 5_000)
                    .ok_or_else(|| {
                        crate::usage::invalid("--batch-sleep-ms", "integer in 0..=5000")
                    })?;
                cli.pg_ddl.batch_sleep_ms = Some(n);
            }
            "--verified-backup" => {
                let v = it
                    .next()
                    .ok_or_else(|| invalid_argument("--verified-backup"))?;
                if v.starts_with("--") {
                    return Err(invalid_argument("--verified-backup"));
                }
                cli.pg_ddl.verified_backup = Some(PathBuf::from(v));
            }
            "--allow-unverified-restore" => cli.pg_ddl.allow_unverified_restore = true,
            "--clear-rollback-hold" => cli.pg_ddl.clear_rollback_hold = true,
            "--lock-timeout-ms" => {
                let v = it
                    .next()
                    .ok_or_else(|| invalid_argument("--lock-timeout-ms"))?;
                let n = v
                    .parse::<u64>()
                    .ok()
                    .filter(|n| (100..=60_000).contains(n))
                    .ok_or_else(|| {
                        crate::usage::invalid("--lock-timeout-ms", "integer in 100..=60000")
                    })?;
                cli.pg_ddl.lock_timeout_ms = Some(n);
            }
            "--dry-run" => cli.pg_ddl.dry_run = true,
            "--target" => {
                let v = it.next().ok_or_else(|| invalid_argument("--target"))?;
                if v != "legacy-fields-v0" {
                    return Err(crate::usage::invalid("--target", "legacy-fields-v0"));
                }
                cli.pg_ddl.target = Some(v.clone());
            }
            "--reason" => {
                let v = it.next().ok_or_else(|| invalid_argument("--reason"))?;
                let parsed = ont_pg::RollbackReason::parse_cli(v)
                    .ok_or_else(|| crate::usage::invalid("--reason", "operator or pack-upgrade"))?;
                cli.pg_ddl.reason = Some(parsed);
            }
            "--drop-column" => cli.pg_ddl.drop_column = true,
            "--no-prune" => cli.no_prune = true,
            "--v2-dir" => {
                let v = it.next().ok_or_else(|| invalid_argument("--v2-dir"))?;
                if v.starts_with("--") {
                    return Err(invalid_argument("--v2-dir"));
                }
                cli.retire.v2_dir = Some(PathBuf::from(v));
            }
            "--academy-dir" => {
                let v = it.next().ok_or_else(|| invalid_argument("--academy-dir"))?;
                if v.starts_with("--") {
                    return Err(invalid_argument("--academy-dir"));
                }
                cli.retire.academy_dir = Some(PathBuf::from(v));
            }
            "--shim" => {
                let v = it.next().ok_or_else(|| invalid_argument("--shim"))?;
                if v.starts_with("--") {
                    return Err(invalid_argument("--shim"));
                }
                cli.retire.shim = Some(PathBuf::from(v));
            }
            "--tier2-dir" => {
                let v = it.next().ok_or_else(|| invalid_argument("--tier2-dir"))?;
                if v.starts_with("--") {
                    return Err(invalid_argument("--tier2-dir"));
                }
                cli.retire.tier2_dir = Some(PathBuf::from(v));
            }
            "--version" => cli.version = true,
            "--help" | "-h" => cli.help = true,
            _ if arg.starts_with("--") => return Err(invalid_argument(arg)),
            _ => cli.command.push(arg.clone()),
        }
    }
    Ok(cli)
}

pub(crate) fn now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether `command` reads a JSON request from standard input: the commands
/// whose usage has `stdin_json` true, `render` only in its form without
/// options or arguments (`specs/ont/cli.md` R16). `mcp` and `serve` are
/// answered before `dispatch`.
fn reads_request(cli: &Cli, command: crate::usage::Command) -> bool {
    use crate::usage::Command::*;
    match command {
        Describe | Get | Search | Around | Aggregate | Log | Read | ActionOptions
        | ActionValidate | ActionApply | ActionBatch | Scenario => true,
        ActionList | Fn => cli.command.len() < 3,
        Render => cli.render_options.is_empty() && cli.render_args.is_empty(),
        SchemaCheck | SchemaInstall | SchemaPlan | SchemaGen | Backup | BackupRetireStaleV2
        | Index | Mcp | Serve | PgCheckDdl | PgRefreshDdl | PgRollbackDdl | PgReconcileIndexes => {
            false
        }
    }
}

/// Refuse a non-whitespace body on standard input when arguments already
/// supply the command's inputs, reading only while `ready` says data is
/// available without waiting (`specs/ont/fn.md` R44, `specs/ont/action.md` R121).
/// Callers pairing `ready` with a descriptor poll must pass an unbuffered
/// reader so unread bytes stay on the descriptor; input written after `ready`
/// returns false is ignored.
fn check_no_body(mut stdin: impl Read, mut ready: impl FnMut() -> bool) -> Result<(), Refusal> {
    let mut buf = [0u8; 256];
    let mut seen = 0usize;
    while ready() {
        match stdin.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                if buf[..n].iter().any(|b| !b.is_ascii_whitespace()) || seen + n > MAX_REQUEST {
                    return Err(Refusal::input(
                        "invalid_request",
                        "",
                        "no standard input body when arguments are given",
                    ));
                }
                seen += n;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                return Err(Refusal::input(
                    "invalid_request",
                    "",
                    "no standard input body when arguments are given",
                ));
            }
        }
    }
    Ok(())
}

/// Read at most `max + 1` bytes; a longer request is refused.
fn read_request_limit(stdin: impl Read, max: usize) -> Result<Vec<u8>, Refusal> {
    let mut bytes = Vec::new();
    stdin
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| {
            Refusal::input(
                "invalid_request",
                "",
                &format!("readable JSON request of at most {max} bytes"),
            )
        })?;
    if bytes.len() > max {
        return Err(Refusal::input(
            "invalid_request",
            "",
            &format!("readable JSON request of at most {max} bytes"),
        ));
    }
    // Let typed parsing report the first required field for an empty request;
    // optional-only requests use their ordinary defaults.
    if bytes.iter().all(u8::is_ascii_whitespace) {
        bytes = b"{}".to_vec();
    }
    Ok(bytes)
}

/// Read at most `MAX_REQUEST + 1` bytes; a longer request is refused.
fn read_request(stdin: impl Read) -> Result<Vec<u8>, Refusal> {
    read_request_limit(stdin, MAX_REQUEST)
}

/// Run an operation that takes a JSON request on the store directory in `ctx.store`.
pub fn execute(op: Op, request: &[u8], ctx: &Context) -> Result<Answer, Failure> {
    execute_sql_served(op, request, ctx, &ctx.store)
}

/// `get`, `search`, `around`, `aggregate`, `log` and `describe` on the second
/// store core under `dir` (`specs/ont/read-sql.md` R2); any other operation
/// is `invalid_argument` at `--sql-store`.
pub fn execute_sql(op: Op, request: &[u8], ctx: &Context, dir: &Path) -> Result<Answer, Failure> {
    let (cmd, result) = match op {
        Op::Get => (
            crate::usage::Command::Get,
            crate::sql::get(ctx, request, dir),
        ),
        Op::Search => (
            crate::usage::Command::Search,
            crate::sql::search(ctx, request, dir),
        ),
        Op::Around => (
            crate::usage::Command::Around,
            crate::sql::around(ctx, request, dir),
        ),
        Op::Aggregate => (
            crate::usage::Command::Aggregate,
            crate::sql::aggregate(ctx, request, dir),
        ),
        Op::Log => (
            crate::usage::Command::Log,
            crate::sql::log(ctx, request, dir),
        ),
        Op::Describe => (
            crate::usage::Command::Describe,
            crate::sql::describe(ctx, request, dir),
        ),
        _ => {
            return Err(crate::usage::invalid(
                "--sql-store",
                "option must be used with its command listed by ont help",
            )
            .into());
        }
    };
    result.map_err(|f| crate::usage::attach_command_hint(cmd, f))
}

/// The operations of MCP's tools and of `ont serve`'s `/v1` reads and
/// `/v1/fn` on the second store core under `dir` (`specs/ont/mcp.md` R21,
/// `specs/ont/serve.md` R16): `Op::SetRead` by its `op` member as
/// [`execute`] does, to the second core's aggregate, around or search;
/// `Op::Index` to `index_sql`; `Op::Fn` to `function::call_sql` (fn.md R28
/// to R33); every other operation to [`execute_sql`], which still refuses
/// `Op::Index`.
pub(crate) fn execute_sql_served(
    op: Op,
    request: &[u8],
    ctx: &Context,
    dir: &Path,
) -> Result<Answer, Failure> {
    match op {
        Op::SetRead => {
            let value: Value = parse_request(request).map_err(|r| {
                crate::usage::attach_command_hint_refusal(crate::usage::Command::Search, r)
            })?;
            let (cmd, result) = match value.get("op").and_then(Value::as_str) {
                Some("aggregate") => (
                    crate::usage::Command::Aggregate,
                    crate::sql::aggregate(ctx, request, dir),
                ),
                Some("search_around") => (
                    crate::usage::Command::Around,
                    crate::sql::around(ctx, request, dir),
                ),
                _ => (
                    crate::usage::Command::Search,
                    crate::sql::search(ctx, request, dir),
                ),
            };
            result.map_err(|f| crate::usage::attach_command_hint(cmd, f))
        }
        Op::Index => IndexRequest::parse(request)
            .map_err(Failure::from)
            .and_then(|req| crate::index::index_sql(ctx, &req, dir))
            .map_err(|f| crate::usage::attach_command_hint(crate::usage::Command::Index, f)),
        Op::Fn => crate::function::FnRequest::parse(request)
            .map_err(Failure::from)
            .and_then(|req| crate::function::call_sql(ctx, &req, dir))
            .map_err(|f| crate::usage::attach_command_hint(crate::usage::Command::Fn, f)),
        _ => execute_sql(op, request, ctx, dir),
    }
}

/// Take the member `role` out of an action request object before the
/// request struct parses the rest: the role is a [`Context`] member. A
/// request that is not a strict JSON object is returned unchanged, so its
/// parse refuses it as before; `null` is no role.
pub(crate) fn take_role(bytes: Vec<u8>) -> Result<(Vec<u8>, Option<String>), Refusal> {
    let Ok(Value::Object(mut object)) = parse_request::<Value>(&bytes) else {
        return Ok((bytes, None));
    };
    let role = match object.remove("role") {
        None => return Ok((bytes, None)),
        Some(Value::Null) => None,
        Some(Value::String(role)) => Some(role),
        Some(_) => return Err(crate::action::invalid_actor_field("/role")),
    };
    Ok((Value::Object(object).to_string().into_bytes(), role))
}

/// `validate`, `apply` and `batch` with the request's `role` (else the context's).
fn action_request(stdin: impl Read, ctx: &Context) -> Result<(Vec<u8>, Context), Failure> {
    let (bytes, role) = take_role(read_request(stdin)?)?;
    let mut ctx = ctx.clone();
    ctx.role = role.or(ctx.role);
    Ok((bytes, ctx))
}

/// An operation that takes a JSON request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Describe,
    Get,
    Search,
    Around,
    Aggregate,
    SetRead,
    Index,
    Log,
    /// `ont_fn`: the request is `{"name", "domain"?, "parameters"?}`.
    Fn,
}

/// Whether the command writes to a store, installs or writes a file: each
/// is refused `read_only_call` inside a function's program.
fn writes(cli: &Cli) -> bool {
    use crate::usage::Command::*;
    match crate::usage::resolve(&cli.command) {
        Ok(
            SchemaInstall | Backup | BackupRetireStaleV2 | Index | ActionApply | ActionBatch
            | Scenario | Serve,
        ) => true,
        Ok(Render) => cli.render_options.contains_key("--write"),
        _ => false,
    }
}

/// Every option given must be one the command takes.
fn check_options(cli: &Cli, command: crate::usage::Command) -> Result<(), Refusal> {
    match cli
        .given_options
        .iter()
        .find(|option| !crate::usage::allows(command, option))
    {
        Some(option) => Err(crate::usage::invalid(
            option,
            "option must be used with its command listed by ont help",
        )),
        None => Ok(()),
    }
}

fn dispatch(
    cli: &Cli,
    stdin: impl Read,
    stdin_ready: impl FnMut() -> bool,
    ctx: &Context,
) -> Result<Answer, Failure> {
    let command = crate::usage::resolve(&cli.command)?;
    dispatch_command(cli, command, stdin, stdin_ready, ctx)
        .map_err(|f| crate::usage::attach_command_hint(command, f))
}

fn dispatch_command(
    cli: &Cli,
    command: crate::usage::Command,
    stdin: impl Read,
    stdin_ready: impl FnMut() -> bool,
    ctx: &Context,
) -> Result<Answer, Failure> {
    check_options(cli, command)?;
    check_legacy_default(cli)?;
    if cli.stdin_terminal && reads_request(cli, command) {
        return Err(Refusal::input(
            "invalid_request",
            "",
            "a JSON request on standard input, not a terminal",
        )
        .into());
    }
    let dir = cli.sql_dir();
    let is_file_install = command == crate::usage::Command::SchemaInstall && cli.command.len() == 3;
    let is_commit_install =
        command == crate::usage::Command::SchemaInstall && cli.command.len() == 2;
    let from_option = if cli.from_checkout.is_some() {
        Some("--from")
    } else if cli.from_commit.is_some() {
        Some("--commit")
    } else if cli.from_path.is_some() {
        Some("--path")
    } else {
        None
    };
    if is_file_install && let Some(option) = from_option {
        return Err(crate::usage::invalid(
            option,
            "commit install options require schema install without FILE",
        )
        .into());
    }
    if is_commit_install && (cli.source_repository.is_some() || cli.source_commit.is_some()) {
        return Err(crate::usage::invalid(
            if cli.source_repository.is_some() {
                "--source-repository"
            } else {
                "--source-commit"
            },
            "provenance option requires schema install FILE, without --from",
        )
        .into());
    }
    use crate::usage::Command::*;
    let op = match command {
        Get => Op::Get,
        Search => Op::Search,
        Around => Op::Around,
        Aggregate => Op::Aggregate,
        Log => Op::Log,
        Describe => Op::Describe,
        Read => {
            let bytes = read_request_limit(stdin, crate::read_list::MAX_READ_LIST_BYTES)?;
            return crate::read_list::read_list(ctx, &bytes, dir);
        }
        Render => return render_command(cli, stdin, ctx, dir),
        Backup => return crate::sql::backup_with_options(ctx, dir, cli.no_prune),
        // Dedicated 4-phase `ont backup retire-stale-v2` subcommand.
        BackupRetireStaleV2 => {
            return crate::sql::retire_stale_v2(ctx, &cli.retire, cli.sql_store.as_deref());
        }
        SchemaCheck => {
            let file = Path::new(&cli.command[2]);
            let answer = crate::schema_sql::check(file, dir)?;
            crate::render::check_view_names_sql(file, dir)?;
            return Ok(answer);
        }
        SchemaPlan => {
            let file = cli.command.get(2).ok_or_else(|| invalid_argument("FILE"))?;
            return crate::schema_sql::plan(Path::new(file), dir);
        }
        SchemaInstall => {
            let form = match cli.command.get(2) {
                Some(file) => crate::schema_sql::InstallForm::File(InstallRequest {
                    file: PathBuf::from(file),
                    source_repository: cli.source_repository.clone(),
                    source_commit: cli.source_commit.clone(),
                }),
                None => crate::schema_sql::InstallForm::Commit(commit_request(cli)?),
            };
            return crate::schema_sql::install(ctx, &form, cli.accepted_by.as_deref(), dir);
        }
        Index => {
            return crate::index::index_sql(
                ctx,
                &IndexRequest::parse(index_request(cli).to_string().as_bytes())?,
                dir,
            );
        }
        ActionList => {
            let name = cli.command.get(2).map(String::as_str);
            let req = if name.is_some() {
                check_no_body(stdin, stdin_ready)?;
                ListActionsRequest::parse(b"{}")?
            } else {
                ListActionsRequest::parse(&read_request(stdin)?)?
            };
            let answer = crate::action::list_actions_sql(ctx, &req, dir)?;
            return narrow_actions(answer, name, cli.full);
        }
        ActionOptions => {
            let (request, ctx) = action_request(stdin, ctx)?;
            return crate::action::action_options_sql(
                &ctx,
                &ActionOptionsRequest::parse(&request)?,
                dir,
            );
        }
        ActionValidate => {
            let (request, ctx) = action_request(stdin, ctx)?;
            return crate::action::validate_action_sql(
                &ctx,
                &ValidateActionRequest::parse(&request)?,
                dir,
            );
        }
        ActionApply => {
            let (request, ctx) = action_request(stdin, ctx)?;
            return crate::action::apply_action_sql(
                &ctx,
                &ApplyActionRequest::parse(&request)?,
                dir,
            );
        }
        ActionBatch => {
            let (request, ctx) = action_request(stdin, ctx)?;
            return crate::action::apply_batch_sql(&ctx, &ApplyBatchRequest::parse(&request)?, dir);
        }
        Scenario => {
            let (request, ctx) = action_request(stdin, ctx)?;
            return crate::scenario::run_scenario_sql(
                &ctx,
                &crate::scenario::ScenarioRequest::parse(&request)?,
                dir,
            );
        }
        Fn => {
            let pairs = cli.command.get(2..).unwrap_or_default();
            let input = if !pairs.is_empty() {
                check_no_body(stdin, stdin_ready)?;
                b"{}".to_vec()
            } else {
                read_request(stdin)?
            };
            let mut request = crate::function::FnRequest::parse_stdin(&cli.command[1], &input)?;
            if !pairs.is_empty() {
                crate::function::add_arguments(&mut request, pairs, dir)?;
            }
            return crate::function::call_sql(ctx, &request, dir);
        }
        PgCheckDdl => return crate::pg_ddl::run_check(&cli.pg_ddl),
        PgRefreshDdl => return crate::pg_ddl::run_refresh(&cli.pg_ddl),
        PgRollbackDdl => return crate::pg_ddl::run_rollback(&cli.pg_ddl),
        PgReconcileIndexes => return crate::pg_ddl::run_reconcile_indexes(&cli.pg_ddl),
        // `run` answers these three before `dispatch`.
        SchemaGen | Mcp | Serve => return Err(invalid_argument("command").into()),
    };
    execute_sql(op, &read_request(stdin)?, ctx, dir)
}

/// The answer of the command `action list` (`specs/ont/action.md` R121): with
/// a NAME the full definitions of that action, with `--full` every one, else
/// the domain, name and first description line of each.
fn narrow_actions(mut answer: Answer, name: Option<&str>, full: bool) -> Result<Answer, Failure> {
    let Answer::Enveloped { result, .. } = &mut answer else {
        return Ok(answer);
    };
    let Some(actions) = result.get_mut("actions").and_then(Value::as_array_mut) else {
        return Ok(answer);
    };
    if let Some(name) = name {
        actions.retain(|a| a["name"] == name);
        if actions.is_empty() {
            return Err(Refusal::input(
                "unknown_action",
                "NAME",
                "an installed action type; use action list",
            )
            .into());
        }
    } else if !full {
        for action in actions {
            let line = action["description"]
                .as_str()
                .and_then(|d| d.lines().next());
            *action = json!({"domain":action["domain"],"name":action["name"],"description":line});
        }
    }
    Ok(answer)
}

/// The request of `schema install --from CHECKOUT --commit SHA --path PATH`;
/// a missing option is `invalid_argument` at it.
fn commit_request(cli: &Cli) -> Result<CommitInstallRequest, Refusal> {
    let (Some(checkout), Some(commit), Some(path)) = (
        cli.from_checkout.clone(),
        cli.from_commit.clone(),
        cli.from_path.clone(),
    ) else {
        let missing = if cli.from_checkout.is_none() {
            "--from"
        } else if cli.from_commit.is_none() {
            "--commit"
        } else {
            "--path"
        };
        return Err(crate::usage::invalid(
            missing,
            "schema install from a commit requires --from CHECKOUT, --commit SHA and --path PATH",
        ));
    };
    Ok(CommitInstallRequest {
        checkout: PathBuf::from(checkout),
        commit,
        path,
    })
}

/// The request of `index` from its options: `--source NAME`, repeated.
fn index_request(cli: &Cli) -> Value {
    if cli.sources.is_empty() {
        json!({"op":"index"})
    } else {
        json!({"op":"index","sources":cli.sources})
    }
}

fn envelope(
    pins: &std::collections::BTreeMap<String, ont_core::schema::SchemaPin>,
    revision: u64,
    result: Value,
    now: u64,
    status: &str,
    code: i32,
) -> Outcome {
    let schema: Map<String, Value> = pins
        .iter()
        .map(|(d, p)| (d.clone(), json!({"version":p.version,"sha256":p.sha256})))
        .collect();
    Outcome::line(
        &json!({
            "status":status,
            "authorization_revision":revision,
            "now":now,
            "schema":schema,
            "trust_limit":TRUST_LIMIT,
            "result":result
        }),
        code,
    )
}

/// The bytes of the line [`render`] prints for an `ok` enveloped answer, its
/// newline included (`specs/ont/read-sql.md` R41 measures describe by it).
pub(crate) fn enveloped_bytes(
    pins: &std::collections::BTreeMap<String, ont_core::schema::SchemaPin>,
    revision: u64,
    result: Value,
    now: u64,
) -> usize {
    envelope(pins, revision, result, now, "ok", 0).stdout.len()
}

pub(crate) fn render(result: Result<Answer, Failure>, now: u64) -> Outcome {
    match result {
        Ok(Answer::Plain(value)) => Outcome::line(&value, 0),
        Ok(Answer::Enveloped {
            pins,
            revision,
            result,
        }) => envelope(&pins, revision, result, now, "ok", 0),
        Ok(Answer::Failed {
            pins,
            revision,
            result,
        }) => envelope(&pins, revision, result, now, "source_failed", 2),
        Err(Failure::Refused(refusal)) => {
            let refusal = crate::refusal::ensure_hint(refusal);
            let mut body = Map::new();
            body.insert("status".into(), json!("refused"));
            body.insert("code".into(), json!(refusal.code));
            body.extend(refusal.extra);
            Outcome::line(&Value::Object(body), 2)
        }
        Err(Failure::Internal(i)) => Outcome {
            stdout: String::new(),
            stderr: match i.code {
                "store_commit_unknown" => format!(
                    "{}@{}:{}: the commit may be recorded; repeat with the same request_id, or look in ont log\n",
                    i.code, i.file, i.line
                ),
                _ => format!("{}@{}:{}\n", i.code, i.file, i.line),
            },
            code: 1,
        },
    }
}

/// Run one command. Exit 0 ok, 2 refused (input, admission, busy store),
/// 1 internal (a damaged or foreign store, an I/O failure). Standard input
/// is taken as no terminal; the binary calls [`run_from`].
pub fn run(args: &[String], stdin: impl Read, real_uid: u32, effective_uid: u32) -> Outcome {
    run_from(args, stdin, false, real_uid, effective_uid)
}

/// [`run`] with whether standard input is a terminal: a command that reads
/// a JSON request from it is then refused `invalid_request` at once instead
/// of waiting on the terminal (`specs/ont/cli.md` R16).
pub fn run_from(
    args: &[String],
    stdin: impl Read,
    stdin_terminal: bool,
    real_uid: u32,
    effective_uid: u32,
) -> Outcome {
    run_from_ready(
        args,
        stdin,
        stdin_terminal,
        || !stdin_terminal,
        real_uid,
        effective_uid,
    )
}

/// [`run_from`] with a non-blocking readiness probe for standard input, used
/// by the binary so `fn NAME key=value` and `action list NAME` refuse a ready
/// body without waiting on an open pipe (`specs/ont/fn.md` R44).
pub fn run_from_ready(
    args: &[String],
    stdin: impl Read,
    stdin_terminal: bool,
    stdin_ready: impl FnMut() -> bool,
    real_uid: u32,
    effective_uid: u32,
) -> Outcome {
    let mut cli = match parse_args(args) {
        Ok(c) => c,
        Err(r) => return render(Err(r.into()), 0),
    };
    cli.stdin_terminal = stdin_terminal;
    if cli.help || cli.command.first().is_some_and(|c| c == "help") {
        let words = if cli.command.first().is_some_and(|c| c == "help") {
            &cli.command[1..]
        } else {
            &cli.command[..]
        };
        return render(
            crate::usage::help(words)
                .map(Answer::Plain)
                .map_err(Failure::from),
            0,
        );
    }
    if cli.version && cli.command.is_empty() {
        return Outcome {
            stdout: format!(
                "ont {} {}\n",
                env!("CARGO_PKG_VERSION"),
                env!("ONT_BUILD_REVISION")
            ),
            stderr: String::new(),
            code: 0,
        };
    }
    // Read once: inside a function's program `ont` only reads. A writing
    // command is refused here, before the uid check.
    let read_only = std::env::var_os(READ_ONLY_ENV).is_some_and(|v| v == "1");
    if read_only && writes(&cli) {
        return render(Err(read_only_refusal().into()), 0);
    }
    if cli.store_given && cli.sql_store.is_some() {
        let mut r = crate::usage::invalid(
            "--sql-store",
            "use --store PATH or --sql-store DIR, not both",
        );
        if let Ok(cmd) = crate::usage::resolve(&cli.command) {
            r = crate::usage::attach_command_hint_refusal(cmd, r);
        }
        return render(Err(r.into()), 0);
    }
    if cli.now.is_some()
        && let Ok(cmd) = crate::usage::resolve(&cli.command)
        && !crate::usage::allows(cmd, "--now")
    {
        return render(
            Err(crate::usage::attach_command_hint_refusal(
                cmd,
                crate::usage::invalid(
                    "--now",
                    "option must be used with its command listed by ont help",
                ),
            )
            .into()),
            0,
        );
    }
    if cli.now.is_some() && !cli.store_given && cli.sql_store.is_none() {
        return render(
            Err(Refusal::input(
                "now_requires_store",
                "--store",
                "must be explicitly supplied when --now is used",
            )
            .into()),
            0,
        );
    }
    // The host's default store keeps the real clock: `--now` is for a store
    // of a test or a rehearsal, so it is refused there by any spelling.
    let explicit_store = if cli.store_given {
        Some(cli.store.as_path())
    } else {
        cli.sql_store.as_deref()
    };
    if cli.now.is_some() && explicit_store.is_some_and(crate::schema::install_requires_commit) {
        return render(
            Err(Refusal::input(
                "now_at_default_store",
                "--now",
                "not allowed when --store names the default store",
            )
            .into()),
            0,
        );
    }
    // `schema gen` binds no principal (R24 of `specs/ont/schema-language.md`):
    // no uid check, no store, no standard input, and nothing but its text out.
    if crate::usage::resolve(&cli.command).is_ok_and(|c| c == crate::usage::Command::SchemaGen) {
        return run_gen(&cli);
    }
    if let Err(code) = check_uid(real_uid, effective_uid) {
        if cli.door_assertion_fd.is_some() {
            return render(
                Err(crate::principal::door_not_admitted("not_root").into()),
                0,
            );
        }
        return render(Err(Refusal::new(code).into()), 0);
    }
    if crate::usage::resolve(&cli.command).is_ok_and(|c| c == crate::usage::Command::Mcp) {
        return run_mcp(&cli, stdin, read_only);
    }
    if crate::usage::resolve(&cli.command).is_ok_and(|c| c == crate::usage::Command::Serve) {
        return run_serve(&cli);
    }
    let now = cli.now.unwrap_or_else(now_seconds);
    let resolved_cmd = crate::usage::resolve(&cli.command).ok();
    let is_action_cmd = resolved_cmd.is_some_and(|c| {
        matches!(
            c,
            crate::usage::Command::ActionList
                | crate::usage::Command::ActionOptions
                | crate::usage::Command::ActionValidate
                | crate::usage::Command::ActionApply
                | crate::usage::Command::ActionBatch
                | crate::usage::Command::Scenario
        )
    });
    let client = if is_action_cmd {
        match cli.client.as_deref() {
            None => "cli".to_string(),
            Some(c) if crate::mcp::valid_client(c) => c.to_string(),
            Some(_) => {
                let mut r = Refusal::input(
                    "invalid_request",
                    "--client",
                    "1 to 32 ASCII characters: lowercase letter or digit first; then lowercase letters, digits, or hyphen",
                );
                if let Some(cmd) = resolved_cmd {
                    r = crate::usage::attach_command_hint_refusal(cmd, r);
                }
                return render(Err(r.into()), now);
            }
        }
    } else {
        "cli".to_string()
    };
    let mut ctx = Context::new(cli.sql_dir().to_path_buf(), now);
    ctx.read_only = read_only;
    ctx.client = client;
    ctx.agent = std::env::var("ONT_AGENT").ok().filter(|s| !s.is_empty());
    ctx.role = std::env::var("ONT_ROLE").ok().filter(|s| !s.is_empty());
    if let Some(fd) = cli.door_assertion_fd.as_deref() {
        if let Some(cmd) = resolved_cmd
            && let Err(r) = check_options(&cli, cmd)
        {
            return render(
                Err(crate::usage::attach_command_hint_refusal(cmd, r).into()),
                now,
            );
        }
        match crate::principal::read_door_assertion(fd) {
            Ok(identity) => ctx.door_identity = Some(identity),
            Err(f) => return render(Err(f), now),
        }
    }
    // `schema plan --markdown`: the table of the plan's answer; a refusal
    // stays the JSON line (`specs/ont/schema-plan.md` R12).
    if cli.markdown
        && crate::usage::resolve(&cli.command).is_ok_and(|c| c == crate::usage::Command::SchemaPlan)
    {
        return match dispatch(&cli, stdin, stdin_ready, &ctx) {
            Ok(Answer::Plain(plan)) => Outcome {
                stdout: crate::schema_sql::plan_markdown(&plan),
                stderr: String::new(),
                code: 0,
            },
            other => render(other, now),
        };
    }
    render(dispatch(&cli, stdin, stdin_ready, &ctx), now)
}

/// `ont render` in its three forms on the SQL store core under `dir`
/// (`specs/ont/read-sql.md` R24).
fn render_command(
    cli: &Cli,
    stdin: impl Read,
    ctx: &Context,
    dir: &Path,
) -> Result<Answer, Failure> {
    use crate::render::{RenderRequest, write_file_in};
    let opts = &cli.render_options;
    if opts.is_empty() && cli.render_args.is_empty() {
        return crate::render::render_in(ctx, &RenderRequest::parse(&read_request(stdin)?)?, dir);
    }
    if (opts.len() == 1 || (opts.len() == 2 && opts.contains_key("--expect-blocks")))
        && cli.render_args.is_empty()
        && let Some(file) = opts.get("--check")
    {
        let expected = opts
            .get("--expect-blocks")
            .map(|n| {
                n.parse::<usize>().map_err(|_| {
                    crate::usage::invalid("--expect-blocks", "an unsigned integer fitting usize")
                })
            })
            .transpose()?;
        return crate::render::check_file_count_in(ctx, std::path::Path::new(file), expected, dir);
    }
    if opts.len() == 3
        && let (Some(file), Some(view), Some(preimage_dir)) = (
            opts.get("--write"),
            opts.get("--section"),
            opts.get("--preimage-dir"),
        )
    {
        return write_file_in(
            ctx,
            std::path::Path::new(file),
            &RenderRequest {
                op: None,
                view: view.clone(),
                args: cli.render_args.clone(),
            },
            std::path::Path::new(preimage_dir),
            dir,
        );
    }
    let missing = if opts.contains_key("--check") {
        "--check"
    } else if !opts.contains_key("--write") {
        "--write"
    } else if !opts.contains_key("--section") {
        "--section"
    } else {
        "--preimage-dir"
    };
    Err(crate::usage::invalid(missing, "use --check FILE [--expect-blocks N] alone, or --write FILE --section VIEW --preimage-dir DIR [--arg NAME=VALUE]...").into())
}

/// `ont schema gen FILE`: the text of `ont_gen::generate` for the bytes of
/// FILE on standard output, byte for byte (R13 of `specs/ont/gen.md`).
fn run_gen(cli: &Cli) -> Outcome {
    let result = check_options(cli, crate::usage::Command::SchemaGen)
        .map_err(Failure::from)
        .and_then(|()| crate::schema::generate_module(std::path::Path::new(&cli.command[2])))
        .map_err(|f| crate::usage::attach_command_hint(crate::usage::Command::SchemaGen, f));
    match result {
        Ok(text) => Outcome {
            stdout: text,
            stderr: String::new(),
            code: 0,
        },
        Err(failure) => render(Err(failure), 0),
    }
}

/// `ont mcp [--client <name>]`: the server loop of [`crate::mcp`] over `stdin`
/// and the process's standard output (the one subcommand that writes while it
/// runs). An explicit client name is checked before anything is read; absent
/// --client leaves attribution to initialize clientInfo.name.
fn run_mcp(cli: &Cli, stdin: impl Read, read_only: bool) -> Outcome {
    let mcp_err = |r: Refusal| {
        render(
            Err(crate::usage::attach_command_hint_refusal(crate::usage::Command::Mcp, r).into()),
            0,
        )
    };
    if let Some(option) = cli
        .given_options
        .iter()
        .find(|option| !crate::usage::allows(crate::usage::Command::Mcp, option))
    {
        return mcp_err(crate::usage::invalid(
            option,
            "option is not allowed with mcp; use ont mcp --help",
        ));
    }
    if let Err(failure) = check_legacy_default(cli) {
        return render(Err(failure), 0);
    }
    let client = match cli.client.as_deref() {
        None => "",
        Some(client) if crate::mcp::valid_client(client) => client,
        Some(_) => {
            return mcp_err(Refusal::input(
                "invalid_request",
                "--client",
                "1 to 32 ASCII characters: lowercase letter or digit first; then lowercase letters, digits, or hyphen",
            ));
        }
    };
    crate::mcp::install_panic_recorder();
    let dir = cli.sql_dir();
    let config = crate::mcp::Config {
        store: dir.to_path_buf(),
        now: cli.now,
        client: client.to_string(),
        read_only,
    };
    let mut out = std::io::stdout().lock();
    let served = crate::mcp::serve_sql(&config, dir, std::io::BufReader::new(stdin), &mut out);
    match served {
        Ok(_) => Outcome {
            stdout: String::new(),
            stderr: String::new(),
            code: 0,
        },
        Err(_) => render(Err(Failure::Internal(crate::internal!("mcp_io_failed"))), 0),
    }
}

/// `ont serve --bind ADDR:PORT [--tailscale-socket PATH] [--client NAME]`:
/// HTTP/1.1 tailnet server authenticated by Tailscale LocalAPI whois.
fn run_serve(cli: &Cli) -> Outcome {
    let serve_err = |r: Refusal| {
        render(
            Err(crate::usage::attach_command_hint_refusal(crate::usage::Command::Serve, r).into()),
            0,
        )
    };
    if let Err(r) = check_options(cli, crate::usage::Command::Serve) {
        return serve_err(r);
    }
    if let Err(failure) = check_legacy_default(cli) {
        return render(Err(failure), 0);
    }
    let Some(bind_raw) = cli.bind.as_deref() else {
        return serve_err(crate::usage::invalid(
            "--bind",
            "required ADDR:PORT on a Tailscale IP",
        ));
    };
    let Ok(addr) = bind_raw.parse::<std::net::SocketAddr>() else {
        return serve_err(crate::usage::invalid("--bind", "ADDR:PORT socket address"));
    };
    if !crate::serve::is_tailnet_ip(addr.ip()) {
        return render(
            Err(Refusal::input(
                "bind_not_tailnet",
                "--bind",
                "IP must be in Tailscale range 100.64.0.0/10 or fd7a:115c:a1e0::/48",
            )
            .into()),
            0,
        );
    }
    let socket_raw = cli
        .tailscale_socket
        .as_deref()
        .unwrap_or(crate::serve::DEFAULT_TAILSCALE_SOCKET);
    if socket_raw.is_empty()
        || socket_raw.as_bytes().contains(&0)
        || !std::path::Path::new(socket_raw).is_absolute()
    {
        return serve_err(crate::usage::invalid(
            "--tailscale-socket",
            "an absolute path without NUL",
        ));
    }
    if !cli.allow_hosts.iter().all(|host| {
        host.bytes().all(|b| b.is_ascii_graphic())
            && host
                .rsplit_once(':')
                .is_some_and(|(name, port)| !name.is_empty() && port.parse::<u16>().is_ok())
    }) {
        return serve_err(crate::usage::invalid(
            "--allow-host",
            "NAME:PORT without spaces",
        ));
    }
    let client = match cli.client.as_deref() {
        None => "",
        Some(client) if crate::mcp::valid_client(client) => client,
        Some(_) => {
            return serve_err(Refusal::input(
                "invalid_request",
                "--client",
                "1 to 32 ASCII characters: lowercase letter or digit first; then lowercase letters, digits, or hyphen",
            ));
        }
    };
    let dir = cli.sql_dir();
    if let Err(failure) = crate::sql::open(dir).map(drop) {
        return render(Err(failure), 0);
    }
    let Ok(listener) = std::net::TcpListener::bind(addr) else {
        return render(
            Err(Failure::Internal(crate::internal!("serve_bind_failed"))),
            0,
        );
    };
    crate::mcp::install_panic_recorder();
    let config = crate::serve::Config {
        store: dir.to_path_buf(),
        now: cli.now,
        client: client.to_string(),
        allowed_hosts: cli.allow_hosts.clone(),
    };
    let resolver: std::sync::Arc<dyn crate::serve::PeerIdentityResolver> =
        std::sync::Arc::new(crate::serve::TailscaleWhois::new(PathBuf::from(socket_raw)));
    let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let served =
        crate::serve::serve_listener_sql(listener, config, dir.to_path_buf(), resolver, shutdown);
    match served {
        Ok(()) => Outcome {
            stdout: String::new(),
            stderr: String::new(),
            code: 0,
        },
        Err(_) => render(
            Err(Failure::Internal(crate::internal!("serve_io_failed"))),
            0,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_documented_option_is_parsed_and_unknown_options_refuse() {
        for (name, form) in crate::usage::OPTIONS {
            let mut args = vec![name.to_string()];
            if !form.is_empty() {
                args.push(
                    match *name {
                        "--now" | "--expect-blocks" => "0",
                        "--door-assertion-fd" => "3",
                        "--arg" => "name=value",
                        "--pg-port" => "5432",
                        "--mode" => "phased",
                        "--batch-size" => "200",
                        "--batch-sleep-ms" => "0",
                        "--lock-timeout-ms" => "5000",
                        "--target" => "legacy-fields-v0",
                        "--reason" => "operator",
                        _ => "value",
                    }
                    .into(),
                );
            }
            assert!(parse_args(&args).is_ok(), "{name}");
        }
        assert!(parse_args(&["--unknown".into()]).is_err());
    }
    #[test]
    fn schema_check_keeps_single_hyphen_positional_file() {
        let args = ["schema", "check", "-schema.json"].map(str::to_string);
        assert_eq!(
            parse_args(&args)
                .unwrap_or_else(|e| panic!("{e:?}"))
                .command,
            args
        );
    }
    #[test]
    fn schema_install_keeps_single_hyphen_positional_file() {
        let args = ["schema", "install", "-schema.json"].map(str::to_string);
        assert_eq!(
            parse_args(&args)
                .unwrap_or_else(|e| panic!("{e:?}"))
                .command,
            args
        );
    }
    #[test]
    fn render_formats_store_commit_unknown_as_internal_beside_store_failure() {
        use crate::store_types::StoreRefusal;
        let fail = render(
            Err(crate::refusal::store_err(StoreRefusal::new(
                "store_failure",
            ))),
            0,
        );
        let unk = render(
            Err(crate::refusal::store_err(StoreRefusal::new(
                "store_commit_unknown",
            ))),
            0,
        );
        assert_eq!((fail.code, fail.stdout.is_empty()), (1, true));
        assert!(fail.stderr.starts_with("store_failure@"), "{}", fail.stderr);
        assert_eq!((unk.code, unk.stdout.is_empty()), (1, true));
        assert!(
            unk.stderr.starts_with("store_commit_unknown@"),
            "{}",
            unk.stderr
        );
        assert!(
            unk.stderr.contains("same request_id") && unk.stderr.contains("ont log"),
            "{}",
            unk.stderr
        );
        assert_eq!(unk.stderr.matches('\n').count(), 1);
        assert!(serde_json::from_str::<Value>(&unk.stderr).is_err());
    }
}
