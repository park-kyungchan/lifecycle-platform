//! The command line: argument parsing, stdin, and the only place where the
//! answer line, the exit code and the error text are built.
use crate::action::{
    ApplyActionRequest, ApplyBatchRequest, ListActionsRequest, ValidateActionRequest, apply_action,
    list_actions, validate_action,
};
use crate::backup::{BackupRequest, backup};
use crate::describe::{DescribeRequest, describe};
use crate::get::{GetRequest, get};
use crate::index::{IndexRequest, index};
use crate::log::{LogRequest, log};
use crate::schema::{
    CheckRequest, CommitInstallRequest, InstallRequest, check, install, install_commit,
};
use crate::search::{SearchRequest, search};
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
    bind: Option<String>,
    tailscale_socket: Option<String>,
    command: Vec<String>,
    render_options: std::collections::BTreeMap<String, String>,
    render_args: std::collections::BTreeMap<String, String>,
    /// `--markdown`: `schema plan` answers its Markdown table.
    markdown: bool,
    /// `--accepted-by KEY`: the request that accepted the plan of a
    /// `schema install` on the second store core.
    accepted_by: Option<String>,
}

impl Cli {
    /// The `ont-sql` directory this invocation targets:
    /// - `--sql-store DIR` always targets `DIR`.
    /// - Without `--store` or `--sql-store`, targets `DEFAULT_STORE`
    ///   (`/var/lib/ontology-platform/ont/v2`).
    /// - `--store PATH` where `PATH` is an existing real directory (not a
    ///   symbolic link) targets `PATH`, except `store convert` (which always
    ///   reads a legacy single-file store).
    /// - Explicit non-directory `--store PATH` stays on the legacy `ont-store`
    ///   core (except `LEGACY_DEFAULT_STORE`, which refuses `store_format_old`).
    fn effective_sql_dir(&self) -> Option<&Path> {
        if let Some(dir) = &self.sql_store {
            return Some(dir.as_path());
        }
        if crate::usage::resolve(&self.command)
            .is_ok_and(|c| c == crate::usage::Command::StoreConvert)
        {
            return None;
        }
        if !self.store_given {
            return Some(self.store.as_path());
        }
        if std::fs::symlink_metadata(&self.store).is_ok_and(|m| m.is_dir()) {
            return Some(self.store.as_path());
        }
        None
    }
}

/// Refuse explicit `--store` targeting the legacy default file
/// `/var/lib/ontology-platform/ont/ontology.sqlite` for every command other
/// than `store convert` (`specs/ont/cli.md` R15).
fn check_legacy_default(cli: &Cli, command: crate::usage::Command) -> Result<(), Failure> {
    if cli.store_given
        && command != crate::usage::Command::StoreConvert
        && crate::schema::is_legacy_default_store(&cli.store)
    {
        return Err(Refusal::new("store_format_old")
            .with("field", json!("--store"))
            .with("path", json!(cli.store.display().to_string()))
            .with(
                "hint",
                json!(
                    "Convert the legacy store with `ont --store PATH store convert DIR` and use the SQL store directory."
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
        bind: None,
        tailscale_socket: None,
        command: Vec::new(),
        render_options: Default::default(),
        render_args: Default::default(),
        markdown: false,
        accepted_by: None,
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
                cli.sql_store = Some(PathBuf::from(
                    it.next().ok_or_else(|| invalid_argument("--sql-store"))?,
                ));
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
            "--accepted-by" => {
                cli.accepted_by = Some(
                    it.next()
                        .ok_or_else(|| invalid_argument("--accepted-by"))?
                        .clone(),
                );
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

/// Read at most `MAX_REQUEST + 1` bytes; a longer request is refused.
fn read_request(stdin: impl Read) -> Result<Vec<u8>, Refusal> {
    let mut bytes = Vec::new();
    stdin
        .take(MAX_REQUEST as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| {
            Refusal::input(
                "invalid_request",
                "",
                "readable JSON request of at most 65536 bytes",
            )
        })?;
    if bytes.len() > MAX_REQUEST {
        return Err(Refusal::input(
            "invalid_request",
            "",
            "readable JSON request of at most 65536 bytes",
        ));
    }
    // Let typed parsing report the first required field for an empty request;
    // optional-only requests use their ordinary defaults.
    if bytes.iter().all(u8::is_ascii_whitespace) {
        bytes = b"{}".to_vec();
    }
    Ok(bytes)
}

/// The four operations that take a JSON request, by name: the one place that
/// maps a request to its typed `parse` and public operation function. The
/// subcommands and the MCP tools both come through here.
pub fn execute(op: Op, request: &[u8], ctx: &Context) -> Result<Answer, Failure> {
    match op {
        Op::Describe => describe(ctx, &DescribeRequest::parse(request)?),
        Op::Get => get(ctx, &GetRequest::parse(request)?),
        Op::Search => search(ctx, &SearchRequest::parse(request)?),
        Op::Aggregate => {
            crate::aggregate::aggregate(ctx, &crate::aggregate::AggregateRequest::parse(request)?)
        }
        Op::Around => crate::around::around(ctx, &crate::around::AroundRequest::parse(request)?),
        Op::SetRead => {
            let value: Value = parse_request(request)?;
            match value.get("op").and_then(Value::as_str) {
                Some("aggregate") => execute(Op::Aggregate, request, ctx),
                Some("search_around") => execute(Op::Around, request, ctx),
                _ => execute(Op::Search, request, ctx),
            }
        }
        Op::Index => index(ctx, &IndexRequest::parse(request)?),
        Op::Log => log(ctx, &LogRequest::parse(request)?),
        Op::Fn => crate::function::call(ctx, &crate::function::FnRequest::parse(request)?),
    }
}

/// `get`, `search`, `around`, `aggregate`, `log` and `describe` on the second
/// store core under `dir` (`specs/ont/read-sql.md` R2); any other operation
/// is `invalid_argument` at `--sql-store`.
pub fn execute_sql(op: Op, request: &[u8], ctx: &Context, dir: &Path) -> Result<Answer, Failure> {
    match op {
        Op::Get => crate::sql::get(ctx, request, dir),
        Op::Search => crate::sql::search(ctx, request, dir),
        Op::Around => crate::sql::around(ctx, request, dir),
        Op::Aggregate => crate::sql::aggregate(ctx, request, dir),
        Op::Log => crate::sql::log(ctx, request, dir),
        Op::Describe => crate::sql::describe(ctx, request, dir),
        _ => Err(crate::usage::invalid(
            "--sql-store",
            "option must be used with its command listed by ont help",
        )
        .into()),
    }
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
            let value: Value = parse_request(request)?;
            match value.get("op").and_then(Value::as_str) {
                Some("aggregate") => crate::sql::aggregate(ctx, request, dir),
                Some("search_around") => crate::sql::around(ctx, request, dir),
                _ => crate::sql::search(ctx, request, dir),
            }
        }
        Op::Index => crate::index::index_sql(ctx, &IndexRequest::parse(request)?, dir),
        Op::Fn => crate::function::call_sql(ctx, &crate::function::FnRequest::parse(request)?, dir),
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
            SchemaInstall | Backup | StoreConvert | Index | ActionApply | ActionBatch | Scenario
            | Serve,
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

fn dispatch(cli: &Cli, stdin: impl Read, ctx: &Context) -> Result<Answer, Failure> {
    let command = crate::usage::resolve(&cli.command)?;
    check_options(cli, command)?;
    check_legacy_default(cli, command)?;
    let sql_dir = cli.effective_sql_dir();
    // `schema plan`, `--accepted-by` and `--markdown` need the SQL store core
    // (`specs/ont/schema-plan.md` R16).
    if sql_dir.is_none() {
        let needs = if cli.accepted_by.is_some() {
            Some("--accepted-by")
        } else if cli.markdown {
            Some("--markdown")
        } else if command == crate::usage::Command::SchemaPlan {
            Some("--sql-store")
        } else {
            None
        };
        if let Some(option) = needs {
            return Err(crate::usage::invalid(
                option,
                "schema plan, --accepted-by and --markdown take --sql-store DIR",
            )
            .into());
        }
    }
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
    if let Some(dir) = sql_dir {
        let op = match command {
            Get => Op::Get,
            Search => Op::Search,
            Around => Op::Around,
            Aggregate => Op::Aggregate,
            Log => Op::Log,
            Describe => Op::Describe,
            Render => return render_command(cli, stdin, ctx, Some(dir)),
            Backup => return crate::sql::backup(ctx, dir),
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
                return crate::action::list_actions_sql(
                    ctx,
                    &ListActionsRequest::parse(&read_request(stdin)?)?,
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
                return crate::action::apply_batch_sql(
                    &ctx,
                    &ApplyBatchRequest::parse(&request)?,
                    dir,
                );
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
                return crate::function::call_sql(
                    ctx,
                    &crate::function::FnRequest::parse_stdin(
                        &cli.command[1],
                        &read_request(stdin)?,
                    )?,
                    dir,
                );
            }
            // `check_options` refused every other command above.
            _ => return Err(invalid_argument("--sql-store").into()),
        };
        return execute_sql(op, &read_request(stdin)?, ctx, dir);
    }
    match command {
        SchemaCheck => {
            let file = &cli.command[2];
            let answer = check(
                ctx,
                &CheckRequest {
                    file: PathBuf::from(file),
                },
            )?;
            crate::render::check_view_names(ctx, std::path::Path::new(file))?;
            Ok(answer)
        }
        SchemaInstall if cli.command.len() == 3 => install(
            ctx,
            &InstallRequest {
                file: PathBuf::from(&cli.command[2]),
                source_repository: cli.source_repository.clone(),
                source_commit: cli.source_commit.clone(),
            },
        ),
        SchemaInstall => install_commit(ctx, &commit_request(cli)?),
        Describe => execute(Op::Describe, &read_request(stdin)?, ctx),
        Get => execute(Op::Get, &read_request(stdin)?, ctx),
        Backup => backup(ctx, &BackupRequest::default()),
        StoreConvert => {
            if !cli.store_given {
                return Err(crate::usage::invalid(
                    "--store",
                    "store convert requires --store PATH, a copy of the store",
                )
                .into());
            }
            let Some(target) = cli.command.get(2) else {
                return Err(invalid_argument("DIR").into());
            };
            crate::convert::convert(
                ctx,
                &crate::convert::ConvertRequest {
                    target: PathBuf::from(target),
                },
            )
        }
        Index => execute(Op::Index, index_request(cli).to_string().as_bytes(), ctx),
        Search => execute(Op::Search, &read_request(stdin)?, ctx),
        Aggregate => execute(Op::Aggregate, &read_request(stdin)?, ctx),
        Around => execute(Op::Around, &read_request(stdin)?, ctx),
        Log => execute(Op::Log, &read_request(stdin)?, ctx),
        Render => render_command(cli, stdin, ctx, None),
        ActionList => list_actions(ctx, &ListActionsRequest::parse(&read_request(stdin)?)?),
        ActionValidate => {
            let (request, ctx) = action_request(stdin, ctx)?;
            validate_action(&ctx, &ValidateActionRequest::parse(&request)?)
        }
        ActionApply => {
            let (request, ctx) = action_request(stdin, ctx)?;
            apply_action(&ctx, &ApplyActionRequest::parse(&request)?)
        }
        // The batch runs on the second core only (`specs/ont/action-sql.md` R13).
        ActionBatch => {
            Err(crate::usage::invalid("--sql-store", "action batch takes --sql-store DIR").into())
        }
        // A scenario runs on the second core only (`specs/ont/scenario.md` R1).
        Scenario => {
            Err(crate::usage::invalid("--sql-store", "scenario takes --sql-store DIR").into())
        }
        Fn => crate::function::call(
            ctx,
            &crate::function::FnRequest::parse_stdin(&cli.command[1], &read_request(stdin)?)?,
        ),
        // `run` answers these three before `dispatch`; `schema plan` was
        // refused above without `--sql-store`.
        SchemaGen | Mcp | Serve | SchemaPlan => Err(invalid_argument("command").into()),
    }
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
            let mut body = Map::new();
            body.insert("status".into(), json!("refused"));
            body.insert("code".into(), json!(refusal.code));
            body.extend(refusal.extra);
            body.entry("trust_limit").or_insert(json!(TRUST_LIMIT));
            Outcome::line(&Value::Object(body), 2)
        }
        Err(Failure::Internal(i)) => Outcome {
            stdout: String::new(),
            stderr: format!("{}@{}:{}\n", i.code, i.file, i.line),
            code: 1,
        },
    }
}

/// Run one command. Exit 0 ok, 2 refused (input, admission, busy store),
/// 1 internal (a damaged or foreign store, an I/O failure).
pub fn run(args: &[String], stdin: impl Read, real_uid: u32, effective_uid: u32) -> Outcome {
    let cli = match parse_args(args) {
        Ok(c) => c,
        Err(r) => return render(Err(r.into()), 0),
    };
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
        return render(
            Err(crate::usage::invalid(
                "--sql-store",
                "use --store PATH or --sql-store DIR, not both",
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
        return render(Err(Refusal::new(code).into()), 0);
    }
    if crate::usage::resolve(&cli.command).is_ok_and(|c| c == crate::usage::Command::Mcp) {
        return run_mcp(&cli, stdin, read_only);
    }
    if crate::usage::resolve(&cli.command).is_ok_and(|c| c == crate::usage::Command::Serve) {
        return run_serve(&cli);
    }
    let now = cli.now.unwrap_or_else(now_seconds);
    let is_action_cmd = crate::usage::resolve(&cli.command).is_ok_and(|c| {
        matches!(
            c,
            crate::usage::Command::ActionList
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
            Some(_) => return render(Err(Refusal::input("invalid_request", "--client", "1 to 32 ASCII characters: lowercase letter or digit first; then lowercase letters, digits, or hyphen").into()), now),
        }
    } else {
        "cli".to_string()
    };
    let mut ctx = Context::new(cli.store.clone(), now);
    ctx.read_only = read_only;
    ctx.client = client;
    ctx.agent = std::env::var("ONT_AGENT").ok().filter(|s| !s.is_empty());
    ctx.role = std::env::var("ONT_ROLE").ok().filter(|s| !s.is_empty());
    // The capture (`specs/ont/log.md` "Capture"): one check of the switch
    // for a capturable call; while it is off, `dispatch` gets `stdin` itself.
    let capture = capture_name(&cli, &ctx).and_then(|name| {
        crate::log::Capture::start(&cli.store, "process", cli.command.join(" "))
            .map(|capture| (capture, name))
    });
    let Some((capture, name)) = capture else {
        // `schema plan --markdown` on the second store core: the table of
        // the plan's answer; a refusal stays the JSON line (R12).
        if cli.markdown
            && cli.effective_sql_dir().is_some()
            && crate::usage::resolve(&cli.command)
                .is_ok_and(|c| c == crate::usage::Command::SchemaPlan)
        {
            return match dispatch(&cli, stdin, &ctx) {
                Ok(Answer::Plain(plan)) => Outcome {
                    stdout: crate::schema_sql::plan_markdown(&plan),
                    stderr: String::new(),
                    code: 0,
                },
                other => render(other, now),
            };
        }
        return render(dispatch(&cli, stdin, &ctx), now);
    };
    let mut tee = crate::log::CaptureTee::new(stdin);
    let outcome = render(dispatch(&cli, &mut tee, &ctx), now);
    capture.finish_outcome(tee.copied(), &outcome, name);
    outcome
}

/// `ont render` in its three forms, on the present core or, with `sql`, on
/// the second store core under that directory (`specs/ont/read-sql.md` R24).
fn render_command(
    cli: &Cli,
    stdin: impl Read,
    ctx: &Context,
    sql: Option<&Path>,
) -> Result<Answer, Failure> {
    use crate::render::{RenderRequest, write_file_in};
    let opts = &cli.render_options;
    if opts.is_empty() && cli.render_args.is_empty() {
        return crate::render::render_in(ctx, &RenderRequest::parse(&read_request(stdin)?)?, sql);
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
        return crate::render::check_file_count_in(ctx, std::path::Path::new(file), expected, sql);
    }
    if opts.len() == 3
        && let (Some(file), Some(view), Some(dir)) = (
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
            std::path::Path::new(dir),
            sql,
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

/// Where the capture finds the name of a capturable call (`specs/ont/log.md`
/// R28, R29); `None` for a call that is not captured.
fn capture_name<'a>(cli: &'a Cli, ctx: &Context) -> Option<crate::log::CaptureName<'a>> {
    use crate::log::CaptureName as Name;
    use crate::usage::Command::*;
    // A call on the SQL store core is not captured (R29).
    if ctx.read_only || cli.effective_sql_dir().is_some() {
        return None;
    }
    match crate::usage::resolve(&cli.command).ok()? {
        Describe | Search | Aggregate => Some(Name::ObjectType),
        Get => Some(Name::Id),
        Around | Log | ActionList => Some(Name::Unnamed),
        ActionValidate | ActionApply => Some(Name::ActionType),
        Fn => Some(Name::Function(cli.command.get(1).map(String::as_str))),
        Render if cli.render_options.is_empty() && cli.render_args.is_empty() => Some(Name::View),
        _ => None,
    }
}

/// `ont schema gen FILE`: the text of `ont_gen::generate` for the bytes of
/// FILE on standard output, byte for byte (R13 of `specs/ont/gen.md`).
fn run_gen(cli: &Cli) -> Outcome {
    let result = check_options(cli, crate::usage::Command::SchemaGen)
        .map_err(Failure::from)
        .and_then(|()| crate::schema::generate_module(std::path::Path::new(&cli.command[2])));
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
    if let Some(option) = cli
        .given_options
        .iter()
        .find(|option| !crate::usage::allows(crate::usage::Command::Mcp, option))
    {
        return render(
            Err(crate::usage::invalid(
                option,
                "option is not allowed with mcp; use ont mcp --help",
            )
            .into()),
            0,
        );
    }
    if let Err(failure) = check_legacy_default(cli, crate::usage::Command::Mcp) {
        return render(Err(failure), 0);
    }
    let client = match cli.client.as_deref() {
        None => "",
        Some(client) if crate::mcp::valid_client(client) => client,
        Some(_) => return render(Err(Refusal::input("invalid_request", "--client", "1 to 32 ASCII characters: lowercase letter or digit first; then lowercase letters, digits, or hyphen").into()), 0),
    };
    crate::mcp::install_panic_recorder();
    let config = crate::mcp::Config {
        store: cli.store.clone(),
        now: cli.now,
        client: client.to_string(),
        read_only,
    };
    let mut out = std::io::stdout().lock();
    let served = match cli.effective_sql_dir() {
        // The SQL store core (`specs/ont/mcp.md` R21): each tool call
        // opens DIR itself.
        Some(dir) => crate::mcp::serve_sql(&config, dir, std::io::BufReader::new(stdin), &mut out),
        None => crate::mcp::serve(&config, std::io::BufReader::new(stdin), &mut out),
    };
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
    if let Err(r) = check_options(cli, crate::usage::Command::Serve) {
        return render(Err(r.into()), 0);
    }
    if let Err(failure) = check_legacy_default(cli, crate::usage::Command::Serve) {
        return render(Err(failure), 0);
    }
    let Some(bind_raw) = cli.bind.as_deref() else {
        return render(
            Err(crate::usage::invalid("--bind", "required ADDR:PORT on a Tailscale IP").into()),
            0,
        );
    };
    let Ok(addr) = bind_raw.parse::<std::net::SocketAddr>() else {
        return render(
            Err(crate::usage::invalid("--bind", "ADDR:PORT socket address").into()),
            0,
        );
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
        return render(
            Err(crate::usage::invalid("--tailscale-socket", "an absolute path without NUL").into()),
            0,
        );
    }
    let client = match cli.client.as_deref() {
        None => "",
        Some(client) if crate::mcp::valid_client(client) => client,
        Some(_) => {
            return render(
                Err(Refusal::input(
                    "invalid_request",
                    "--client",
                    "1 to 32 ASCII characters: lowercase letter or digit first; then lowercase letters, digits, or hyphen",
                )
                .into()),
                0,
            );
        }
    };
    let sql_dir = cli.effective_sql_dir();
    // The SQL store core (`specs/ont/serve.md` R16): DIR opened as a
    // read opens it (nothing created) in place of the legacy store.
    let opened = match sql_dir {
        Some(dir) => crate::sql::open(dir).map(drop),
        None => crate::refusal::open_store(&cli.store, false).map(drop),
    };
    if let Err(failure) = opened {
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
        store: cli.store.clone(),
        now: cli.now,
        client: client.to_string(),
    };
    let resolver: std::sync::Arc<dyn crate::serve::PeerIdentityResolver> =
        std::sync::Arc::new(crate::serve::TailscaleWhois::new(PathBuf::from(socket_raw)));
    let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let served = match sql_dir {
        Some(dir) => crate::serve::serve_listener_sql(
            listener,
            config,
            dir.to_path_buf(),
            resolver,
            shutdown,
        ),
        None => crate::serve::serve_listener(listener, config, resolver, shutdown),
    };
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
                        "--arg" => "name=value",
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
}
