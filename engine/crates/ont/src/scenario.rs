//! `ont --sql-store DIR scenario` (`specs/ont/scenario.md`): a list of
//! actions and function calls of one domain run in one transaction on the
//! second store core and rolled back, every step answered; with a candidate
//! schema on a private copy of the store's files with the candidate
//! installed there through its plan. Nothing it does persists.
use crate::action::{
    ApplyActionRequest, ApplyOutcome, ExpectedHead, FunctionCalls, actor_json, admit_action,
    apply_in_tx, canonical, check_actor_bounds, check_create_keys, check_parameters_size,
    check_rule_targets, invalid_request_id, resolve_action_type, valid_request_id,
    validate_parameters,
};
use crate::function::{
    FnRequest, check_parameters, grant_refusal, select_granted, select_refusal, sql_function_answer,
};
use crate::principal::{EngineIdentity, Principal, ROLES_FILE, RoleResolver, role_checked};
use crate::{Answer, Context, Failure, Refusal, internal};
use ont_core::schema::{FunctionKind, Schema};
use ont_sql::{DomainRead, DomainWrite, StoreBackend};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

/// The most steps one scenario takes (R1).
const MAX_STEPS: usize = 64;

/// The request of `scenario` (R1).
#[derive(Debug, Clone)]
pub struct ScenarioRequest {
    pub domain: String,
    /// The path of a candidate schema file, as given.
    pub schema: Option<String>,
    pub agent: Option<String>,
    pub session: Option<String>,
    pub steps: Vec<Step>,
}

/// One step: an action or a function call.
#[derive(Debug, Clone)]
pub enum Step {
    Action(ActionStep),
    Call(CallStep),
}

/// An action step: an apply request's members but `domain`, `agent` and
/// `session`, which are the scenario's.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionStep {
    pub action_type: String,
    #[serde(default)]
    pub parameters: Value,
    #[serde(default)]
    pub expected: Option<Vec<ExpectedHead>>,
    #[serde(default)]
    pub request_id: Option<String>,
}

/// A call step: a function of the scenario's domain and its arguments.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallStep {
    #[serde(rename = "fn")]
    pub function: String,
    #[serde(default)]
    pub args: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    domain: String,
    #[serde(default)]
    schema: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    session: Option<String>,
    steps: Vec<Value>,
}

impl ScenarioRequest {
    /// Parse one JSON object (R1); a step that is neither form is
    /// `invalid_request` at `/steps/<i>`.
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        match crate::cli::parse_request::<Value>(bytes)? {
            Value::Object(_) => {}
            _ => return Err(Refusal::input("invalid_request", "", "one JSON object")),
        }
        let raw: Raw = crate::cli::parse_request(bytes)?;
        if raw.steps.is_empty() || raw.steps.len() > MAX_STEPS {
            return Err(Refusal::input("invalid_request", "/steps", "1 to 64 steps"));
        }
        let steps = raw
            .steps
            .into_iter()
            .enumerate()
            .map(|(i, step)| classify(i, step))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            domain: raw.domain,
            schema: raw.schema,
            agent: raw.agent,
            session: raw.session,
            steps,
        })
    }
}

/// Step i as an action (`action_type`, no `fn`) or a call (`fn`, no
/// `action_type`), each with its members only.
fn classify(i: usize, step: Value) -> Result<Step, Refusal> {
    let refused = || {
        Refusal::input(
            "invalid_request",
            &format!("/steps/{i}"),
            "an action {action_type, parameters?, expected?, request_id?} or a call {fn, args?}",
        )
    };
    let Value::Object(object) = &step else {
        return Err(refused());
    };
    match (
        object.contains_key("action_type"),
        object.contains_key("fn"),
    ) {
        (true, false) => serde_json::from_value(step)
            .map(Step::Action)
            .map_err(|_| refused()),
        (false, true) => serde_json::from_value(step)
            .map(Step::Call)
            .map_err(|_| refused()),
        _ => Err(refused()),
    }
}

/// A refusal raised by a check of step `i` before the open names it (R2).
fn with_step(failure: Failure, i: usize) -> Failure {
    match failure {
        Failure::Refused(r) => Failure::Refused(r.with("step", json!(i))),
        other => other,
    }
}

/// The private directory `.scenario-<pid>-<k>` of mode 0700 under the
/// store's directory, k from 1 (R4); removed with every file in it when
/// dropped, a removal error leaving the answer.
struct PrivateDir(PathBuf);
impl PrivateDir {
    fn make(dir: &Path) -> Result<Self, Failure> {
        let pid = std::process::id();
        let mut k: u32 = 1;
        loop {
            let path = dir.join(format!(".scenario-{pid}-{k}"));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    k = k
                        .checked_add(1)
                        .ok_or(Failure::Internal(internal!("scenario_private_failed")))?;
                }
                Err(_) => return Err(Failure::Internal(internal!("scenario_private_failed"))),
            }
        }
    }
}
impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `scenario` on the second store core with `--sql-store DIR`
/// (`specs/ont/scenario.md` R2 to R8): the checks before the open, the open,
/// then the steps in one rolled back transaction on DIR's file of the
/// domain, or on a private copy with the candidate installed.
pub fn run_scenario_sql(
    ctx: &Context,
    req: &ScenarioRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    run_scenario_sql_inner(ctx, req, dir)
        .map_err(|f| crate::usage::attach_command_hint(crate::usage::Command::Scenario, f))
}

fn run_scenario_sql_inner(
    ctx: &Context,
    req: &ScenarioRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    // Read once, before any refusal: the one identity this call uses.
    let identity = ctx.identity()?;
    crate::refuse_read_only(ctx)?;
    check_actor_bounds(ctx, &req.agent, &req.session)?;
    for (i, step) in req.steps.iter().enumerate() {
        if let Step::Action(action) = step {
            if let Some(r) = &action.request_id
                && !valid_request_id(r)
            {
                return Err(invalid_request_id(&format!("/steps/{i}/request_id")));
            }
            check_parameters_size(&action.parameters).map_err(|f| with_step(f, i))?;
        }
    }
    let bytes = match &req.schema {
        Some(file) => Some(crate::schema::read_schema_file(Path::new(file))?),
        None => None,
    };
    let mut store = crate::sql::open(dir)?;
    // store-pg.md R40: a candidate schema copies files, which PostgreSQL lacks;
    // without one, PostgreSQL runs through `store.trial` only on a scratch store.
    store.scenario_allowed(req.schema.is_some())?;
    if !store.domains().contains(&req.domain.as_str()) {
        return Err(Refusal::input(
            "unknown_domain",
            "/domain",
            "a domain with a file in the store",
        )
        .into());
    }
    let (Some(bytes), Some(file)) = (bytes, &req.schema) else {
        return run_steps(ctx, &identity, req, dir, &mut store, false);
    };
    if let Ok(parsed) = Schema::parse(&bytes)
        && parsed.domain != req.domain
    {
        return Err(Refusal::input(
            "invalid_request",
            "/schema",
            "a schema of the scenario's domain",
        )
        .into());
    }
    // Declared before the copy's store: the store is dropped first.
    let private = PrivateDir::make(store.dir())?;
    for domain in store.domains() {
        let pin = store
            .schema_set()
            .pin(domain)
            .cloned()
            .ok_or(Failure::Internal(internal!("store_failure")))?;
        let target = private.0.join(format!("{domain}.sqlite"));
        if let Err(e) = store.backup_to(domain, &target) {
            return Err(crate::sql::sql_err(e));
        }
        if let Err(e) = ont_sql::verify_copy(&target, &pin) {
            return Err(crate::sql::sql_err(e));
        }
    }
    drop(store);
    let mut copy = match ont_sql::Store::open(&private.0) {
        Ok(copy) => crate::backend::Store::from_sql(copy),
        Err(e) => return Err(crate::sql::sql_err(e)),
    };
    let install = ont_sql::Install {
        installed_at: ctx.now,
        source_path: Some(file.clone()),
        principal: Some(identity.principal.clone()),
        host: Some(identity.host.clone()),
        role: ctx.role.clone(),
        client: Some(ctx.client.clone()),
        request: Some("scenario".to_string()),
        ..ont_sql::Install::default()
    };
    if let Err(e) = copy.install_planned(&bytes, &install, None) {
        return Err(crate::schema_sql::refused(&bytes, e));
    }
    run_steps(ctx, &identity, req, dir, &mut copy, true)
}

/// The steps in one trial of `store` (R3, R5 to R7): each inside a step of
/// the transaction, kept when applied or answered, else rolled back to its
/// start; an internal failure ends the call.
fn run_steps(
    ctx: &Context,
    identity: &EngineIdentity,
    req: &ScenarioRequest,
    dir: &Path,
    store: &mut crate::backend::Store,
    candidate: bool,
) -> Result<Answer, Failure> {
    let domain = req.domain.as_str();
    // The roles file is DIR/roles.json, also for a copy (R4).
    let roles_file = dir.join(ROLES_FILE);
    let roles = RoleResolver::new(&roles_file, &identity.principal, ctx.role.as_deref());
    let actor = actor_json(ctx, identity, &req.agent, &req.session);
    let mut ended: Option<Failure> = None;
    let result = store.trial(domain, |w| {
        let pin = w.schema_set().pin(domain).cloned();
        let mut answers = Vec::with_capacity(req.steps.len());
        for (i, step) in req.steps.iter().enumerate() {
            w.begin_step()?;
            let (name_key, name, answer) = match step {
                Step::Action(action) => (
                    "action_type",
                    &action.action_type,
                    action_step(ctx, &roles, &actor, req, w, action),
                ),
                Step::Call(call) => (
                    "fn",
                    &call.function,
                    call_step(ctx, identity, dir, domain, w, call),
                ),
            };
            let mut out = Map::new();
            out.insert("step".into(), json!(i));
            out.insert(name_key.into(), json!(name));
            match answer {
                Ok(members) => {
                    w.end_step(true)?;
                    out.extend(members);
                }
                Err(Failure::Refused(refusal)) => {
                    w.end_step(false)?;
                    out.insert("outcome".into(), json!("refused"));
                    out.insert("refusal".into(), refusal_body(refusal));
                }
                Err(failure) => {
                    ended = Some(failure);
                    return Err(ont_sql::Refusal {
                        code: "scenario_ended",
                        violations: Vec::new(),
                    });
                }
            }
            answers.push(Value::Object(out));
        }
        Ok((pin, answers))
    });
    if let Some(failure) = ended {
        return Err(failure);
    }
    let (pin, steps) = match result {
        Ok(out) => out,
        Err(e) => return Err(crate::sql::sql_err(e)),
    };
    let Some(pin) = pin else {
        return Err(Failure::Internal(internal!("store_failure")));
    };
    Ok(Answer::Plain(json!({
        "status":"ok",
        "domain":domain,
        "schema":{"version":pin.version,"sha256":pin.sha256},
        "candidate":candidate,
        "steps":steps,
        "rolled_back":true
    })))
}

/// The object a refusal prints, less `status` (R7).
fn refusal_body(refusal: Refusal) -> Value {
    let refusal = crate::refusal::ensure_hint(refusal);
    let mut body = Map::new();
    body.insert("code".into(), json!(refusal.code));
    body.extend(refusal.extra);
    body.remove("status");
    Value::Object(body)
}

/// An action step (R5): checked as a batch item on the transaction's set,
/// its type resolved in the scenario's domain, then applied with its own
/// request id; the members of its answer.
fn action_step(
    ctx: &Context,
    roles: &RoleResolver<'_>,
    actor: &Value,
    req: &ScenarioRequest,
    w: &mut crate::backend::Write<'_>,
    step: &ActionStep,
) -> Result<Map<String, Value>, Failure> {
    let domain = req.domain.as_str();
    let set = w.schema_set().clone();
    let (schema, at) = resolve_action_type(&set, &step.action_type, Some(domain))?;
    admit_action(&set, schema, &step.action_type, roles)?;
    check_create_keys(schema, at, &step.action_type)?;
    check_rule_targets(schema, at, &step.action_type)?;
    let params = validate_parameters(schema, at, &step.parameters)?;
    let params_canon = canonical(&Value::Object(params.into_iter().collect()));
    let apply = ApplyActionRequest {
        op: None,
        action_type: step.action_type.clone(),
        domain: Some(domain.to_string()),
        parameters: step.parameters.clone(),
        agent: req.agent.clone(),
        session: req.session.clone(),
        expected: step.expected.clone(),
        request_id: step.request_id.clone(),
    };
    let mut tx = crate::sql::SqlActionTx::new(w, domain, ctx.now, step.request_id.clone());
    let mut calls = FunctionCalls::default();
    let outcome = apply_in_tx(
        ctx,
        &apply,
        roles,
        &params_canon,
        actor,
        &mut tx,
        &mut calls,
    )?;
    let (outcome, action_id, edits) = match outcome {
        ApplyOutcome::Already { action_id, edits } => ("already_applied", action_id, edits),
        ApplyOutcome::Applied { action_id, edits } => ("applied", action_id, edits),
    };
    let mut out = Map::new();
    out.insert("outcome".into(), json!(outcome));
    out.insert("action_id".into(), json!(action_id));
    out.insert("edits".into(), edits);
    if !calls.entries().is_empty() {
        out.insert("functions".into(), json!(calls.entries()));
    }
    Ok(out)
}

/// A call step (R6): the function of the scenario's domain, its grant,
/// arguments and kind, then its SELECT on the transaction's own connection;
/// a refusal carries `function` and `domain`.
fn call_step(
    ctx: &Context,
    identity: &EngineIdentity,
    dir: &Path,
    domain: &str,
    w: &crate::backend::Write<'_>,
    step: &CallStep,
) -> Result<Map<String, Value>, Failure> {
    let name = step.function.as_str();
    let named = |r: Refusal| -> Failure {
        r.with("function", json!(name))
            .with("domain", json!(domain))
            .into()
    };
    let named_failure = |f: Failure| -> Failure {
        match f {
            Failure::Refused(r) => named(r),
            other => other,
        }
    };
    let set = w.schema_set();
    let Some(schema) = set.schema(domain) else {
        return Err(Failure::Internal(internal!("store_failure")));
    };
    let Some(def) = schema.functions.get(name) else {
        return Err(named(Refusal::input(
            "unknown_function",
            "/fn",
            "a function of the scenario's domain",
        )));
    };
    let mut role = None;
    if role_checked(schema) {
        let roles_store = dir.join(ROLES_FILE);
        role = grant_refusal(ctx, identity, set, schema, name, &roles_store)?.map_err(named)?;
    }
    let request = FnRequest {
        name: name.to_string(),
        domain: Some(domain.to_string()),
        parameters: step.args.clone().map(Value::Object),
    };
    let checked = check_parameters(schema, def, &request).map_err(named_failure)?;
    if def.kind == FunctionKind::Program {
        return Err(named(
            Refusal::new("function_kind_unsupported").with("kind", json!("program")),
        ));
    }
    let types = w
        .types_read(schema, def)
        .map_err(|r| named(select_refusal(r)))?;
    let principal = Principal::bind_role(set, role.as_deref())?;
    select_granted(principal.view(), schema, &types).map_err(named)?;
    let rows = w.run_select(schema, def, &checked, ctx.now);
    let answer = sql_function_answer(schema, def, rows).map_err(named)?;
    let mut out = Map::new();
    out.insert("outcome".into(), json!("answered"));
    out.insert("answer".into(), answer);
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn scenario_own_domain_replay_skips_other_domain_snapshot() {
        // spec: specs/ont/action-sql.md#R5
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ont-scenario-replay-order-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let desk = |version: u64, with_note: bool| {
            let mut props = Map::new();
            props.insert("text".into(), json!({"type": "string", "required": true}));
            if with_note {
                props.insert("note".into(), json!({"type": "string", "required": false}));
            }
            serde_json::to_vec(&json!({
                "format": "ontology-schema/v1",
                "domain": "desk",
                "version": version,
                "namespace": {"instance": "vps://palantirkc", "account": "desk"},
                "scope_keys": [],
                "object_types": {
                    "memo": {
                        "description": "A memo.",
                        "owner": "ontology",
                        "primary_key": {"from": "$action_id"},
                        "title": "text",
                        "properties": props
                    }
                },
                "action_types": {
                    "write_memo": {
                        "description": "Write a memo.",
                        "parameters": {"text": {"type": "string", "required": true}},
                        "submission_criteria": [],
                        "rules": [{"create_object": "memo", "set": {"text": "$text"}}]
                    }
                },
                "grants": [{
                    "principal": "agent",
                    "scope": {},
                    "read": ["memo"],
                    "derive": ["memo"],
                    "actions": ["write_memo"]
                }]
            }))
            .unwrap()
        };
        let work_bytes = include_bytes!("../tests/fixtures/action-work.json");
        {
            let mut s = ont_sql::Store::open(&dir).unwrap();
            s.install_schema(
                work_bytes,
                &ont_sql::Install {
                    installed_at: 1,
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
            s.install_schema(
                &desk(1, false),
                &ont_sql::Install {
                    installed_at: 1,
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
        }
        let ctx = Context::new(dir.join("no-store").join("store.sqlite"), 1000);
        let identity = ctx.identity().unwrap();
        let apply_req = ApplyActionRequest {
            op: None,
            action_type: "create_tag".into(),
            domain: None,
            parameters: json!({"label": "a"}),
            agent: None,
            session: None,
            expected: None,
            request_id: Some("scen-own-1".into()),
        };
        crate::action::apply_action_sql(&ctx, &apply_req, &dir).unwrap();
        // Open store pinning desk v1, then advance desk to v2 so store.snapshot("desk") is store_busy.
        let mut stale = crate::sql::open(&dir).unwrap();
        ont_sql::Store::open(&dir)
            .unwrap()
            .install_schema(
                &desk(2, true),
                &ont_sql::Install {
                    installed_at: 2,
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
        let req = ScenarioRequest {
            domain: "work".into(),
            schema: None,
            agent: None,
            session: None,
            steps: vec![Step::Action(ActionStep {
                action_type: "create_tag".into(),
                parameters: json!({"label": "a"}),
                expected: None,
                request_id: Some("scen-own-1".into()),
            })],
        };
        let ans = run_steps(&ctx, &identity, &req, &dir, &mut stale, false).unwrap();
        match ans {
            Answer::Plain(v) => assert_eq!(v["steps"][0]["outcome"], "already_applied", "{v}"),
            other => panic!("expected plain scenario answer, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
