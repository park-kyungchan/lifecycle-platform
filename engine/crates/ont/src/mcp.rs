//! `ont mcp`: a Model Context Protocol server over stdio for `describe`,
//! `get`, `search`, `index`, actions, the action log (`ont_log`) and the
//! functions domains declare (`ont_fn`).
//!
//! Wire: newline-delimited JSON-RPC 2.0, one request per line on stdin, one
//! JSON line per response on stdout (nothing else is ever written there).
//! No listener, no threads. State kept between calls: the negotiated
//! protocol version, `--client` and the client's `clientInfo.name`
//! ([`Session`], held by [`Server`]); actions record caller attribution.
//!
//! A `tools/call` runs the same operation function as the subcommand through
//! [`crate::cli::execute`] with a [`Context`] built for that call (the store
//! is opened and closed inside the operation; `now` is read per call unless
//! `--now` was given) and renders it with the same [`crate::cli::render`], so
//! the `text` of a result is the subcommand's output line.
use crate::cli::{Op, execute, now_seconds, render};
use crate::{Answer, Context, Failure, Refusal};
use serde_json::{Map, Value, json};
use std::io::{BufRead, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

/// Longest request line (bytes, newline excluded) that is parsed.
pub const MAX_LINE: usize = 1_048_576;
/// Longest `text` a tool result may carry.
pub const MAX_RESPONSE: usize = 262_144;
/// Protocol versions this server answers with, newest first (the list of
/// `edu-academy-mcp`, `protocol.rs`, without `2024-10-07`).
pub const SUPPORTED_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// What `ont mcp` was started with.
#[derive(Debug, Clone)]
pub struct Config {
    pub store: PathBuf,
    /// `--now`; `None` reads the clock per call.
    pub now: Option<u64>,
    /// `--client`.
    pub client: String,
    /// `ONT_FN_READ_ONLY` was `1` when the server started: the tools that
    /// write (`ont_action_apply`, `ont_index`) are refused `read_only_call`.
    pub read_only: bool,
}

/// `^[a-z0-9][a-z0-9-]{0,31}$`.
pub fn valid_client(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// What the server remembers between calls.
#[derive(Debug, Clone, Default)]
pub struct Session {
    client: String,
    client_info_name: Option<String>,
    protocol_version: Option<String>,
}
impl Session {
    /// The `--client` value.
    pub fn client(&self) -> &str {
        &self.client
    }
    /// `clientInfo.name` of the last `initialize`, if it gave one.
    pub fn client_info_name(&self) -> Option<&str> {
        self.client_info_name.as_deref()
    }
    /// The protocol version answered by the last `initialize`.
    pub fn protocol_version(&self) -> Option<&str> {
        self.protocol_version.as_deref()
    }
}

/// How a tool call runs its operation (a seam: `serve` passes
/// [`crate::cli::execute`]).
#[doc(hidden)]
pub type Exec<'a> = dyn Fn(Op, &[u8], &Context) -> Result<Answer, Failure> + 'a;

thread_local! {
    static LAST_PANIC: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    static IN_CALL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The part of a panic location's file from `crates/` on (the file is
/// repository-relative, or absolute with a `/crates/` component); any other
/// location (a dependency, the standard library) is `external`.
fn trim_panic_file(file: &str) -> &str {
    if file.starts_with("crates/") {
        file
    } else if let Some(i) = file.find("/crates/") {
        &file[i + 1..]
    } else {
        "external"
    }
}

fn panic_location(file: &str, line: u32) -> String {
    format!("{}:{line}", trim_panic_file(file))
}

/// Replace the panic hook. Inside a tool call it records where the panic
/// happened (`file:line`, trimmed by [`trim_panic_file`]) and prints
/// nothing, so the call is answered as an internal failure with a located
/// code. Anywhere else (framing, `initialize`, the writer) it prints one
/// line `panic@<file>:<line>` to stderr and the process ends nonzero as a
/// panic does. Process-wide; the server installs it once.
pub fn install_panic_recorder() {
    std::panic::set_hook(Box::new(|info| {
        let at = info.location().map_or("external:0".to_string(), |l| {
            panic_location(l.file(), l.line())
        });
        if IN_CALL.with(std::cell::Cell::get) {
            LAST_PANIC.with(|last| *last.borrow_mut() = Some(at));
        } else {
            eprintln!("panic@{at}");
        }
    }));
}

fn take_panic_location() -> String {
    LAST_PANIC
        .with(|last| last.borrow_mut().take())
        .unwrap_or_else(|| panic_location(file!(), line!()))
}

/// Run `f` inside panic containment with [`IN_CALL`] armed so the installed
/// panic recorder captures the panic site without printing to stderr.
pub(crate) fn catch_call_panic<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    IN_CALL.with(|c| c.set(true));
    let guard = std::mem::DropGuard::new((), |()| IN_CALL.with(|c| c.set(false)));
    let ran = catch_unwind(AssertUnwindSafe(f));
    drop(guard);
    ran.map_err(|_| take_panic_location())
}

#[derive(Clone, Copy)]
enum ToolOp {
    Read(Op),
    ListActions,
    ActionOptions,
    Validate,
    Apply,
}

struct Tool {
    op: ToolOp,
    spec: Value,
}

/// The single table used for discovery and dispatch.
fn tools() -> Vec<Tool> {
    let s = json!({"type":"string"});
    let request_id = json!({"type":"string","pattern":"^[A-Za-z0-9._-]{1,64}$"});
    let actor = json!({"type":"string","pattern":"^[A-Za-z0-9._:-]{1,64}$"});
    let id = json!({"type":"object","required":["object_type","namespace","native_key"],
        "properties":{"object_type":s,"native_key":s,
            "namespace":{"type":"object","required":["instance","account"],
                "properties":{"instance":s,"account":s}}}});
    let expected = json!({"type":"array","items":{"type":"object","required":["id","revision"],"properties":{"id":id,"revision":s}}});
    vec![
        Tool {
            op: ToolOp::Read(Op::Describe),
            spec: json!({"name":"ont_describe",
         "description":"Call first: {} indexes what this caller may read; details by scope (domain, object_type, action_type, function, view), paged by continuation. Includes schema pins and authorization_revision.",
         "inputSchema":{"type":"object","properties":{"domain":s,"object_type":s,"action_type":s,"function":s,"view":s,"continuation":s}}}),
        },
        Tool {
            op: ToolOp::Read(Op::Get),
            spec: json!({"name":"ont_get",
         "description":"Head and newest 100 observations in append order, head last; result.basis.older_omitted counts older ones left out. id: objects[].id from ont_search. Hidden and missing both return unavailable. Includes schema pins and authorization_revision.",
         "inputSchema":{"type":"object","required":["id"],"properties":{"id":id}}}),
        },
        Tool {
            op: ToolOp::Read(Op::SetRead),
            spec: json!({"name":"ont_search",
         "description":"op: search (default) or search_around or aggregate. search: object_type, where e.g. {\"eq\":[\"status\",\"open\"]}; also ne lt le gt ge prefix [property,value], in [property,[values]], unresolved property, all|any|none [filters]; continuation pages. search_around: from {object_type,where?}, path 1-3 link names (ont_describe). limit 1-1000, default 100. Basis reports qualification. aggregate: object_type, where?, group_by 0-2 properties, metrics:[count]; requires derive.",
         "inputSchema":{"type":"object",
            "properties":{"op":{"enum":["search","search_around","aggregate"]},"object_type":s,"where":{"type":"object"},
                "from":{"type":"object","required":["object_type"],"properties":{"object_type":s,"where":{"type":"object"}}},
                "path":{"type":"array","items":s,"minItems":1,"maxItems":3},
                "group_by":{"type":"array","items":s,"maxItems":2},"metrics":{"const":["count"]},
                "limit":{"type":"integer","minimum":1,"maximum":1000},"continuation":s}}}),
        },
        Tool {
            op: ToolOp::Read(Op::Index),
            spec: json!({"name":"ont_index",
         "description":"Index installed sources and append what changed; counts per source; failed source gives isError. sources: names (default all). One run at a time (index_busy). Includes schema pins and authorization_revision.",
         "inputSchema":{"type":"object","properties":{"sources":{"type":"array","items":s,"minItems":1}}}}),
        },
        Tool {
            op: ToolOp::ListActions,
            spec: json!({
                "name":"ont_action_list",
                "description":"List action types with parameters and criteria codes; optional domain from ont_describe. Use this list for action_type and parameter names in ont_action_validate and ont_action_apply. Object ids come from ont_search.",
                "inputSchema":{"type":"object","additionalProperties":false,"properties":{"domain":s}}
            }),
        },
        Tool {
            op: ToolOp::ActionOptions,
            spec: json!({
                "name":"ont_action_options",
                "description":"Actions for one object id (optional action_type): ready (parameter, missing, undecided), blocked (code, message), ambiguous (parameters). Read-only; no log row.",
                "inputSchema":{"type":"object","additionalProperties":false,"required":["id"],
                    "properties":{"id":id,"action_type":s,"role":actor}}
            }),
        },
        Tool {
            op: ToolOp::Validate,
            spec: json!({
                "name":"ont_action_validate",
                "description":"Preview without writing. Use the body that will be applied, with the same request_id. action_type/parameters: ont_action_list; reference values: objects[].id from ont_search. If result.valid, apply the same arguments with result.basis as expected; otherwise fix failed criteria. agent/session are optional.",
                "inputSchema":{"type":"object","additionalProperties":false,"required":["action_type","parameters"],
                    "properties":{"action_type":s,"domain":s,"parameters":{"type":"object"},"request_id":request_id,"agent":actor,"session":actor,"role":actor,"expected":expected}}
            }),
        },
        Tool {
            op: ToolOp::Apply,
            spec: json!({
                "name":"ont_action_apply",
                "description":"Apply action_type/parameters from ont_action_list; reference values: objects[].id from ont_search; expected: validate result.basis. Every edits_log value means the change was made. On applied or already_applied continue; on refusal fix its code.",
                "inputSchema":{"type":"object","additionalProperties":false,"required":["action_type","parameters","request_id"],
                    "properties":{"action_type":s,"domain":s,"parameters":{"type":"object"},"request_id":request_id,"agent":actor,"session":actor,"role":actor,"expected":expected}}
            }),
        },
        Tool {
            op: ToolOp::Read(Op::Log),
            spec: json!({
                "name":"ont_log",
                "description":"Applied actions (outcome applied, default) or recorded refusals (outcome refused, with code and failed criteria), newest first. Filters: action_type, since/until (UTC 2026-11-17T00:00:00Z), actor members e.g. {\"role\":\"verifier\"}, actor_trust (uid|door|self_reported); parameters:true adds parameters; limit 1-1000 (default 100); continuation pages. Rows outside your grants count in withheld.",
                "inputSchema":{"type":"object","additionalProperties":false,
                    "properties":{"outcome":{"enum":["applied","refused"]},"action_type":s,"since":s,"until":s,
                        "actor":{"type":"object","additionalProperties":s},"actor_trust":{"enum":["uid","door","self_reported"]},"parameters":{"type":"boolean"},
                        "limit":{"type":"integer","minimum":1,"maximum":1000},"continuation":s}}
            }),
        },
        Tool {
            op: ToolOp::Read(Op::Fn),
            spec: json!({
                "name":"ont_fn",
                "description":"Call a function from ont_describe functions: name, parameters as declared there, domain when several domains declare it. Answers {function,domain,answer,elapsed_ms}; reads only.",
                "inputSchema":{"type":"object","additionalProperties":false,"required":["name"],
                    "properties":{"name":s,"domain":s,"parameters":{"type":"object"}}}
            }),
        },
    ]
}

/// Constant discovery, independent of installed schemas.
pub fn tools_list() -> Value {
    json!({"tools":tools().into_iter().map(|t| t.spec).collect::<Vec<_>>()})
}

enum Read {
    Eof,
    Complete,
    TooLarge,
}

/// Read one line into `buf` (newline excluded). A line over `max` bytes is
/// discarded as it is read, never buffered, and reported `TooLarge`.
fn read_line(r: &mut impl BufRead, buf: &mut Vec<u8>, max: usize) -> std::io::Result<Read> {
    buf.clear();
    let (mut too_large, mut any) = (false, false);
    loop {
        let chunk = match r.fill_buf() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            return Ok(if too_large {
                Read::TooLarge
            } else if any {
                Read::Complete
            } else {
                Read::Eof
            });
        }
        any = true;
        let newline = chunk.iter().position(|b| *b == b'\n');
        let take = newline.unwrap_or(chunk.len());
        if !too_large {
            if buf.len() + take > max {
                too_large = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&chunk[..take]);
            }
        }
        let used = newline.map_or(take, |i| i + 1);
        r.consume(used);
        if newline.is_some() {
            return Ok(if too_large {
                Read::TooLarge
            } else {
                Read::Complete
            });
        }
    }
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

/// Remote peer identity and header attribution for HTTP `POST /mcp` calls
/// handled by `crate::serve`. Never inherits server `ONT_AGENT` or `ONT_ROLE`.
pub(crate) struct RemoteCall {
    pub(crate) identity: crate::principal::EngineIdentity,
    pub(crate) agent: Option<String>,
    pub(crate) role: Option<String>,
}

/// The server: configuration plus the [`Session`].
#[doc(hidden)]
pub struct Server<'a> {
    config: Config,
    session: Session,
    exec: &'a Exec<'a>,
    remote: Option<RemoteCall>,
    /// `--sql-store DIR` (`specs/ont/mcp.md` R21, `specs/ont/serve.md`
    /// R16): every tool call runs on the second store core and opens DIR
    /// itself; nothing is captured.
    sql: Option<PathBuf>,
}

impl<'a> Server<'a> {
    pub fn new(config: Config, exec: &'a Exec<'a>) -> Self {
        let session = Session {
            client: config.client.clone(),
            ..Session::default()
        };
        Self {
            config,
            session,
            exec,
            remote: None,
            sql: None,
        }
    }

    pub(crate) fn new_remote(config: Config, exec: &'a Exec<'a>, remote: RemoteCall) -> Self {
        let session = Session {
            client: config.client.clone(),
            ..Session::default()
        };
        Self {
            config,
            session,
            exec,
            remote: Some(remote),
            sql: None,
        }
    }

    /// The server on the second store core under `dir`, when given.
    pub(crate) fn with_sql(mut self, dir: Option<PathBuf>) -> Self {
        self.sql = dir;
        self
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The response to one request line, `None` for a notification.
    pub fn handle_line(&mut self, line: &[u8]) -> Option<Value> {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            return Some(rpc_error(Value::Null, -32700, "Parse error"));
        };
        let Value::Object(object) = value else {
            return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
        };
        let id = match object.get("id") {
            None => None,
            Some(v @ (Value::String(_) | Value::Number(_))) => Some(v.clone()),
            Some(_) => return Some(rpc_error(Value::Null, -32600, "Invalid Request")),
        };
        let method = match (object.get("jsonrpc"), object.get("method")) {
            (Some(Value::String(v)), Some(Value::String(m))) if v == "2.0" => m.as_str(),
            _ => {
                return Some(rpc_error(
                    id.unwrap_or(Value::Null),
                    -32600,
                    "Invalid Request",
                ));
            }
        };
        // Every notification, `notifications/initialized` included, gets no
        // response and changes nothing.
        let id = id?;
        let params = object.get("params");
        Some(match method {
            "initialize" => self.initialize(id, params),
            "ping" => rpc_result(id, json!({})),
            "tools/list" => rpc_result(id, tools_list()),
            "tools/call" => self.tools_call(id, params),
            _ => rpc_error(id, -32601, "Method not found"),
        })
    }

    fn initialize(&mut self, id: Value, params: Option<&Value>) -> Value {
        let Some(Value::String(asked)) = params.and_then(|p| p.get("protocolVersion")) else {
            return rpc_error(id, -32602, "Invalid params");
        };
        let version = SUPPORTED_VERSIONS
            .iter()
            .find(|v| **v == asked)
            .unwrap_or(&SUPPORTED_VERSIONS[0]);
        self.session.protocol_version = Some((*version).to_string());
        self.session.client_info_name = params
            .and_then(|p| p.get("clientInfo"))
            .and_then(|c| c.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string);
        rpc_result(
            id,
            json!({
                "protocolVersion":version,
                "capabilities":{"tools":{}},
                "serverInfo":{"name":"ont","version":env!("ONT_BUILD_REVISION")}
            }),
        )
    }

    fn tools_call(&mut self, id: Value, params: Option<&Value>) -> Value {
        let invalid = |id: Value| rpc_error(id, -32602, "Invalid params");
        let Some(Value::Object(params)) = params else {
            return invalid(id);
        };
        let Some(Value::String(name)) = params.get("name") else {
            return invalid(id);
        };
        let Some(tool) = tools().into_iter().find(|t| t.spec["name"] == *name) else {
            return invalid(id);
        };
        let arguments = match params.get("arguments") {
            None => Value::Object(Map::new()),
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => return invalid(id),
        };
        let (text, is_error) = self.call(tool.op, name, &arguments);
        rpc_result(
            id,
            json!({"content":[{"type":"text","text":text}],"isError":is_error}),
        )
    }

    /// One tool call: the operation of the subcommand, rendered as the
    /// subcommand renders it. Returns the `text` and `isError`.
    fn call(&self, op: ToolOp, _tool: &str, arguments: &Value) -> (String, bool) {
        let (text, is_error, _exit) = self.answer(op, arguments);
        (text, is_error)
    }

    /// The answer of one tool call: the `text`, `isError` and the exit code
    /// the subcommand returns or would return. A panic is contained here and
    /// answered as an internal failure of this call.
    fn answer(&self, op: ToolOp, arguments: &Value) -> (String, bool, i32) {
        let now = self.config.now.unwrap_or_else(now_seconds);
        if self.remote.is_some() && matches!(op, ToolOp::Read(Op::Index)) {
            let outcome = render(Err(Refusal::new("operation_not_served").into()), now);
            return (
                outcome.stdout.trim_end_matches('\n').to_string(),
                true,
                outcome.code,
            );
        }
        if self.config.read_only && matches!(op, ToolOp::Apply | ToolOp::Read(Op::Index)) {
            // Before any store is opened and before any refusal is recorded.
            let outcome = render(Err(crate::read_only_refusal().into()), now);
            return (
                outcome.stdout.trim_end_matches('\n').to_string(),
                true,
                outcome.code,
            );
        }
        let mut ctx = Context::new(self.config.store.clone(), now);
        ctx.read_only = self.config.read_only;
        // `role` is a `Context` member: taken out of an action's arguments
        // before the request struct parses the rest (`Err` for a wrong type).
        let mut arguments = arguments.clone();
        let role = match (op, arguments.as_object_mut()) {
            (ToolOp::ActionOptions | ToolOp::Validate | ToolOp::Apply, Some(object)) => {
                match object.remove("role") {
                    None | Some(Value::Null) => Ok(None),
                    Some(Value::String(role)) => Ok(Some(role)),
                    Some(_) => Err(()),
                }
            }
            _ => Ok(None),
        };
        // The server's role: `X-Ont-Role` remotely, else `ONT_ROLE`.
        let server_role = match &self.remote {
            Some(remote) => remote.role.clone(),
            None => std::env::var("ONT_ROLE").ok().filter(|s| !s.is_empty()),
        };
        if let Some(remote) = &self.remote {
            ctx.peer_identity = Some(remote.identity.clone());
            ctx.client = if self.config.client.is_empty() || self.config.client == "cli" {
                "remote".to_string()
            } else {
                self.config.client.clone()
            };
            ctx.agent = arguments
                .get("agent")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| remote.agent.clone());
            ctx.role = role.clone().ok().flatten().or_else(|| server_role.clone());
        } else {
            ctx.client = if self.config.client.is_empty() {
                self.session
                    .client_info_name
                    .as_deref()
                    .filter(|name| valid_client(name))
                    .unwrap_or("mcp")
                    .to_string()
            } else {
                self.config.client.clone()
            };
            // Keep the CLI action namespace distinct even for a literal "cli" name.
            if ctx.client == "cli" {
                ctx.client = "mcp".to_string();
            }
            ctx.agent = arguments
                .get("agent")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| std::env::var("ONT_AGENT").ok().filter(|s| !s.is_empty()));
            ctx.role = role.clone().ok().flatten().or_else(|| server_role.clone());
        }
        // On the second store core a per-call role must be the server's
        // (`specs/ont/mcp.md` R22); a `role` of null is not given.
        if self.sql.is_some() && matches!(role, Ok(Some(_))) {
            ctx.server_role = Some(server_role);
        }
        ctx.session = arguments
            .get("session")
            .and_then(Value::as_str)
            .map(str::to_string);
        let check_role = || {
            role.clone()
                .map(|_| ())
                .map_err(|()| Failure::from(crate::action::invalid_actor_field("/role")))
        };
        let arguments = &arguments;
        let request = arguments.to_string();
        let cmd = match op {
            ToolOp::Read(Op::Describe) => crate::usage::Command::Describe,
            ToolOp::Read(Op::Get) => crate::usage::Command::Get,
            ToolOp::Read(Op::Search) => crate::usage::Command::Search,
            ToolOp::Read(Op::Around) => crate::usage::Command::Around,
            ToolOp::Read(Op::Aggregate) => crate::usage::Command::Aggregate,
            ToolOp::Read(Op::SetRead) => match arguments.get("op").and_then(Value::as_str) {
                Some("aggregate") => crate::usage::Command::Aggregate,
                Some("search_around") => crate::usage::Command::Around,
                _ => crate::usage::Command::Search,
            },
            ToolOp::Read(Op::Index) => crate::usage::Command::Index,
            ToolOp::Read(Op::Log) => crate::usage::Command::Log,
            ToolOp::Read(Op::Fn) => crate::usage::Command::Fn,
            ToolOp::ListActions => crate::usage::Command::ActionList,
            ToolOp::ActionOptions => crate::usage::Command::ActionOptions,
            ToolOp::Validate => crate::usage::Command::ActionValidate,
            ToolOp::Apply => crate::usage::Command::ActionApply,
        };
        let ran = catch_call_panic(|| {
            if let Some(dir) = &self.sql {
                return render(
                    self.run_sql(op, dir, (arguments, &request), &ctx, &check_role)
                        .map_err(|f| crate::usage::attach_command_hint(cmd, f)),
                    now,
                );
            }
            let result = match op {
                ToolOp::Read(op) => (self.exec)(op, request.as_bytes(), &ctx),
                ToolOp::ListActions => crate::action::ListActionsRequest::parse(request.as_bytes())
                    .map_err(Failure::from)
                    .and_then(|req| crate::action::list_actions(&ctx, &req)),
                ToolOp::ActionOptions => check_role().and_then(|()| {
                    crate::action::ActionOptionsRequest::parse(request.as_bytes())
                        .map_err(Failure::from)
                        .and_then(|req| crate::action::action_options(&ctx, &req))
                }),
                ToolOp::Validate => check_request_id(arguments, false)
                    .and_then(|()| check_role())
                    .and_then(|()| {
                        crate::action::ValidateActionRequest::parse(request.as_bytes())
                            .map_err(Failure::from)
                    })
                    .and_then(|mut req| {
                        req.agent = None;
                        req.session = None;
                        crate::action::validate_action(&ctx, &req)
                    }),
                ToolOp::Apply => check_request_id(arguments, true)
                    .and_then(|()| check_role())
                    .and_then(|()| {
                        crate::action::ApplyActionRequest::parse(request.as_bytes())
                            .map_err(Failure::from)
                            .and_then(|mut req| {
                                req.agent = None;
                                req.session = None;
                                crate::action::apply_action(&ctx, &req)
                            })
                    }),
            };
            render(
                result.map_err(|f| crate::usage::attach_command_hint(cmd, f)),
                now,
            )
        });
        let outcome = match ran {
            Ok(o) => o,
            Err(loc) => {
                let text = json!({"status":"internal","code":format!("panic@{loc}")});
                return (text.to_string(), true, 1);
            }
        };
        let is_error = outcome.code != 0;
        // An internal failure prints no stdout; its code is the stderr line.
        let text = if outcome.stdout.is_empty() {
            json!({"status":"internal","code":outcome.stderr.trim_end()}).to_string()
        } else {
            outcome.stdout.trim_end_matches('\n').to_string()
        };
        if text.len() > MAX_RESPONSE {
            let mut refusal = Refusal::new("response_too_large")
                .with("bytes", json!(text.len()))
                .with("max_bytes", json!(MAX_RESPONSE));
            if matches!(op, ToolOp::Apply)
                && !is_error
                && let Ok(answer) = serde_json::from_str::<Value>(&text)
            {
                for field in ["action_id", "outcome"] {
                    if let Some(value) = answer["result"].get(field) {
                        refusal = refusal.with(field, value.clone());
                    }
                }
            }
            if matches!(op, ToolOp::Read(Op::SetRead | Op::Log)) {
                refusal = refusal.with("retry_with_smaller_limit", json!(true));
            }
            let outcome = render(Err(Failure::Refused(refusal)), now);
            return (
                outcome.stdout.trim_end_matches('\n').to_string(),
                true,
                outcome.code,
            );
        }
        (text, is_error, outcome.code)
    }
}

impl Server<'_> {
    /// One tool call on the second store core under `dir` (`specs/ont/mcp.md`
    /// R21): the reads, `ont_index` and `ont_fn` through
    /// `cli::execute_sql_served`, `ont_action_list` through
    /// `list_actions_sql`, validate and apply through their sql functions.
    /// Each opens DIR and drops the store before it answers.
    fn run_sql(
        &self,
        op: ToolOp,
        dir: &Path,
        (arguments, request): (&Value, &str),
        ctx: &Context,
        check_role: &dyn Fn() -> Result<(), Failure>,
    ) -> Result<Answer, Failure> {
        match op {
            ToolOp::Read(op) => crate::cli::execute_sql_served(op, request.as_bytes(), ctx, dir),
            ToolOp::ListActions => crate::action::ListActionsRequest::parse(request.as_bytes())
                .map_err(Failure::from)
                .and_then(|req| crate::action::list_actions_sql(ctx, &req, dir)),
            ToolOp::ActionOptions => check_role().and_then(|()| {
                crate::action::ActionOptionsRequest::parse(request.as_bytes())
                    .map_err(Failure::from)
                    .and_then(|req| crate::action::action_options_sql(ctx, &req, dir))
            }),
            ToolOp::Validate => check_request_id(arguments, false)
                .and_then(|()| check_role())
                .and_then(|()| {
                    crate::action::ValidateActionRequest::parse(request.as_bytes())
                        .map_err(Failure::from)
                })
                .and_then(|mut req| {
                    req.agent = None;
                    req.session = None;
                    crate::action::validate_action_sql(ctx, &req, dir)
                }),
            ToolOp::Apply => check_request_id(arguments, true)
                .and_then(|()| check_role())
                .and_then(|()| {
                    crate::action::ApplyActionRequest::parse(request.as_bytes())
                        .map_err(Failure::from)
                        .and_then(|mut req| {
                            req.agent = None;
                            req.session = None;
                            crate::action::apply_action_sql(ctx, &req, dir)
                        })
                }),
        }
    }
}

/// MCP argument feedback for the library's request-id form.
fn check_request_id(arguments: &Value, required: bool) -> Result<(), Failure> {
    match arguments.get("request_id") {
        None if !required => Ok(()),
        Some(Value::String(id))
            if !id.is_empty()
                && id.len() <= 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) =>
        {
            Ok(())
        }
        _ => Err(Refusal::input(
            "invalid_argument",
            "/request_id",
            "1 to 64 ASCII characters: letters, digits, '.', '_', '-'",
        )
        .with("argument", json!("request_id"))
        .with(
            "message",
            json!(
                "request_id must be 1-64 characters of A-Z a-z 0-9 . _ - (^[A-Za-z0-9._-]{1,64}$)"
            ),
        )
        .into()),
    }
}

fn send(out: &mut impl Write, value: &Value) -> std::io::Result<()> {
    let mut line = value.to_string();
    line.push('\n');
    out.write_all(line.as_bytes())?;
    out.flush()
}

/// Serve `reader` until its end, answering on `writer`, with the real
/// operations. Returns the final [`Session`].
pub fn serve(
    config: &Config,
    reader: impl BufRead,
    writer: impl Write,
) -> std::io::Result<Session> {
    serve_sql(config, &config.store, reader, writer)
}

/// [`serve`] on the second store core under `dir` (`specs/ont/mcp.md`
/// R21): each tool call opens DIR (`read-sql.md` R3) and drops it before
/// it answers; no store lives from one call to the next and nothing is
/// captured.
pub fn serve_sql(
    config: &Config,
    dir: &Path,
    reader: impl BufRead,
    writer: impl Write,
) -> std::io::Result<Session> {
    let server = Server::new(config.clone(), &execute).with_sql(Some(dir.to_path_buf()));
    serve_server(server, reader, writer)
}

/// [`serve`] with the operation runner given (a test seam).
#[doc(hidden)]
pub fn serve_with(
    config: &Config,
    reader: impl BufRead,
    writer: impl Write,
    exec: &Exec<'_>,
) -> std::io::Result<Session> {
    serve_server(Server::new(config.clone(), exec), reader, writer)
}

/// The loop of one server over `reader` until its end.
fn serve_server(
    mut server: Server<'_>,
    mut reader: impl BufRead,
    mut writer: impl Write,
) -> std::io::Result<Session> {
    let mut buf = Vec::new();
    loop {
        let response = match read_line(&mut reader, &mut buf, MAX_LINE)? {
            Read::Eof => return Ok(server.session.clone()),
            Read::TooLarge => Some(rpc_error(Value::Null, -32600, "request_too_large")),
            Read::Complete => {
                let line = buf.strip_suffix(b"\r").unwrap_or(&buf);
                if line.iter().all(u8::is_ascii_whitespace) {
                    None
                } else {
                    server.handle_line(line)
                }
            }
        };
        if let Some(value) = response {
            send(&mut writer, &value)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn panic_files_are_trimmed_to_the_repository_or_external() {
        assert_eq!(
            panic_location("crates/ont/src/get.rs", 7),
            "crates/ont/src/get.rs:7"
        );
        assert_eq!(
            panic_location("/home/x/wt/repo/crates/ont/src/get.rs", 8),
            "crates/ont/src/get.rs:8"
        );
        assert_eq!(
            panic_location("/root/.cargo/registry/src/a-1/src/lib.rs", 9),
            "external:9"
        );
    }

    #[test]
    fn in_call_mark_is_clear_after_a_returned_and_a_panicked_call() {
        // spec: specs/ont/mcp.md#R11
        let seen = std::cell::RefCell::new(Vec::new());
        let exec = |_: Op, request: &[u8], _: &Context| {
            // No assertion here: a panic of the seam is caught by the call.
            seen.borrow_mut().push(IN_CALL.with(std::cell::Cell::get));
            if request == b"{\"panic\":true}" {
                panic!("seam");
            }
            Err(Failure::from(Refusal::new("seam_refusal")))
        };
        let config = Config {
            store: PathBuf::from("unused.sqlite"),
            now: Some(0),
            client: "unit".to_string(),
            read_only: false,
        };
        let mut server = Server::new(config, &exec);
        let call = |server: &mut Server, id: u64, arguments: Value| {
            let line = json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
                "params":{"name":"ont_describe","arguments":arguments}});
            let response = server.handle_line(line.to_string().as_bytes()).unwrap();
            response["result"]["isError"].as_bool().unwrap()
        };
        assert!(!IN_CALL.with(std::cell::Cell::get));
        assert!(call(&mut server, 1, json!({})));
        assert!(!IN_CALL.with(std::cell::Cell::get));
        assert!(call(&mut server, 2, json!({"panic":true})));
        assert!(!IN_CALL.with(std::cell::Cell::get));
        assert_eq!(*seen.borrow(), [true, true]);
        // The server answers the call after the panicked one.
        assert!(call(&mut server, 3, json!({})));
        assert_eq!(*seen.borrow(), [true, true, true]);
        assert!(!IN_CALL.with(std::cell::Cell::get));
    }

    #[test]
    fn an_over_long_line_is_consumed_to_its_newline_without_being_buffered() {
        // spec: specs/ont/mcp.md#R13
        let mut data = vec![b'a'; 10_000];
        data.extend_from_slice(b"\nnext\nlast");
        // A reader that hands out 8 bytes at a time.
        let mut reader = std::io::BufReader::with_capacity(8, Cursor::new(data));
        let mut buf = Vec::new();
        assert!(matches!(
            read_line(&mut reader, &mut buf, 16).unwrap(),
            Read::TooLarge
        ));
        assert!(buf.is_empty());
        assert!(buf.capacity() <= 16, "buffered {} bytes", buf.capacity());
        assert!(matches!(
            read_line(&mut reader, &mut buf, 16).unwrap(),
            Read::Complete
        ));
        assert_eq!(buf, b"next");
        assert!(matches!(
            read_line(&mut reader, &mut buf, 16).unwrap(),
            Read::Complete
        ));
        assert_eq!(buf, b"last");
        assert!(matches!(
            read_line(&mut reader, &mut buf, 16).unwrap(),
            Read::Eof
        ));
    }
}
