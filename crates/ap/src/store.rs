//! Every call of `ap request`, `ap intent`, `ap status` and the stage runner to the store engine
//! `ont`: one function per action they apply and one per read. An answer `store_busy` is asked again
//! up to five times after a short wait; nothing else is. Also the request form both verbs share: the
//! arguments, the members and their shapes.
//! Callers apply and validate the typed actions of the module `work` (`apply_action`, `validate_action`,
//! `close_run_action`) and read an object by its type (`get_of`, `head_of`, `head_now_of`, `search_of`).
use crate::host::{Failure, LIMIT, System, error, fail, id, ont_within, unread};
use serde_json::{Map, Value, json};
use std::{ffi::OsString, io::Read, time::Duration};

// The module generated from `ontology/work.schema.json` by `crates/ap/build.rs` is written for edition 2024 and
// names outside items only under `::std` and `::serde_json`: the crate takes `edition.workspace = true` (the root
// sets 2024) and `serde_json.workspace = true`, and no manifest line changes for it.
#[allow(
    clippy::allow_attributes_without_reason,
    reason = "the generated module opens with an allow without a reason (specs/ont/gen.md R3); an allow on the include! does not reach the included text, the one on this enclosing module does, and covers nothing else of this file"
)]
mod generated {
    include!(concat!(env!("OUT_DIR"), "/work.rs"));
}
/// The typed module of the schema `work`: its objects, properties, values and actions (`crate::store::work`;
/// the crate root has a module `work` of its own, the verb).
pub use generated::work;

/// The code of a refusal of the store; the refusal object is the failure's `detail`.
pub const REFUSED: &str = "store_refused";
const RETRIES: usize = 5;
const WAIT: Duration = Duration::from_millis(200);
/// Objects asked per default search page (`ap request`, `ap intent`): 15 heads of up to 65,536
/// canonical bytes plus wrappers stay under 1 MiB even for worst-case request objects.
pub const PAGE: u64 = 15;
/// Objects asked per search page for `ap status` and `ap measure` scans (fits well within
/// `host::ANSWER_LIMIT` of 8 MiB: 100 * 66.6 KB = 6.7 MB).
pub const STATUS_PAGE: u64 = 100;
/// Starting page size for bulk reads of compact objects (`review`, `run`, `unit`, etc.); adaptive halving
/// prevents any page from overflowing `host::ANSWER_LIMIT`.
pub const BULK_PAGE: u64 = 1_000;

/// Who applies: the request's `agent` and `session`, with the client `ap`, and the `role` the verb claims
/// (`specs/ap/roles.md` R3).
pub struct Actor<'a> {
    pub agent: &'a str,
    pub session: &'a str,
    pub role: &'a str,
}
impl Actor<'_> {
    /// The call of an action by this actor with the request id `request_id`, without `expected`.
    pub fn call(&self, request_id: String) -> work::Call {
        work::Call {
            request_id: Some(request_id),
            agent: Some(self.agent.to_owned()),
            session: Some(self.session.to_owned()),
            role: Some(self.role.to_owned()),
            expected: vec![],
        }
    }
}
/// The role `lead` of an apply, with the revision of the intent it was decided on: the apply passes it
/// as `expected`, so an intent changed since (a Lead renamed) ends `revision_conflict`.
pub struct Lead {
    pub intent: Value,
    pub revision: String,
}
/// The members of the envelope of the first answer a verb read: the engine's clock (seconds since
/// 1970) and the version of the schema `work`.
#[derive(Default)]
pub struct Seen {
    pub now: Option<u64>,
    pub schema: Option<u64>,
}
impl Seen {
    /// Notes the envelope of an answer, unless an earlier one was noted.
    fn note(&mut self, v: &Value) {
        if self.now.is_none() {
            (self.now, self.schema) = (v["now"].as_u64(), v["schema"]["work"]["version"].as_u64());
        }
    }
}
/// One call bound to 30 seconds; a `store_busy` answer is called again, at most five more times.
pub(crate) fn call(
    s: &mut impl System,
    store: Option<&str>,
    command: &[&str],
    body: &Value,
) -> Result<Value, Failure> {
    call_in(s, store, command, body, (RETRIES, 30_000))
}
/// One call with its own `(retries, milliseconds)`: the stage runner makes one attempt of 15 seconds.
pub(crate) fn call_in(
    s: &mut impl System,
    store: Option<&str>,
    command: &[&str],
    body: &Value,
    within: (usize, u64),
) -> Result<Value, Failure> {
    let v = answer_in(s, store, command, body, within)?;
    if !v["result"].is_object() {
        return Err(error("store_answer_unreadable", command[0]));
    }
    Ok(v)
}
/// Route non-root `ap` calls transparently through `/run/ap-door/door.sock` (override
/// `AP_DOOR_SERVICE`) when `AP_DOOR_SERVICE` is set or the default socket exists (`specs/ap/door.md` R11).
pub(crate) fn service_socket(s: &impl System) -> Option<String> {
    if rustix::process::geteuid().as_raw() == 0 {
        return None;
    }
    if let Some(path) = s
        .environment()
        .into_iter()
        .find_map(|(k, v)| (k == crate::door::SERVICE_SOCKET_ENV && !v.is_empty()).then_some(v))
    {
        return Some(path);
    }
    std::fs::symlink_metadata(crate::door::DEFAULT_SERVICE_SOCKET)
        .ok()
        .map(|_| crate::door::DEFAULT_SERVICE_SOCKET.to_owned())
}
fn call_store(
    s: &mut impl System,
    store: Option<&str>,
    command: &[&str],
    body: &Value,
    ms: u64,
    role_override: Option<&str>,
) -> Result<crate::host::Reply, Failure> {
    let Some(sock) = service_socket(s) else {
        let ctx = json!({ "store": store });
        return match role_override {
            Some(role) => {
                let mut a = crate::host::args(command);
                if let Some(path) = store {
                    a.extend(crate::host::args(&["--store", path]));
                }
                s.call_env("ont", &a, body, ms, &[("ONT_ROLE", role)])
            }
            None => ont_within(s, &ctx, command, body, ms),
        };
    };
    let mut req = match command {
        [op @ ("get" | "search" | "aggregate" | "log" | "describe" | "read")] => {
            json!({ "door": 1, "verb": "read", "op": op, "input": body })
        }
        ["action", op @ ("validate" | "apply"), ..] => {
            json!({ "door": 1, "verb": "action", "op": op, "input": body })
        }
        ["fn", name] => {
            json!({ "door": 1, "verb": "fn", "name": name, "input": body })
        }
        _ => {
            return Err(fail(
                "not_admitted",
                "verb",
                json!(command.first().copied().unwrap_or("")),
            ));
        }
    };
    let env = s.environment();
    let role = role_override.map(str::to_owned).or_else(|| {
        env.iter()
            .find_map(|(k, v)| (k == "ONT_ROLE" && !v.is_empty()).then(|| v.clone()))
    });
    let agent = env
        .iter()
        .find_map(|(k, v)| (k == "ONT_AGENT" && !v.is_empty()).then(|| v.clone()));
    if let Some(path) = store {
        req["store"] = json!(path);
    }
    if let Some(r) = role {
        req["role"] = json!(r);
    }
    if let Some(a) = agent {
        req["agent"] = json!(a);
    }
    crate::door::call_service(std::path::Path::new(&sock), &req, ms)
}
/// One call whose answer is `ok`, with or without a `result` object (`render` has none).
pub(crate) fn answer_in(
    s: &mut impl System,
    store: Option<&str>,
    command: &[&str],
    body: &Value,
    (retries, ms): (usize, u64),
) -> Result<Value, Failure> {
    let mut tries = 0;
    loop {
        let reply = call_store(s, store, command, body, ms, None)?;
        let v: Value = serde_json::from_slice(&reply.bytes)
            .map_err(|_| unread("store_answer_unreadable", command[0], &reply.bytes))?;
        if v["code"] == "store_busy" && tries < retries {
            tries += 1;
            s.pause(WAIT);
            continue;
        }
        let refused = v["status"] == "refused" && v["code"].is_string();
        if refused {
            return Err(fail(REFUSED, command[0], v));
        }
        if !reply.success || v["status"] != "ok" {
            return Err(error("store_answer_unreadable", command[0]));
        }
        return Ok(v);
    }
}
/// An applied action: its outcome (`applied` or `already_applied`) and its edits.
pub struct Applied {
    pub outcome: String,
    pub edits: Vec<Value>,
}
impl Applied {
    /// The id of the request the action created.
    pub fn created(&self) -> Option<&Value> {
        self.made("request")
    }
    /// The id of the object of type `kind` the action created.
    pub fn made(&self, kind: &str) -> Option<&Value> {
        self.edits
            .iter()
            .find(|e| e["change"] == "initial" && e["id"]["object_type"] == kind)
            .map(|e| &e["id"])
    }
}
fn apply(
    s: &mut impl System,
    store: Option<&str>,
    actor: &Actor,
    action: &str,
    request_id: String,
    parameters: Value,
) -> Result<Applied, Failure> {
    apply_as(s, store, actor, action, request_id, parameters, None)
}
/// An apply; with `lead`, the intent's revision as `expected`.
fn apply_as(
    s: &mut impl System,
    store: Option<&str>,
    actor: &Actor,
    action: &str,
    request_id: String,
    parameters: Value,
    lead: Option<&Lead>,
) -> Result<Applied, Failure> {
    let mut body = body(actor, action, request_id, parameters);
    if let Some(lead) = lead {
        body["expected"] = json!([{"id": lead.intent, "revision": lead.revision}]);
    }
    send(s, store, &body)
}
/// The action request as it is sent, with the actor's role and without `expected`.
pub fn body(actor: &Actor, action: &str, request_id: String, parameters: Value) -> Value {
    json!({"action_type": action, "request_id": request_id, "agent": actor.agent,
        "session": actor.session, "role": actor.role, "parameters": parameters})
}
/// One apply of a whole action request.
fn send(s: &mut impl System, store: Option<&str>, body: &Value) -> Result<Applied, Failure> {
    let v = call(s, store, &["action", "apply", "--client", "ap"], body)?;
    applied(&v)
}
/// One `ont action batch` request; validates `result.outcome` is `"applied"` or `"already_applied"`.
pub fn batch(s: &mut impl System, store: Option<&str>, body: &Value) -> Result<Value, Failure> {
    let v = call(s, store, &["action", "batch", "--client", "ap"], body)?;
    match v["result"]["outcome"].as_str() {
        Some("applied" | "already_applied") => Ok(v),
        _ => Err(error("store_answer_unreadable", "action")),
    }
}
fn applied(v: &Value) -> Result<Applied, Failure> {
    let outcome = v["result"]["outcome"].as_str().unwrap_or_default();
    let edits = v["result"]["edits"].as_array();
    match (outcome, edits) {
        ("applied" | "already_applied", Some(edits)) => Ok(Applied {
            outcome: outcome.to_owned(),
            edits: edits.clone(),
        }),
        _ => Err(error("store_answer_unreadable", "action")),
    }
}
/// The module's engine over the call path of `ont`: the words of the command, `--client ap` after `action apply` and
/// `action validate`, `--store` where `ont_within` puts it, and the `(retries, milliseconds)` of the call.
struct Ont<'a, S: System> {
    s: &'a mut S,
    store: Option<&'a str>,
    within: (usize, u64),
}
impl<S: System> work::Engine for Ont<'_, S> {
    type Error = Failure;
    fn call(&mut self, command: work::Command, request: Value) -> Result<Value, Failure> {
        let mut words = command.argv();
        if matches!(
            command,
            work::Command::ActionApply | work::Command::ActionValidate
        ) {
            words.extend(["--client", "ap"]);
        }
        call_in(self.s, self.store, &words, &request, self.within)
    }
}
/// An action applied by the module's `apply`, bound as `call`: 30 seconds, and up to five more calls on
/// `store_busy`. Its answer is read as `applied` reads it.
pub fn apply_action<A: work::Action>(
    s: &mut impl System,
    store: Option<&str>,
    call: &work::Call,
    action: &A,
) -> Result<Applied, Failure> {
    let within = (RETRIES, 30_000);
    let v = work::apply(&mut Ont { s, store, within }, action, call)?;
    applied(&v)
}
/// An action validated by the module's `validate`, bound as `call`: the engine's answer as it gives it.
pub fn validate_action<A: work::Action>(
    s: &mut impl System,
    store: Option<&str>,
    call: &work::Call,
    action: &A,
) -> Result<Value, Failure> {
    let within = (RETRIES, 30_000);
    work::validate(&mut Ont { s, store, within }, action, call)
}
/// The `close_run` of a stage as `once` sends it: the agent `ap-run` claiming the role `dispatch`,
/// without a session, one attempt of 15 seconds.
pub fn close_run_action(
    s: &mut impl System,
    store: Option<&str>,
    request_id: String,
    action: &work::actions::CloseRun,
) -> Result<Applied, Failure> {
    let call = work::Call {
        request_id: Some(request_id),
        agent: Some("ap-run".to_owned()),
        role: Some("dispatch".to_owned()),
        ..work::Call::default()
    };
    let within = (0, 15_000);
    let v = work::apply(&mut Ont { s, store, within }, action, &call)?;
    applied(&v)
}
/// The bytes of the request an action makes: `action_type`, `request_id`, `agent`,
/// `session`, `role` and the `parameters` of the action, without `expected`.
pub fn request_bytes<A: work::Action>(call: &work::Call, action: &A) -> usize {
    let body = json!({"action_type": A::NAME, "request_id": call.request_id, "agent": call.agent,
        "session": call.session, "role": call.role, "parameters": action.parameters()});
    serde_json::to_vec(&body).map_or(usize::MAX, |b| b.len())
}
/// The integer a number read from the store, a file or another program holds for a member the module types
/// `i64`; one it cannot hold is `store_answer_unreadable`, named by the action.
pub fn integer(n: impl TryInto<i64>, action: &str) -> Result<i64, Failure> {
    n.try_into()
        .map_err(|_| error("store_answer_unreadable", action))
}
/// The id of type `T` a value read from the store holds for a member the module types `Id`: an absent or null
/// value is none; another that `Id::from_value` does not read is `store_answer_unreadable`, named by the action.
pub fn id_of<T: work::ObjectType>(v: &Value, action: &str) -> Result<Option<work::Id<T>>, Failure> {
    match v {
        Value::Null => Ok(None),
        v => work::Id::from_value(v)
            .map(Some)
            .ok_or_else(|| error("store_answer_unreadable", action)),
    }
}
/// The stage runner's own action (`specs/ap/run-object.md`): one attempt bound to 15 seconds, as the
/// agent `ap-run` claiming `claim` (`dispatch`, or `api` for `ap api batch`), with the stage's `role` as
/// the parameter of the run.
fn once(
    s: &mut impl System,
    store: Option<&str>,
    (action, claim): (&str, &str),
    (rid, _role, parameters): (&str, &str, &Value),
) -> Result<Applied, Failure> {
    let body = json!({"action_type": action, "request_id": rid, "agent": "ap-run", "role": claim,
        "parameters": parameters});
    let v = call_in(
        s,
        store,
        &["action", "apply", "--client", "ap"],
        &body,
        (0, 15_000),
    )?;
    applied(&v)
}
/// Schema version 11 on: a `running` run of a stage, claimed as `dispatch` (`specs/ap/roles.md` R3).
pub fn start_run(
    s: &mut impl System,
    store: Option<&str>,
    call: (&str, &str, &Value),
) -> Result<Applied, Failure> {
    once(s, store, ("start_run", "dispatch"), call)
}
/// Schema version 11 on: the run closed with the stage's end, claimed as `dispatch`.
pub fn close_run(
    s: &mut impl System,
    store: Option<&str>,
    call: (&str, &str, &Value),
) -> Result<Applied, Failure> {
    once(s, store, ("close_run", "dispatch"), call)
}
/// The `start_run` of `ap api batch`, claimed as `api`.
pub fn start_run_api(
    s: &mut impl System,
    store: Option<&str>,
    call: (&str, &str, &Value),
) -> Result<Applied, Failure> {
    once(s, store, ("start_run", "api"), call)
}
/// The `close_run` of `ap api batch`, claimed as `api`.
pub fn close_run_api(
    s: &mut impl System,
    store: Option<&str>,
    call: (&str, &str, &Value),
) -> Result<Applied, Failure> {
    once(s, store, ("close_run", "api"), call)
}
/// True only when one `ont get` of the object answers `unavailable`; any other answer or failure of
/// that read (one attempt of 15 seconds) is not an absence.
pub fn absent(s: &mut impl System, store: Option<&str>, kind: &str, key: &str) -> bool {
    let body = json!({ "id": id(kind, key) });
    let reply = call_in(s, store, &["get"], &body, (0, 15_000));
    matches!(reply, Err(f) if f.code == REFUSED && f.detail["code"] == "unavailable")
}
/// The code of a failed call: the engine's for a refusal, else the failure's own.
pub fn code_of(f: &Failure) -> String {
    match f.code == REFUSED {
        true => f.detail["code"].as_str().unwrap_or(REFUSED).to_owned(),
        false => f.code.to_owned(),
    }
}
pub fn record_request(
    s: &mut impl System,
    store: Option<&str>,
    actor: &Actor,
    rid: String,
    p: Value,
) -> Result<Applied, Failure> {
    apply(s, store, actor, "record_request", rid, p)
}
pub fn supersede_request(
    s: &mut impl System,
    store: Option<&str>,
    actor: &Actor,
    rid: String,
    p: Value,
) -> Result<Applied, Failure> {
    apply(s, store, actor, "supersede_request", rid, p)
}
/// The subject of type `kind` (`intent`, `unit`, `finding` or `host`) with native key `key`; none for another type.
pub fn subject_of(kind: &str, key: &str) -> Option<work::interfaces::SubjectRef> {
    use work::{Id, objects};
    Some(match kind {
        "intent" => Id::<objects::Intent>::new(key).into(),
        "unit" => Id::<objects::Unit>::new(key).into(),
        "finding" => Id::<objects::Finding>::new(key).into(),
        "host" => Id::<objects::Host>::new(key).into(),
        _ => return None,
    })
}
/// Schema version 24 on: the request routed to its subject (`route_request`).
pub fn route_request(
    s: &mut impl System,
    store: Option<&str>,
    actor: &Actor,
    rid: String,
    (request, subject): (&str, work::interfaces::SubjectRef),
) -> Result<Applied, Failure> {
    let action = work::actions::RouteRequest {
        request: work::Id::new(request),
        subject,
        lane: None,
    };
    apply_action(s, store, &actor.call(rid), &action)
}
pub fn set_request_aside(
    s: &mut impl System,
    store: Option<&str>,
    actor: &Actor,
    rid: String,
    (request, reason): (&str, &str),
) -> Result<Applied, Failure> {
    let action = work::actions::SetRequestAside {
        request: work::Id::new(request),
        reason: reason.to_owned(),
    };
    apply_action(s, store, &actor.call(rid), &action)
}
/// The actions of the verbs of the Lead and of the services: each claims the role of its actor.
macro_rules! actions {
    ($($action:ident),*) => {$(
        pub fn $action(
            s: &mut impl System,
            store: Option<&str>,
            actor: &Actor,
            rid: String,
            p: Value,
        ) -> Result<Applied, Failure> {
            apply(s, store, actor, stringify!($action), rid, p)
        }
    )*};
}
actions!(
    draft_intent,
    amend_intent,
    amend_intent_metadata,
    clarify_intent,
    answer_questions,
    note_intent,
    name_lead,
    name_design,
    confirm_intent,
    add_criterion,
    check_criterion,
    waive_criterion,
    close_intent,
    retire_intent,
    end_delegation,
    complete_unit
);
/// Schema version 11 on: a store action (`start_unit`,
/// `resume_unit`, `record_head`, `stop_unit`, `accept_unit`, `reopen_unit`, `merge_unit`), with the
/// actor's role.
pub fn unit_action(
    s: &mut impl System,
    store: Option<&str>,
    actor: &Actor,
    action: &str,
    rid: String,
    p: Value,
) -> Result<Applied, Failure> {
    apply(s, store, actor, action, rid, p)
}
/// The Lead proceeds on a draft: with `confirm_intent_delegated`, the actions that also carry the intent's revision as
/// `expected`.
pub fn assume_intent(
    s: &mut impl System,
    store: Option<&str>,
    actor: &Actor,
    rid: String,
    p: Value,
    lead: &Lead,
) -> Result<Applied, Failure> {
    apply_as(s, store, actor, "assume_intent", rid, p, Some(lead))
}
pub fn confirm_intent_delegated(
    s: &mut impl System,
    store: Option<&str>,
    actor: &Actor,
    rid: String,
    p: Value,
    lead: &Lead,
) -> Result<Applied, Failure> {
    apply_as(
        s,
        store,
        actor,
        "confirm_intent_delegated",
        rid,
        p,
        Some(lead),
    )
}
/// Schema version 11 on: one `ont action validate` of a whole action request (`ap review`
/// reads the key its start will make); its answer as the engine gives it.
pub fn validate(s: &mut impl System, store: Option<&str>, body: &Value) -> Result<Value, Failure> {
    call(s, store, &["action", "validate", "--client", "ap"], body)
}
/// The native keys of the rows of a view (`ont render`), read from the first column (`Key`) of the
/// table it renders, the cell unescaped (`\|`, `\\`); a truncated rendering, or one whose rows differ from its
/// count, is not read.
pub fn view_keys(
    s: &mut impl System,
    store: Option<&str>,
    view: &str,
    args: Value,
) -> Result<Vec<String>, Failure> {
    let body = json!({"view": view, "args": args});
    let v = answer_in(s, store, &["render"], &body, (RETRIES, 30_000))?;
    let unreadable = || error("store_answer_unreadable", view);
    if v["truncated"] != false {
        return Err(fail(
            "store_answer_unqualified",
            view,
            v["truncated"].clone(),
        ));
    }
    let table = v["markdown"].as_str().ok_or_else(unreadable)?;
    let mut lines = table.lines().skip_while(|l| !l.starts_with("| Key |"));
    if lines.next().is_none() || lines.next().is_none_or(|l| !l.starts_with("| --- |")) {
        return Err(unreadable());
    }
    let mut keys = vec![];
    for line in lines.take_while(|l| l.starts_with("| ")) {
        let key = first_cell(line).unwrap_or_default();
        if key.is_empty() || key.contains(char::is_whitespace) {
            return Err(unreadable());
        }
        keys.push(key);
    }
    match v["rows"].as_u64() {
        Some(n) if n as usize == keys.len() => Ok(keys),
        _ => Err(unreadable()),
    }
}
/// The rows of a view (`ont render`), each a map from a column's header to its cell, unescaped (`\x`
/// gives `x`); a truncated rendering, or one whose rows differ from its count, is not read.
pub fn view_rows(
    s: &mut impl System,
    store: Option<&str>,
    view: &str,
    args: Value,
) -> Result<Vec<Map<String, Value>>, Failure> {
    let body = json!({"view": view, "args": args});
    let v = answer_in(s, store, &["render"], &body, (RETRIES, 30_000))?;
    let unreadable = || error("store_answer_unreadable", view);
    if v["truncated"] != false {
        return Err(fail(
            "store_answer_unqualified",
            view,
            v["truncated"].clone(),
        ));
    }
    let table = v["markdown"].as_str().ok_or_else(unreadable)?;
    let mut lines = table.lines().skip_while(|l| !l.starts_with("| "));
    let header = lines.next().and_then(cells).ok_or_else(unreadable)?;
    if lines.next().is_none_or(|l| !l.starts_with("| --- |")) {
        return Err(unreadable());
    }
    let mut rows = vec![];
    for line in lines.take_while(|l| l.starts_with("| ")) {
        let row = cells(line).filter(|r| r.len() == header.len());
        let row = row.ok_or_else(unreadable)?.into_iter().map(Value::from);
        rows.push(header.iter().cloned().zip(row).collect());
    }
    match v["rows"].as_u64() {
        Some(n) if n as usize == rows.len() => Ok(rows),
        _ => Err(unreadable()),
    }
}
/// The cells of a rendered row `| a | b |`, each without the one space on either side.
fn cells(row: &str) -> Option<Vec<String>> {
    let mut chars = row.strip_prefix('|')?.strip_suffix('|')?.chars();
    let (mut all, mut cell) = (vec![], String::new());
    while let Some(c) = chars.next() {
        match c {
            '\\' => cell.push(chars.next()?),
            '|' => all.push(std::mem::take(&mut cell)),
            c => cell.push(c),
        }
    }
    all.push(cell);
    let trim = |c: String| {
        c.strip_prefix(' ')
            .and_then(|c| c.strip_suffix(' '))
            .map(str::to_owned)
    };
    all.into_iter().map(trim).collect()
}
/// The fields of the head of one object (`kind`, `key`) by `ont get`, each the value or null; `None`
/// when the store does not have the object (its answer `unavailable`).
pub fn get(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    key: &str,
) -> Result<Option<Value>, Failure> {
    Ok(head(s, store, kind, key)?.map(|(_, fields)| fields))
}
/// `get` of the object of type `T` with native key `key`.
pub fn get_of<T: work::ObjectType>(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
) -> Result<Option<Value>, Failure> {
    get(s, store, T::NAME, key)
}
/// `head` of the object of type `T` with native key `key`.
pub fn head_of<T: work::ObjectType>(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
) -> Result<Option<(String, Value)>, Failure> {
    head(s, store, T::NAME, key)
}
/// `head_now` of the object of type `T` with native key `key`.
pub fn head_now_of<T: work::ObjectType>(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
) -> Result<Option<(String, Value, Option<u64>)>, Failure> {
    head_now(s, store, T::NAME, key)
}
/// `search` of the objects of type `T`.
pub fn search_of<T: work::ObjectType>(
    s: &mut impl System,
    store: Option<&str>,
    all: Vec<Value>,
) -> Result<Vec<Found>, Failure> {
    search(s, store, T::NAME, all)
}
/// The revision of the head of one object and its fields, as `get` reads them.
pub fn head(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    key: &str,
) -> Result<Option<(String, Value)>, Failure> {
    Ok(head_now(s, store, kind, key)?.map(|(revision, fields, _)| (revision, fields)))
}
/// One item of an `ont read` list (`engine/specs/ont/read-sql.md` R48).
#[derive(Clone, Debug)]
pub enum ReadItem<'a> {
    Get { kind: &'a str, key: &'a str },
    Search { request: Value },
    Log { request: Value },
}

impl ReadItem<'_> {
    fn to_json(&self) -> Value {
        match self {
            ReadItem::Get { kind, key } => {
                json!({"op": "get", "request": {"id": id(kind, key)}})
            }
            ReadItem::Search { request } => json!({"op": "search", "request": request}),
            ReadItem::Log { request } => json!({"op": "log", "request": request}),
        }
    }
}

/// One answered item of an `ont read` list: its exit status and JSON body.
#[derive(Clone, Debug)]
pub struct ReadAnswer {
    pub exit: u64,
    pub answer: Value,
}

const READ_LIST_MAX: usize = 32;

/// Sends 1 to 32 read items of `domain` in one `ont read` call (`engine/specs/ont/read-sql.md` R48)
/// through [`answer_in`] with `within` (`(retries, ms)`), returning the parsed per-item answers.
pub(crate) fn read_batch(
    s: &mut impl System,
    store: Option<&str>,
    domain: &str,
    items: &[ReadItem<'_>],
    within: (usize, u64),
) -> Result<Vec<ReadAnswer>, Failure> {
    if items.is_empty() || items.len() > READ_LIST_MAX {
        return Err(error("invalid_input", "reads"));
    }
    let reads: Vec<Value> = items.iter().map(ReadItem::to_json).collect();
    let body = json!({"domain": domain, "reads": reads});
    let v = answer_in(s, store, &["read"], &body, within)?;
    let answers = v["answers"]
        .as_array()
        .filter(|a| a.len() == items.len())
        .ok_or_else(|| error("store_answer_unreadable", "read"))?;
    answers
        .iter()
        .map(|a| {
            let exit = a["exit"]
                .as_u64()
                .ok_or_else(|| error("store_answer_unreadable", "read"))?;
            let answer = a
                .get("answer")
                .filter(|v| v.is_object())
                .cloned()
                .ok_or_else(|| error("store_answer_unreadable", "read"))?;
            Ok(ReadAnswer { exit, answer })
        })
        .collect()
}

/// Sends 1 to 32 read items of `domain` in one `ont read` call (`engine/specs/ont/read-sql.md` R48).
/// Retries `store_busy` up to `RETRIES` times; returns `Ok(None)` when the installed `ont`
/// refuses the command `read` (`invalid_argument` at `command`), the door service refuses
/// `op: "read"` (`invalid_request` at `op`; today's door service does not take `read`), the combined
/// answer exceeds `host::ANSWER_LIMIT` (`output_too_large`), or the door ends the list `bound`
/// (e.g. `SERVICE_STREAM_MAX`), so the caller can fall back to single calls for that one call. Any
/// item refused `read_list_timeout` (exit 2) is asked again once by its single call (with `output_too_large` page halving for
/// searches; no loop and no other item refusal is retried). Any other failure or unreadable
/// envelope is returned as `Err`.
pub fn read_list(
    s: &mut impl System,
    store: Option<&str>,
    domain: &str,
    items: &[ReadItem<'_>],
) -> Result<Option<Vec<ReadAnswer>>, Failure> {
    Ok(read_list_with_limits(s, store, domain, items)?
        .map(|v| v.into_iter().map(|(a, _)| a).collect()))
}

type ReadSlot = (ReadAnswer, Option<u64>);

fn read_list_raw(
    s: &mut impl System,
    store: Option<&str>,
    domain: &str,
    items: &[ReadItem<'_>],
) -> Result<Option<Vec<ReadAnswer>>, Failure> {
    match read_batch(s, store, domain, items, (RETRIES, 30_000)) {
        Ok(answers) => Ok(Some(answers)),
        Err(f)
            if (f.code == "invalid_request" && f.field == "op")
                || (f.code == "process_failed" && f.detail["cause"] == "output_too_large")
                || (f.code == "no_door" && f.field == "AP_DOOR_SERVICE" && f.detail == "bound")
                || (f.code == REFUSED
                    && f.detail["code"] == "invalid_argument"
                    && f.detail["field"] == "command") =>
        {
            Ok(None)
        }
        Err(f) => Err(f),
    }
}

fn resolve_read_slot(
    s: &mut impl System,
    store: Option<&str>,
    item: &ReadItem<'_>,
    slot: ReadAnswer,
) -> Result<ReadSlot, Failure> {
    if is_read_list_timeout(&slot) {
        retry_single_read(s, store, item)
    } else {
        Ok((slot, None))
    }
}

fn read_list_with_limits(
    s: &mut impl System,
    store: Option<&str>,
    domain: &str,
    items: &[ReadItem<'_>],
) -> Result<Option<Vec<ReadSlot>>, Failure> {
    let Some(raw) = read_list_raw(s, store, domain, items)? else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(raw.len());
    for (item, slot) in items.iter().zip(raw) {
        out.push(resolve_read_slot(s, store, item, slot)?);
    }
    Ok(Some(out))
}

fn is_read_list_timeout(item: &ReadAnswer) -> bool {
    item.exit == 2
        && item.answer["status"] == "refused"
        && item.answer["code"] == "read_list_timeout"
}

fn retry_single_read(
    s: &mut impl System,
    store: Option<&str>,
    item: &ReadItem<'_>,
) -> Result<ReadSlot, Failure> {
    let single =
        |s: &mut _, op: &str, req: &Value| match answer_in(s, store, &[op], req, (RETRIES, 30_000))
        {
            Ok(v) => Ok(ReadAnswer { exit: 0, answer: v }),
            Err(f) if f.code == REFUSED && f.detail.is_object() => Ok(ReadAnswer {
                exit: 2,
                answer: f.detail,
            }),
            Err(f) => Err(f),
        };
    match item {
        ReadItem::Get { kind, key } => {
            single(s, "get", &json!({"id": id(kind, key)})).map(|a| (a, None))
        }
        ReadItem::Log { request } => single(s, "log", request).map(|a| (a, None)),
        ReadItem::Search { request } => {
            let mut req = request.clone();
            let mut limit = req["limit"].as_u64().unwrap_or(PAGE).clamp(1, BULK_PAGE);
            loop {
                req["limit"] = json!(limit);
                match answer_in(s, store, &["search"], &req, (RETRIES, 30_000)) {
                    Err(f) if halves(&f, false) && limit > 1 => {
                        limit = (limit / 2).max(1);
                        continue;
                    }
                    Ok(v) => return Ok((ReadAnswer { exit: 0, answer: v }, Some(limit))),
                    Err(f) if f.code == REFUSED && f.detail.is_object() => {
                        return Ok((
                            ReadAnswer {
                                exit: 2,
                                answer: f.detail,
                            },
                            Some(limit),
                        ));
                    }
                    Err(f) => return Err(f),
                }
            }
        }
    }
}

fn unpack_read(op: &str, item: &ReadAnswer) -> Result<Value, Failure> {
    let v = &item.answer;
    if v["status"] == "refused" && v["code"].is_string() {
        return Err(fail(REFUSED, op, v.clone()));
    }
    if item.exit != 0 || v["status"] != "ok" || !v["result"].is_object() {
        return Err(error("store_answer_unreadable", op));
    }
    Ok(v.clone())
}

fn parse_head_now(
    kind: &str,
    key: &str,
    v: &Value,
) -> Result<(String, Value, Option<u64>), Failure> {
    let object = id(kind, key);
    let unreadable = || error("store_answer_unreadable", kind);
    let objects = v["result"]["objects"].as_array().ok_or_else(unreadable)?;
    let [o] = objects.as_slice() else {
        return Err(unreadable());
    };
    let head = o["head"]
        .as_str()
        .filter(|_| o["id"] == object)
        .ok_or_else(unreadable)?;
    let observation = o["observations"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|ob| ob["revision"] == head)
        .ok_or_else(unreadable)?;
    let fields = observation["fields"].as_object().ok_or_else(unreadable)?;
    Ok((head.to_owned(), values(fields), v["now"].as_u64()))
}

/// The head as `head` reads it, with the `now` of the answer (seconds since the epoch) when it has one.
pub fn head_now(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    key: &str,
) -> Result<Option<(String, Value, Option<u64>)>, Failure> {
    let v = match call(s, store, &["get"], &json!({ "id": id(kind, key) })) {
        Err(f) if f.code == REFUSED && f.detail["code"] == "unavailable" => return Ok(None),
        other => other?,
    };
    parse_head_now(kind, key, &v).map(Some)
}
/// The fields as one object, each the value or null.
pub(crate) fn values(fields: &Map<String, Value>) -> Value {
    let value = |v: &Value| match v["kind"] == "value" {
        true => v["value"].clone(),
        false => Value::Null,
    };
    fields.iter().map(|(k, v)| (k.clone(), value(v))).collect()
}
/// One object of a search: its native key and the fields of its head.
pub type Found = (String, Value);
/// Every object of `kind` the filter `all` matches, over every page: its native key and the fields
/// of its head. Each page must be qualified (`store_answer_unqualified`).
pub fn search(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    all: Vec<Value>,
) -> Result<Vec<Found>, Failure> {
    search_seen(s, store, kind, all, &mut Seen::default())
}
/// `search`, noting the envelope of the first answer in `seen`.
pub fn search_seen(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    all: Vec<Value>,
    seen: &mut Seen,
) -> Result<Vec<Found>, Failure> {
    search_paged(s, store, kind, all, None, (PAGE, false), seen)
}
/// `search_seen` with an explicit starting page size (`STATUS_PAGE` or `BULK_PAGE`), adaptively
/// halving on `output_too_large`.
pub fn search_limit(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    all: Vec<Value>,
    limit: u64,
    seen: &mut Seen,
) -> Result<Vec<Found>, Failure> {
    search_paged(s, store, kind, all, None, (limit, false), seen)
}
/// `search` projecting only the named `select` properties (`read-sql.md#R9`) at `limit` objects
/// per page, adaptively halving on `output_too_large` while requiring every page to be qualified.
pub fn search_selected(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    all: Vec<Value>,
    select: &[&str],
    limit: u64,
) -> Result<Vec<Found>, Failure> {
    search_paged(
        s,
        store,
        kind,
        all,
        Some(select),
        (limit, false),
        &mut Seen::default(),
    )
}
/// Bulk `search`: starts at `BULK_PAGE` (1,000 objects per page) and adaptively halves the page limit
/// if `ont` exceeds `host::ANSWER_LIMIT` (`output_too_large`), eliminating subprocess storms while
/// keeping every page qualified (`store_answer_unqualified`).
pub fn search_bulk(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    all: Vec<Value>,
) -> Result<Vec<Found>, Failure> {
    search_paged(
        s,
        store,
        kind,
        all,
        None,
        (BULK_PAGE, false),
        &mut Seen::default(),
    )
}
/// `search_bulk`, noting the envelope of the first answer in `seen`.
pub fn search_bulk_seen(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    all: Vec<Value>,
    seen: &mut Seen,
) -> Result<Vec<Found>, Failure> {
    search_paged(s, store, kind, all, None, (BULK_PAGE, false), seen)
}
/// `search_bulk` that also halves the limit of a page that ends on its time bound (a `timeout` of the one call), down
/// to 1, where the failure is returned; an unqualified page is refused as `search_bulk` refuses it.
pub fn search_bulk_timed(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    all: Vec<Value>,
) -> Result<Vec<Found>, Failure> {
    search_paged(
        s,
        store,
        kind,
        all,
        None,
        (BULK_PAGE, true),
        &mut Seen::default(),
    )
}
/// Whether a page that failed with `f` is asked again with half its limit: on `output_too_large` (`host::ANSWER_LIMIT`),
/// and with `late` also on `timeout` (the call's time bound).
pub(crate) fn halves(f: &Failure, late: bool) -> bool {
    f.code == "process_failed"
        && (f.detail["cause"] == "output_too_large" || (late && f.detail["cause"] == "timeout"))
}
fn take_search_page(
    kind: &str,
    v: &Value,
    q: &mut Value,
    found: &mut Vec<Found>,
    seen: &mut Seen,
) -> Result<bool, Failure> {
    seen.note(v);
    let r = &v["result"];
    if r["basis"]["qualified"] != true {
        return Err(fail("store_answer_unqualified", kind, r["basis"].clone()));
    }
    for o in r["objects"]
        .as_array()
        .ok_or_else(|| error("store_answer_unreadable", kind))?
    {
        let key = o["id"]["native_key"].as_str();
        let fields = o["head"]["fields"].as_object();
        let (Some(key), Some(fields)) = (key, fields) else {
            return Err(error("store_answer_unreadable", kind));
        };
        found.push((key.to_owned(), values(fields)));
    }
    match &r["continuation"] {
        Value::Null => Ok(true),
        c if c == &q["continuation"] => Err(error("store_answer_unreadable", kind)),
        c => {
            q["continuation"] = c.clone();
            Ok(false)
        }
    }
}

fn search_from_first(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    mut q: Value,
    first: Value,
    seen: &mut Seen,
) -> Result<Vec<Found>, Failure> {
    let mut limit = q["limit"].as_u64().unwrap_or(PAGE).clamp(1, BULK_PAGE);
    let mut found = vec![];
    if take_search_page(kind, &first, &mut q, &mut found, seen)? {
        return Ok(found);
    }
    loop {
        q["limit"] = json!(limit);
        let v = match call(s, store, &["search"], &q) {
            Err(f) if halves(&f, false) && limit > 1 => {
                limit = (limit / 2).max(1);
                continue;
            }
            other => other?,
        };
        if take_search_page(kind, &v, &mut q, &mut found, seen)? {
            return Ok(found);
        }
    }
}

fn search_paged(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    all: Vec<Value>,
    select: Option<&[&str]>,
    (start_limit, late): (u64, bool),
    seen: &mut Seen,
) -> Result<Vec<Found>, Failure> {
    let mut limit = start_limit.clamp(1, BULK_PAGE);
    let mut q = json!({"object_type": kind, "where": {"all": all}, "limit": limit});
    if let Some(fields) = select {
        q["select"] = json!(fields);
    }
    let mut found = vec![];
    loop {
        q["limit"] = json!(limit);
        let v = match call(s, store, &["search"], &q) {
            Err(f) if halves(&f, late) && limit > 1 => {
                limit = (limit / 2).max(1);
                continue;
            }
            other => other?,
        };
        if take_search_page(kind, &v, &mut q, &mut found, seen)? {
            return Ok(found);
        }
    }
}
/// Every head of `kind` the store answers, page by page from `page` objects a page (`BULK_PAGE` for the functions
/// and the routing pass, `specs/ap/measure.md` R9), and whether every page was qualified: unlike `search`, a page
/// that is not (a head past its freshness) is read and counted (`specs/ap/route.md` R17). Each page is one attempt
/// of 5 seconds and a `store_busy` answer one more; a page that fails on `output_too_large` or on that bound (a
/// `timeout`) is asked again with half the limit, and the read goes on at that limit; at the limit 1 the failure is
/// returned.
pub fn search_every(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    page: u64,
) -> Result<(Vec<Found>, bool), Failure> {
    every_page(s, store, kind, None, None, (page, true))
}
/// Every head of `kind` matching `filter` (none: all), with optional `select` projection,
/// paging from `BULK_PAGE` and halving on `output_too_large` or `timeout` as `search_every` does.
pub fn search_every_filtered(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    filter: Option<Value>,
    select: Option<&[&str]>,
) -> Result<(Vec<Found>, bool), Failure> {
    every_page(s, store, kind, filter, select, (BULK_PAGE, true))
}
/// Every head of `kind` the filter `filter` matches (none: every head), page by page (`page` objects a page, never
/// halved), read and counted as `search_every` reads them (`specs/ap/clause.md` R9).
pub fn search_every_where(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    filter: Option<Value>,
    page: u64,
) -> Result<(Vec<Found>, bool), Failure> {
    every_page(s, store, kind, filter, None, (page, false))
}
/// Every page of `kind` from `page` objects a page; with `halving`, a page that fails as `halves` names it is asked
/// again with half the limit.
fn every_page(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    filter: Option<Value>,
    select: Option<&[&str]>,
    (page, halving): (u64, bool),
) -> Result<(Vec<Found>, bool), Failure> {
    let mut limit = page;
    let mut q = json!({"object_type": kind, "limit": limit});
    if let Some(filter) = filter {
        q["where"] = filter;
    }
    if let Some(fields) = select {
        q["select"] = json!(fields);
    }
    let mut found = vec![];
    let mut qualified = true;
    loop {
        q["limit"] = json!(limit);
        let v = match call_in(s, store, &["search"], &q, (1, 5_000)) {
            Err(f) if halving && halves(&f, true) && limit > 1 => {
                limit = (limit / 2).max(1);
                continue;
            }
            other => other?,
        };
        let r = &v["result"];
        qualified &= r["basis"]["qualified"] == true;
        for o in r["objects"]
            .as_array()
            .ok_or_else(|| error("store_answer_unreadable", kind))?
        {
            let key = o["id"]["native_key"].as_str();
            let fields = o["head"]["fields"].as_object();
            let (Some(key), Some(fields)) = (key, fields) else {
                return Err(error("store_answer_unreadable", kind));
            };
            found.push((key.to_owned(), values(fields)));
        }
        match &r["continuation"] {
            Value::Null => return Ok((found, qualified)),
            c if c == &q["continuation"] => return Err(error("store_answer_unreadable", kind)),
            c => q["continuation"] = c.clone(),
        }
    }
}
/// Every head of `kind` the filter `filter` matches, page by page (`page` objects a page, each page one call bound
/// to `ms` and a `store_busy` answer one more), read whether or not the page is qualified (a head past its
/// freshness, or one that lacks a property the filter names), with the `now` of the first answer
/// (`specs/ap/resource.md` R8, R11).
pub fn search_pages(
    s: &mut impl System,
    store: Option<&str>,
    (kind, filter): (&str, Option<Value>),
    page: u64,
    ms: u64,
) -> Result<(Vec<Found>, Option<u64>), Failure> {
    let mut q = json!({"object_type": kind, "limit": page});
    if let Some(filter) = filter {
        q["where"] = filter;
    }
    let mut found = vec![];
    let mut seen = Seen::default();
    loop {
        let v = call_in(s, store, &["search"], &q, (1, ms))?;
        seen.note(&v);
        let r = &v["result"];
        for o in r["objects"]
            .as_array()
            .ok_or_else(|| error("store_answer_unreadable", kind))?
        {
            let key = o["id"]["native_key"].as_str();
            let fields = o["head"]["fields"].as_object();
            let (Some(key), Some(fields)) = (key, fields) else {
                return Err(error("store_answer_unreadable", kind));
            };
            found.push((key.to_owned(), values(fields)));
        }
        match &r["continuation"] {
            Value::Null => return Ok((found, seen.now)),
            c if c == &q["continuation"] => return Err(error("store_answer_unreadable", kind)),
            c => q["continuation"] = c.clone(),
        }
    }
}
/// One `ont around` from the objects of `kind` the filter `filter` matches along `path`, at most `limit` objects
/// (`specs/ap/clause.md` R9): each object's native key and the fields of its head, and the answer's `matched`. Its
/// `qualified` is not read. One attempt of three seconds and a `store_busy` answer one more.
pub fn around(
    s: &mut impl System,
    store: Option<&str>,
    (kind, filter): (&str, Value),
    path: &[&str],
    limit: u64,
) -> Result<(Vec<Found>, u64), Failure> {
    let q = json!({"from": {"object_type": kind, "where": filter}, "path": path, "limit": limit});
    let v = call_in(s, store, &["around"], &q, (1, 3_000))?;
    let r = &v["result"];
    let unreadable = || error("store_answer_unreadable", "around");
    let mut found = vec![];
    for o in r["objects"].as_array().ok_or_else(unreadable)? {
        let key = o["id"]["native_key"].as_str();
        let fields = o["head"]["fields"].as_object();
        let (Some(key), Some(fields)) = (key, fields) else {
            return Err(unreadable());
        };
        found.push((key.to_owned(), values(fields)));
    }
    let matched = r["basis"]["matched"].as_u64().ok_or_else(unreadable)?;
    Ok((found, matched))
}
/// `ont index` of the named sources (`specs/ap/route.md` R13), bound to `ms`: the engine's answer whether every
/// source held (`status` `ok`) or one failed (`source_failed`, each source's own `status`, `code` and `cause`);
/// any other refusal is `store_refused`.
pub fn index(
    s: &mut impl System,
    store: Option<&str>,
    sources: &[&str],
    ms: u64,
) -> Result<Value, Failure> {
    let mut command = vec!["index"];
    for source in sources {
        command.extend(["--source", source]);
    }
    let reply = ont_within(s, &json!({ "store": store }), &command, &Value::Null, ms)?;
    let v: Value = serde_json::from_slice(&reply.bytes)
        .map_err(|_| unread("store_answer_unreadable", "index", &reply.bytes))?;
    let answered = (v["status"] == "ok" || v["status"] == "source_failed")
        && v["result"]["sources"].is_array();
    if answered {
        return Ok(v);
    }
    if v["status"] == "refused" && v["code"].is_string() {
        return Err(fail(REFUSED, "index", v));
    }
    Err(error("store_answer_unreadable", "index"))
}
/// The keys of the criteria added to the intent `key`, oldest first, as the engine's log of the action
/// `add_criterion` gives them (newest first; `added_at` is only to the second, so it cannot order the
/// criteria of one call). Every page is read; a criterion the log does not hold (a scan the engine
/// limited) is not listed.
pub fn criteria_logged(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
) -> Result<Vec<String>, Failure> {
    criteria_logged_matching(s, store, key, None)
}
/// Like `criteria_logged`, restricted to the criterion keys in `needed`, breaking out of the
/// `ont log` pagination loop as soon as every needed key has been seen.
pub fn criteria_logged_subset(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    needed: &std::collections::HashSet<String>,
) -> Result<Vec<String>, Failure> {
    if needed.is_empty() {
        return Ok(vec![]);
    }
    criteria_logged_matching(s, store, key, Some(needed))
}
fn criteria_log_query(key: &str, limit: u64) -> Value {
    json!({"action_type": "add_criterion", "outcome": "applied", "parameters": true,
        "param_intent_key": key, "limit": limit})
}

fn take_log_page(
    key: &str,
    needed: Option<&std::collections::HashSet<String>>,
    v: &Value,
    q: &mut Value,
    seen: &mut Option<std::collections::HashSet<String>>,
    newest_first: &mut Vec<String>,
) -> Result<bool, Failure> {
    let r = &v["result"];
    let unreadable = || error("store_answer_unreadable", "log");
    for row in r["rows"].as_array().ok_or_else(unreadable)? {
        if row["parameters"]["intent"]["native_key"] != key {
            continue;
        }
        for e in row["edits"].as_array().into_iter().flatten() {
            let made = e["change"] == "initial" && e["id"]["object_type"] == "criterion";
            if let Some(k) = e["id"]["native_key"].as_str().filter(|_| made) {
                if let (Some(need), Some(found)) = (needed, seen.as_mut()) {
                    if need.contains(k) && found.insert(k.to_owned()) {
                        newest_first.push(k.to_owned());
                        if found.len() == need.len() {
                            return Ok(true);
                        }
                    }
                } else {
                    newest_first.push(k.to_owned());
                }
            }
        }
    }
    match &r["continuation"] {
        Value::Null => Ok(true),
        c if c == &q["continuation"] => Err(unreadable()),
        c => {
            q["continuation"] = c.clone();
            Ok(false)
        }
    }
}

fn criteria_logged_from_first(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    needed: Option<&std::collections::HashSet<String>>,
    mut q: Value,
    first: Value,
) -> Result<Vec<String>, Failure> {
    let mut newest_first = vec![];
    let mut seen = needed.map(|n| std::collections::HashSet::with_capacity(n.len()));
    if take_log_page(key, needed, &first, &mut q, &mut seen, &mut newest_first)? {
        newest_first.reverse();
        return Ok(newest_first);
    }
    loop {
        let v = call(s, store, &["log"], &q)?;
        if take_log_page(key, needed, &v, &mut q, &mut seen, &mut newest_first)? {
            break;
        }
    }
    newest_first.reverse();
    Ok(newest_first)
}

fn criteria_logged_matching(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    needed: Option<&std::collections::HashSet<String>>,
) -> Result<Vec<String>, Failure> {
    let limit = if needed.is_some() { 1000 } else { 200 };
    let mut q = criteria_log_query(key, limit);
    let mut newest_first = vec![];
    let mut seen = needed.map(|n| std::collections::HashSet::with_capacity(n.len()));
    loop {
        let v = call(s, store, &["log"], &q)?;
        if take_log_page(key, needed, &v, &mut q, &mut seen, &mut newest_first)? {
            break;
        }
    }
    newest_first.reverse();
    Ok(newest_first)
}
/// The applied rows of the action log of one `action_type` (`ap status --indicators`), newest first as
/// the engine gives them, and how many rows the engine withheld in all.
#[derive(Default)]
pub struct Logged {
    pub rows: Vec<Value>,
    pub withheld: u64,
}
/// Every applied row of `action` with its parameters, over every page of 100; a continuation the engine
/// repeats, or an answer without `rows` or without a `withheld` count, is `store_answer_unreadable`.
pub fn logged(s: &mut impl System, store: Option<&str>, action: &str) -> Result<Logged, Failure> {
    logged_in(s, store, action, None)
}
/// Applied rows of `action` in `domain` within `[since, until]` (UTC RFC 3339), paged at `BULK_PAGE`.
pub fn logged_window(
    s: &mut impl System,
    store: Option<&str>,
    action: &str,
    domain: &str,
    since: &str,
    until: &str,
) -> Result<Logged, Failure> {
    logged_in(s, store, action, Some((domain, since, until)))
}
fn logged_in(
    s: &mut impl System,
    store: Option<&str>,
    action: &str,
    window: Option<(&str, &str, &str)>,
) -> Result<Logged, Failure> {
    let limit = if window.is_some() { BULK_PAGE } else { 100 };
    let mut q =
        json!({"action_type": action, "outcome": "applied", "parameters": true, "limit": limit});
    if let Some((domain, since, until)) = window {
        q["domain"] = json!(domain);
        q["since"] = json!(since);
        q["until"] = json!(until);
    }
    let (mut rows, mut withheld) = (vec![], 0);
    loop {
        let v = call(s, store, &["log"], &q)?;
        let r = &v["result"];
        let unreadable = || error("store_answer_unreadable", "log");
        rows.extend(r["rows"].as_array().ok_or_else(unreadable)?.iter().cloned());
        withheld += r["withheld"].as_u64().ok_or_else(unreadable)?;
        match &r["continuation"] {
            Value::Null => return Ok(Logged { rows, withheld }),
            c if c == &q["continuation"] => return Err(unreadable()),
            c => q["continuation"] = c.clone(),
        }
    }
}
/// The highest applied `action_log.seq` visible to the calling role via `ont log` with
/// `{"outcome":"applied","limit":1,"head_seq":true}` (`MF-05`), plus the envelope's `now` clock.
/// Returns `Ok((Some(seq), Some(now)))` when the caller has full domain log visibility, or
/// `Ok((None, now))` when `head_seq` is withheld (`null`) or unsupported by an older engine.
pub fn log_head_seq(
    s: &mut impl System,
    store: Option<&str>,
) -> Result<(Option<u64>, Option<u64>), Failure> {
    let q = json!({"outcome": "applied", "limit": 1, "head_seq": true});
    let v = match call(s, store, &["log"], &q) {
        Ok(v) => v,
        Err(f)
            if f.code == REFUSED
                && f.detail["code"] == "invalid_request"
                && f.detail["field"] == "/head_seq" =>
        {
            return Ok((None, None));
        }
        Err(f) => return Err(f),
    };
    let at = v["now"]
        .as_u64()
        .ok_or_else(|| error("store_answer_unreadable", "now"))?;
    let head_seq = match v["result"].get("head_seq") {
        None | Some(Value::Null) => None,
        Some(n) => Some(
            n.as_u64()
                .ok_or_else(|| error("store_answer_unreadable", "log"))?,
        ),
    };
    Ok((head_seq, Some(at)))
}
/// The derived `action_id` (`action.md` R9) for `(client, agent, request_id)`: `act-rq-` plus the
/// first 32 hex digits of SHA-256 over each field prefixed by `<byte_len>:`.
pub fn request_action_id(client: &str, agent: &str, request_id: &str) -> String {
    let input = format!(
        "{}:{client}{}:{agent}{}:{request_id}",
        client.len(),
        agent.len(),
        request_id.len()
    );
    format!("act-rq-{}", &crate::host::digest(input.as_bytes())[..32])
}
/// True when `action_log` already holds an `applied` row of `action_type` for the derived
/// `action_id` of `(client, agent, request_id)` (one `ont log` lookup, `limit: 1`).
pub fn action_applied(
    s: &mut impl System,
    store: Option<&str>,
    client: &str,
    agent: &str,
    request_id: &str,
    action_type: &str,
) -> Result<bool, Failure> {
    let action_id = request_action_id(client, agent, request_id);
    let q = json!({"action_id": action_id, "outcome": "applied", "limit": 1});
    let v = call(s, store, &["log"], &q)?;
    let rows = v["result"]["rows"]
        .as_array()
        .ok_or_else(|| error("store_answer_unreadable", "log"))?;
    Ok(rows
        .iter()
        .any(|row| row["action_type"] == action_type && row["outcome"] == "applied"))
}
/// The milliseconds one `ont fn` call is bound to: the engine's own bound for a function is 600 seconds.
const FUNCTION_MS: u64 = 630_000;
/// `ont fn <name>` with `{"parameters": <parameters>}`: the member `answer` of the engine's line
/// `{"function","domain","answer","elapsed_ms"}`. One attempt, no retry. A refusal of the engine is the store's
/// refusal with the engine's code; another shape is `store_answer_unreadable`.
pub fn function(
    s: &mut impl System,
    store: Option<&str>,
    name: &str,
    parameters: &Value,
) -> Result<Value, Failure> {
    let unreadable = || error("store_answer_unreadable", "fn");
    let body = json!({ "parameters": parameters });
    let reply = call_store(s, store, &["fn", name], &body, FUNCTION_MS, None)?;
    let v: Value = serde_json::from_slice(&reply.bytes)
        .map_err(|_| unread("store_answer_unreadable", "fn", &reply.bytes))?;
    if v["status"] == "refused" && v["code"].is_string() {
        return Err(fail(REFUSED, "fn", v));
    }
    match v.get("answer") {
        Some(answer) if reply.success && v["function"] == name => Ok(answer.clone()),
        _ => Err(unreadable()),
    }
}
/// Like `function`, supplying `ONT_ROLE=<default_role>` when `ONT_ROLE` is absent or empty.
pub fn function_with_default_role(
    s: &mut impl System,
    store: Option<&str>,
    name: &str,
    parameters: &Value,
    default_role: &str,
) -> Result<Value, Failure> {
    if s.environment()
        .iter()
        .any(|(k, v)| k == "ONT_ROLE" && !v.is_empty())
    {
        return function(s, store, name, parameters);
    }
    let unreadable = || error("store_answer_unreadable", "fn");
    let body = json!({ "parameters": parameters });
    let reply = call_store(
        s,
        store,
        &["fn", name],
        &body,
        FUNCTION_MS,
        Some(default_role),
    )?;
    let v: Value = serde_json::from_slice(&reply.bytes)
        .map_err(|_| unread("store_answer_unreadable", "fn", &reply.bytes))?;
    if v["status"] == "refused" && v["code"].is_string() {
        return Err(fail(REFUSED, "fn", v));
    }
    match v.get("answer") {
        Some(answer) if reply.success && v["function"] == name => Ok(answer.clone()),
        _ => Err(unreadable()),
    }
}
/// Milliseconds `sql_check_host` may take when gating host placement or alerts.
const HOST_HOLD_MS: u64 = 10_000;
/// Active holds targeting `host` via `sql_check_host` (`ontology/work.schema.json`).
/// Uses a 10 s bound (not `FUNCTION_MS`) so admission checks never wedge on a hung store.
pub fn host_active_holds(
    s: &mut impl System,
    store: Option<&str>,
    host: &str,
) -> Result<u64, String> {
    let body = json!({ "parameters": { "host": host } });
    let ctx = json!({ "store": store });
    let reply = ont_within(s, &ctx, &["fn", "sql_check_host"], &body, HOST_HOLD_MS)
        .map_err(|f| code_of(&f))?;
    let v: Value =
        serde_json::from_slice(&reply.bytes).map_err(|_| "store_answer_unreadable".to_owned())?;
    if v["status"] == "refused" && v["code"].is_string() {
        return Err(v["code"].as_str().unwrap_or("refused").to_owned());
    }
    if !reply.success || v["function"] != "sql_check_host" {
        return Err("store_answer_unreadable".to_owned());
    }
    v["answer"]["active_holds"]
        .as_u64()
        .ok_or_else(|| "store_answer_unreadable".to_owned())
}
/// The first cell of a row of a rendered table: `| a | b |` gives `a`; `\|` and `\\` are unescaped.
fn first_cell(row: &str) -> Option<String> {
    let mut chars = row.strip_prefix("| ")?.chars().peekable();
    let mut cell = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => cell.push(chars.next().filter(|e| matches!(e, '|' | '\\'))?),
            ' ' if chars.peek() == Some(&'|') => return Some(cell),
            c => cell.push(c),
        }
    }
    None
}
/// How `ap intent show` gives who confirmed an intent: `no` unless it is `confirmed` or `met`.
pub fn confirmed(v: &Value) -> &'static str {
    match (v["status"].as_str(), v["confirmed_delegated"] == true) {
        (Some("confirmed" | "met"), true) => "by delegation",
        (Some("confirmed" | "met"), false) => "by the user",
        _ => "no",
    }
}
fn intent_shown_queries(key: &str) -> (Value, Value, Value) {
    let eq = |k: &str, v: Value| json!({"eq": [k, v]});
    let intent_id = id("intent", key);
    let q_criteria = json!({
        "object_type": "criterion",
        "where": {"all": [eq("intent", intent_id.clone())]},
        "limit": PAGE,
    });
    // Place the optional ref filter first so `candidate_condition` selects its index pushdown
    // (`engine/specs/ont/read-sql.md` R46; absent optional refs are null under R11).
    let q_intent_req = json!({
        "object_type": "request",
        "where": {"all": [
            eq("intent", intent_id.clone()),
            eq("status", json!("current")),
            eq("route", json!("intent")),
        ]},
        "select": ["intent", "topic", "kind", "said_at", "words_verified"],
        "limit": BULK_PAGE,
    });
    // Schema version 24 on: a request routed to the intent as its subject.
    let q_subject_req = json!({
        "object_type": "request",
        "where": {"all": [
            eq("subject", intent_id),
            eq("status", json!("current")),
            eq("route", json!("subject")),
        ]},
        "select": ["subject", "topic", "kind", "said_at", "words_verified"],
        "limit": BULK_PAGE,
    });
    (q_criteria, q_intent_req, q_subject_req)
}

fn finish_intent_shown(
    key: &str,
    mut v: Value,
    mut criteria: Vec<Found>,
    mut requests: Vec<Found>,
    mut routed: Vec<Found>,
) -> Value {
    let by = |t: &'static str| {
        move |o: &Found| (o.1[t].as_str().unwrap_or_default().to_owned(), o.0.clone())
    };
    criteria.sort_by_key(by("added_at"));
    requests.retain(|(_, f)| f["intent"]["native_key"] == key);
    routed.retain(|(_, f)| {
        f["subject"]["object_type"] == "intent" && f["subject"]["native_key"] == key
    });
    requests.append(&mut routed);
    requests.sort_by_key(by("said_at"));
    let criterion = |(k, f): Found| {
        json!({"criterion": k, "statement": f["statement"], "check": f["check"], "baseline": f["baseline"],
            "state": f["state"], "evidence": f["evidence"], "checked_at": f["checked_at"]})
    };
    let request = |(k, f): Found| {
        json!({"request": k, "topic": f["topic"], "kind": f["kind"], "said_at": f["said_at"],
            "words_verified": f["words_verified"]})
    };
    v["intent"] = json!(key);
    v["criteria"] = criteria.into_iter().map(criterion).collect();
    v["requests"] = requests.into_iter().map(request).collect();
    v["confirmed"] = json!(confirmed(&v));
    v
}

fn assemble_intent_shown(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    v: Value,
    (mut q_criteria, mut q_intent_req, mut q_subject_req): (Value, Value, Value),
    answers: &[ReadSlot],
) -> Result<Option<Value>, Failure> {
    if let Some(lim) = answers[0].1 {
        q_criteria["limit"] = json!(lim);
    }
    if let Some(lim) = answers[1].1 {
        q_intent_req["limit"] = json!(lim);
    }
    if let Some(lim) = answers[2].1 {
        q_subject_req["limit"] = json!(lim);
    }
    let criteria_first = at(unpack_read("search", &answers[0].0), "criteria")?;
    let criteria = at(
        search_from_first(
            s,
            store,
            "criterion",
            q_criteria,
            criteria_first,
            &mut Seen::default(),
        ),
        "criteria",
    )?;
    let intent_req_first = at(unpack_read("search", &answers[1].0), "requests")?;
    if intent_req_first["result"]["basis"]["qualified"] != true {
        return Ok(None);
    }
    let requests = at(
        search_from_first(
            s,
            store,
            "request",
            q_intent_req,
            intent_req_first,
            &mut Seen::default(),
        ),
        "requests",
    )?;
    let subject_req_first = at(unpack_read("search", &answers[2].0), "requests")?;
    if subject_req_first["result"]["basis"]["qualified"] != true {
        return Ok(None);
    }
    let routed = at(
        search_from_first(
            s,
            store,
            "request",
            q_subject_req,
            subject_req_first,
            &mut Seen::default(),
        ),
        "requests",
    )?;
    Ok(Some(finish_intent_shown(
        key, v, criteria, requests, routed,
    )))
}

fn order_criteria(v: &mut Value, logged: &[String]) {
    let place = |c: &Value| logged.iter().position(|k| c["criterion"] == *k);
    if let Some(list) = v["criteria"].as_array_mut() {
        // Stable: a criterion the log does not hold keeps its place, ahead of the logged ones.
        list.sort_by_key(place);
    }
}

fn criteria_needed(v: &Value) -> std::collections::HashSet<String> {
    v["criteria"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["criterion"].as_str().map(str::to_owned))
        .collect()
}

/// The intent `key`, whose fields `v` were read, as `ap intent show` prints it: with `intent`, its
/// `criteria` (by `added_at`), the `requests` routed to it (by `said_at`) and `confirmed`.
/// Sends its three searches in one `ont read` call, falling back once to single calls when the
/// installed `ont` or door service does not accept `read`, or when either `request` search item is
/// answered `ok` but unqualified.
pub fn intent_shown(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    v: Value,
) -> Result<Value, Failure> {
    let (q_criteria, q_intent_req, q_subject_req) = intent_shown_queries(key);
    let items = [
        ReadItem::Search {
            request: q_criteria.clone(),
        },
        ReadItem::Search {
            request: q_intent_req.clone(),
        },
        ReadItem::Search {
            request: q_subject_req.clone(),
        },
    ];
    match at(
        read_list_with_limits(s, store, work::DOMAIN, &items),
        "criteria",
    )? {
        Some(answers) => match assemble_intent_shown(
            s,
            store,
            key,
            v.clone(),
            (q_criteria, q_intent_req, q_subject_req),
            &answers,
        )? {
            Some(shown) => Ok(shown),
            None => intent_shown_single(s, store, key, v),
        },
        None => intent_shown_single(s, store, key, v),
    }
}

/// Single-call fallback for [`intent_shown`], using the `status`/`route`-only `request` searches
/// from before `ont read` and engine PR #1155 and keeping the intent's rows in [`finish_intent_shown`].
pub fn intent_shown_single(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    v: Value,
) -> Result<Value, Failure> {
    let eq = |k: &str, v: Value| json!({"eq": [k, v]});
    let intent_id = id("intent", key);
    let criteria = at(
        search(s, store, "criterion", vec![eq("intent", intent_id)]),
        "criteria",
    )?;
    let all = vec![eq("status", json!("current")), eq("route", json!("intent"))];
    let requests = at(
        search_selected(
            s,
            store,
            "request",
            all,
            &["intent", "topic", "kind", "said_at", "words_verified"],
            BULK_PAGE,
        ),
        "requests",
    )?;
    // Schema version 24 on: a request routed to the intent as its subject.
    let all = vec![
        eq("status", json!("current")),
        eq("route", json!("subject")),
    ];
    let routed = at(
        search_selected(
            s,
            store,
            "request",
            all,
            &["subject", "topic", "kind", "said_at", "words_verified"],
            BULK_PAGE,
        ),
        "requests",
    )?;
    Ok(finish_intent_shown(key, v, criteria, requests, routed))
}

/// Reads everything `ap intent show` needs for `key` in one `ont read` call (`get intent`,
/// `search criterion`, both `search request`, and `log add_criterion`), falling back once to
/// single calls when the installed `ont` or door service does not accept `read`, or when either
/// `request` search item is answered `ok` but unqualified.
pub fn intent_show(s: &mut impl System, store: Option<&str>, key: &str) -> Result<Value, Failure> {
    let (q_criteria, q_intent_req, q_subject_req) = intent_shown_queries(key);
    let q_log = criteria_log_query(key, BULK_PAGE);
    let items = [
        ReadItem::Get {
            kind: "intent",
            key,
        },
        ReadItem::Search {
            request: q_criteria.clone(),
        },
        ReadItem::Search {
            request: q_intent_req.clone(),
        },
        ReadItem::Search {
            request: q_subject_req.clone(),
        },
        ReadItem::Log {
            request: q_log.clone(),
        },
    ];
    let Some(raw) = at(read_list_raw(s, store, work::DOMAIN, &items), "intent")? else {
        return intent_show_single(s, store, key);
    };
    let [
        raw_intent,
        raw_criteria,
        raw_intent_req,
        raw_subject_req,
        raw_log,
    ]: [ReadAnswer; 5] = raw
        .try_into()
        .map_err(|_| error("store_answer_unreadable", "intent"))?;
    let intent_slot = at(resolve_read_slot(s, store, &items[0], raw_intent), "intent")?;
    let intent_val = match unpack_read("get", &intent_slot.0) {
        Err(f) if f.code == REFUSED && f.detail["code"] == "unavailable" => {
            return Err(error("unknown_intent", "intent"));
        }
        other => at(other, "intent")?,
    };
    let (_, fields, _) = at(parse_head_now("intent", key, &intent_val), "intent")?;
    let search_slots = [
        at(
            resolve_read_slot(s, store, &items[1], raw_criteria),
            "intent",
        )?,
        at(
            resolve_read_slot(s, store, &items[2], raw_intent_req),
            "intent",
        )?,
        at(
            resolve_read_slot(s, store, &items[3], raw_subject_req),
            "intent",
        )?,
    ];
    let Some(mut v) = assemble_intent_shown(
        s,
        store,
        key,
        fields,
        (q_criteria, q_intent_req, q_subject_req),
        &search_slots,
    )?
    else {
        return intent_show_single(s, store, key);
    };
    let needed = criteria_needed(&v);
    // 0 or 1 criteria has only one order, so R18 ignores the log answer and does not retry it.
    if needed.len() <= 1 {
        return Ok(v);
    }
    let log_slot = at(resolve_read_slot(s, store, &items[4], raw_log), "intent")?;
    let log_first = at(unpack_read("log", &log_slot.0), "criteria")?;
    let logged = at(
        criteria_logged_from_first(s, store, key, Some(&needed), q_log, log_first),
        "criteria",
    )?;
    order_criteria(&mut v, &logged);
    Ok(v)
}

/// Single-call fallback for [`intent_show`], delegating to [`intent_shown_single`] for the
/// `status`/`route`-only `request` searches from before `ont read` and engine PR #1155.
pub fn intent_show_single(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
) -> Result<Value, Failure> {
    let intent = at(get(s, store, "intent", key), "intent")?;
    let v = intent.ok_or_else(|| error("unknown_intent", "intent"))?;
    let mut v = intent_shown_single(s, store, key, v)?;
    let needed = criteria_needed(&v);
    if needed.len() <= 1 {
        return Ok(v);
    }
    let logged = at(criteria_logged_subset(s, store, key, &needed), "criteria")?;
    order_criteria(&mut v, &logged);
    Ok(v)
}
pub fn bad(f: &str) -> Failure {
    error("invalid_input", f)
}
/// The members of `v` are among `allowed`; another is `invalid_input` with its name after `at`.
pub fn only(v: &Value, allowed: &str, at: &str) -> Result<(), Failure> {
    let obj = v.as_object().ok_or_else(|| bad(at.trim_end_matches('.')))?;
    let other = obj.keys().find(|k| !allowed.split(' ').any(|a| a == *k));
    other.map_or(Ok(()), |k| Err(bad(&format!("{at}{k}"))))
}
/// A string of 1 to `max` bytes of ASCII letters, digits and the bytes of `extra`.
pub fn shaped<'a>(r: &'a Value, k: &str, max: usize, extra: &str) -> Result<&'a str, Failure> {
    let ok = |c: u8| c.is_ascii_alphanumeric() || extra.as_bytes().contains(&c);
    r[k].as_str()
        .filter(|v| (1..=max).contains(&v.len()) && v.bytes().all(ok))
        .ok_or_else(|| bad(k))
}
/// A string of 1 to `max` bytes; one too long says its size.
pub fn sized<'a>(v: &'a Value, f: &str, max: usize) -> Result<&'a str, Failure> {
    let t = v.as_str().filter(|t| !t.is_empty()).ok_or_else(|| bad(f))?;
    let detail = json!({"bytes": t.len(), "limit": max});
    (t.len() <= max)
        .then_some(t)
        .ok_or_else(|| fail("invalid_input", f, detail))
}
/// The failure of a step, named by the step when it came from the store.
pub fn at<T>(r: Result<T, Failure>, step: &str) -> Result<T, Failure> {
    r.map_err(|mut f| {
        if f.code == REFUSED || f.code.starts_with("store_answer") {
            f.field = step.into();
        }
        f
    })
}
const SUPERSEDE_MAX_STEPS: usize = 5;
pub(crate) const SUPERSEDE_LOOKUP_MS: u64 = 5_000;

/// Follows `supersedes` forward from `key` (at most `SUPERSEDE_MAX_STEPS` steps) using `ont search`
/// on `{"eq": ["supersedes", id("request", cur)]}` within one 5 s total bound (no retry, ignoring
/// `qualified` since `supersedes` is optional). Returns `Some(end)` only when at least one
/// successor was found and `end` was read with `status` `current`; returns `None` on any read
/// failure, timeout, cycle, ambiguity, no successor, or a chain ending in a non-current request.
pub fn current_request(s: &mut impl System, store: Option<&str>, key: &str) -> Option<String> {
    let deadline = s.now() + Duration::from_millis(SUPERSEDE_LOOKUP_MS);
    current_request_until(s, store, key, deadline)
}

/// As `current_request`, bounded by `deadline` so several lookups share one 5 s total budget.
pub(crate) fn current_request_until(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    deadline: std::time::Instant,
) -> Option<String> {
    let mut cur = key.to_owned();
    let mut seen = std::collections::HashSet::new();
    seen.insert(cur.clone());
    for _ in 0..SUPERSEDE_MAX_STEPS {
        let rem = u64::try_from(deadline.saturating_duration_since(s.now()).as_millis())
            .unwrap_or(u64::MAX);
        if rem == 0 {
            return None;
        }
        let q = json!({
            "object_type": "request",
            "where": {"all": [{"eq": ["supersedes", id("request", &cur)]}]},
            "select": ["status"],
            "limit": 2
        });
        let v = call_in(s, store, &["search"], &q, (0, rem)).ok()?;
        let objs = v["result"]["objects"].as_array()?;
        let [only] = objs.as_slice() else {
            return None;
        };
        let next_key = only["id"]["native_key"].as_str()?;
        if !seen.insert(next_key.to_owned()) {
            return None;
        }
        cur = next_key.to_owned();
        if only["head"]["fields"]["status"]["value"] == "current" {
            return Some(cur);
        }
    }
    None
}
/// For store refusals caused by naming a superseded request, records the current key reached by
/// walking `supersedes` (at most five steps) in `f.detail["current"]`. A failed read or a request
/// with no successor leaves `f` unchanged.
pub fn note_superseded_current(
    s: &mut impl System,
    store: Option<&str>,
    f: &mut Failure,
    key: Option<&str>,
) {
    if f.code != REFUSED {
        return;
    }
    if !matches!(
        code(f).as_str(),
        "request_not_current" | "origin_not_current" | "by_not_the_users_word" | "not_a_delegation"
    ) {
        return;
    }
    let Some(key) = key else { return };
    if let Some(cur) = current_request(s, store, key)
        && let Some(obj) = f.detail.as_object_mut()
    {
        obj.insert("current".to_owned(), json!(cur));
    }
}
/// The code a refusal says: the store's own (the first failed criterion's for `submission_criteria`),
/// else the failure's.
pub fn code(f: &Failure) -> String {
    let first = f.detail["failed"][0]
        .as_str()
        .filter(|_| f.detail["code"] == "submission_criteria");
    match f.code == REFUSED {
        true => first.or(f.detail["code"].as_str()).unwrap_or(REFUSED),
        false => f.code,
    }
    .to_owned()
}
/// `--store <path>` and `--text`, each at most once, and the request of stdin; `--text` only with the
/// `op` `text_op`.
pub fn input(argv: &[OsString], text_op: &str) -> Result<(Option<String>, bool, Value), Failure> {
    let (mut store, mut text) = (None, false);
    let mut args = argv.iter().map(|a| a.to_str());
    while let Some(arg) = args.next() {
        match (arg, &store) {
            (Some("--text"), _) if !text => text = true,
            (Some("--store"), None) => match args.next() {
                Some(Some(p)) if p.starts_with('/') => store = Some(p.to_owned()),
                _ => return Err(error("usage", "args")),
            },
            _ => return Err(error("usage", "args")),
        }
    }
    let mut bytes = vec![];
    let read = std::io::stdin().take(LIMIT + 1).read_to_end(&mut bytes);
    if read.is_err() || bytes.len() as u64 > LIMIT {
        return Err(error("input_too_large", "stdin"));
    }
    let r: Value = serde_json::from_slice(&bytes).map_err(|_| bad("stdin"))?;
    if text && r["op"] != text_op {
        return Err(error("usage", "args"));
    }
    Ok((store, text, r))
}

#[cfg(test)]
mod tests {
    use super::work;
    use sha2::{Digest, Sha256};

    /// The module is the one of the schema of this tree: its version, its SHA-256 and its domain.
    #[test]
    fn the_module_is_generated_from_the_schema_of_this_tree() {
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../ontology/work.schema.json"
        );
        let bytes = std::fs::read(file).unwrap_or_default();
        assert!(!bytes.is_empty(), "the schema is read");
        let schema: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        assert_eq!(Some(work::VERSION), schema["version"].as_u64());
        assert_eq!(work::SHA256, format!("{:x}", Sha256::digest(&bytes)));
        assert_eq!(work::DOMAIN, "work");
    }
}
