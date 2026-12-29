//! Actions: list, validate, apply and batch over `ont-sql`.
use crate::principal::{
    EngineIdentity, GrantView, Principal, RoleResolver, holding_roles, not_granted, role_checked,
};
use crate::store_types::{ActionLogEntry, Append, HeadAccess, SchemaHead};
use crate::{Answer, Context, Failure, Refusal, internal, sha256_hex};
use ont_core::schema::{
    ActionRule, ActionType, Condition, Criterion, FunctionCall, FunctionDef, FunctionKind, Owner,
    PropertyType, ScalarType, Schema, SchemaSet, function_call,
};
use ont_core::{
    Change, Coverage, Id, Knowledge, Lineage, Object, Observation, Query, Response, Scope,
};
use ont_sql::{DomainWrite, StoreBackend};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub use crate::store_types::NEVER_STALE as FRESH_UNTIL_MAX;

/// Maximum enveloped byte length of an `action options` answer before
/// omitting entries and pointing to `action_type`.
pub const MAX_OPTIONS_BYTES: usize = 6_000;

/// The request of `action options` (`specs/ont/action-sql.md` R29): what can
/// be done with one object now, and what holds back the rest.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionOptionsRequest {
    #[serde(default)]
    pub op: Option<String>,
    pub id: Id,
    #[serde(default)]
    pub action_type: Option<String>,
}
impl ActionOptionsRequest {
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        let req: Self = crate::cli::parse_request(bytes)?;
        if req.op.as_deref().is_some_and(|op| op != "action_options") {
            return Err(Refusal::input(
                "invalid_request",
                "/op",
                "must be action_options when non-null",
            ));
        }
        Ok(req)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListActionsRequest {
    #[serde(default)]
    pub op: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
}
impl ListActionsRequest {
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        let req: Self = crate::cli::parse_request(bytes)?;
        if req.op.as_deref().is_some_and(|op| op != "list_actions") {
            return Err(Refusal::input(
                "invalid_request",
                "/op",
                "must be list_actions when non-null",
            ));
        }
        Ok(req)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedHead {
    pub id: Id,
    pub revision: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateActionRequest {
    #[serde(default)]
    pub op: Option<String>,
    pub action_type: String,
    /// The installed domain whose action type `action_type` names; absent
    /// or null names none (`specs/ont/action.md` R105).
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub parameters: Value,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub expected: Option<Vec<ExpectedHead>>,
    #[serde(default)]
    pub request_id: Option<String>,
}
impl ValidateActionRequest {
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        let req: Self = crate::cli::parse_request(bytes)?;
        if req.op.as_deref().is_some_and(|op| op != "validate_action") {
            return Err(Refusal::input(
                "invalid_request",
                "/op",
                "must be validate_action when non-null",
            ));
        }
        Ok(req)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyActionRequest {
    #[serde(default)]
    pub op: Option<String>,
    pub action_type: String,
    /// The installed domain whose action type `action_type` names; absent
    /// or null names none (`specs/ont/action.md` R105).
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub parameters: Value,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub expected: Option<Vec<ExpectedHead>>,
    #[serde(default)]
    pub request_id: Option<String>,
}
impl ApplyActionRequest {
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        let req: Self = crate::cli::parse_request(bytes)?;
        if req.op.as_deref().is_some_and(|op| op != "apply_action") {
            return Err(Refusal::input(
                "invalid_request",
                "/op",
                "must be apply_action when non-null",
            ));
        }
        Ok(req)
    }
}

/// The request of `action batch` (`specs/ont/action-sql.md` R13): actions
/// applied in one transaction, all or none.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyBatchRequest {
    #[serde(default)]
    pub op: Option<String>,
    /// The installed domain every action type names; absent or null names
    /// none (`specs/ont/action.md` R105).
    #[serde(default)]
    pub domain: Option<String>,
    pub request_id: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub session: Option<String>,
    pub actions: Vec<BatchItem>,
}
/// One action of a batch: an apply request's members and its own request id.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchItem {
    pub action_type: String,
    #[serde(default)]
    pub parameters: Value,
    #[serde(default)]
    pub expected: Option<Vec<ExpectedHead>>,
    pub request_id: String,
}
impl ApplyBatchRequest {
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        let req: Self = crate::cli::parse_request(bytes)?;
        if req.op.as_deref().is_some_and(|op| op != "apply_batch") {
            return Err(Refusal::input(
                "invalid_request",
                "/op",
                "must be apply_batch when non-null",
            ));
        }
        Ok(req)
    }
}

pub fn canonical(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = Map::new();
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            for k in keys {
                out.insert(k.clone(), canonical(&m[k]));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(canonical).collect()),
        other => other.clone(),
    }
}
pub(crate) fn canonical_string(v: &Value) -> String {
    serde_json::to_string(&canonical(v)).unwrap_or_default()
}
fn parameter_field(name: &str) -> String {
    crate::input::pointer("/parameters", name)
}
fn parameter_refusal(field: &str, rule: &str) -> Refusal {
    let mut refusal = Refusal::input("invalid_parameter", field, rule);
    if let Some(name) = field
        .strip_prefix("/parameters/")
        .and_then(|s| s.split('/').next())
    {
        refusal = refusal.with(
            "parameter",
            json!(name.replace("~1", "/").replace("~0", "~")),
        );
    }
    refusal
}
fn invalid_parameter(field: &str, rule: &str) -> Failure {
    parameter_refusal(field, rule).into()
}
fn invalid_parameter_with_hint(field: &str, rule: &str, hint: String) -> Failure {
    parameter_refusal(field, rule)
        .with("hint", json!(hint))
        .into()
}
fn scalar_type_name(s: ScalarType) -> &'static str {
    match s {
        ScalarType::String => "string",
        ScalarType::Integer => "integer",
        ScalarType::Boolean => "boolean",
        ScalarType::Decimal => "decimal",
        ScalarType::Timestamp => "timestamp",
        ScalarType::Date => "date",
    }
}
fn describe_parameter_type(schema: &Schema, ty: &PropertyType) -> String {
    match ty {
        PropertyType::Scalar(s) => scalar_type_name(*s).to_string(),
        PropertyType::Ref(r) => format!(
            "{{\"ref\":\"{}\"}} (Id object {{object_type, namespace, native_key}})",
            r.target
        ),
        PropertyType::ValueType(vt) => {
            let base = serde_json::to_value(ty).unwrap_or(Value::Null).to_string();
            match schema.value_types.get(&vt.value_type) {
                Some(def) if def.enum_values.as_ref().is_some_and(|v| !v.is_empty()) => {
                    let allowed: Vec<String> = def
                        .enum_values
                        .as_ref()
                        .into_iter()
                        .flatten()
                        .map(Value::to_string)
                        .collect();
                    format!("{base} (allowed: {})", allowed.join(", "))
                }
                Some(def) => format!("{base} (base: {})", scalar_type_name(def.base)),
                None => base,
            }
        }
        PropertyType::Array(_) | PropertyType::Struct(_) => {
            serde_json::to_value(ty).unwrap_or(Value::Null).to_string()
        }
    }
}
fn short_parameter_type(ty: &PropertyType) -> String {
    match ty {
        PropertyType::Scalar(s) => scalar_type_name(*s).to_string(),
        _ => serde_json::to_value(ty).unwrap_or(Value::Null).to_string(),
    }
}
/// A rule expression identifies an input only when exactly one supplied
/// parameter feeds it. A referenced object's property is not in the request:
/// its origin is the supplied reference id, not an invented child field.
fn rule_input(params: &BTreeMap<String, Value>, expression: &Value) -> Option<String> {
    fn collect(params: &BTreeMap<String, Value>, value: &Value, names: &mut BTreeSet<String>) {
        match value {
            Value::String(s) => {
                if let Some(name) = s.strip_prefix('$').and_then(|p| p.split('.').next())
                    && params.contains_key(name)
                {
                    names.insert(name.to_string());
                }
            }
            Value::Array(values) => {
                for value in values {
                    collect(params, value, names);
                }
            }
            Value::Object(values) => {
                for value in values.values() {
                    collect(params, value, names);
                }
            }
            _ => {}
        }
    }
    let mut names = BTreeSet::new();
    collect(params, expression, &mut names);
    (names.len() == 1)
        .then(|| parameter_field(names.iter().next().map(String::as_str).unwrap_or("")))
}

/// The action type `name` of the domain `domain` names, or of the only
/// installed domain that declares it (`specs/ont/action.md` R105). Only the
/// request and the installed schemas decide: never a grant, never the order
/// of domain names.
pub(crate) fn resolve_action_type<'a>(
    set: &'a SchemaSet,
    name: &str,
    domain: Option<&str>,
) -> Result<(&'a Schema, &'a ActionType), Failure> {
    let unknown_action = || {
        Failure::from(Refusal::input(
            "unknown_action",
            "/action_type",
            "an installed action type; use action list",
        ))
    };
    if let Some(d) = domain {
        let schema = set.schema(d).ok_or_else(|| {
            Failure::from(Refusal::input(
                "unknown_domain",
                "/domain",
                "a domain installed in this store",
            ))
        })?;
        let at = schema.action_types.get(name).ok_or_else(unknown_action)?;
        return Ok((schema, at));
    }
    let declaring: Vec<(&Schema, &ActionType)> = set
        .pins()
        .keys()
        .filter_map(|d| set.schema(d))
        .filter_map(|schema| schema.action_types.get(name).map(|at| (schema, at)))
        .collect();
    match declaring.as_slice() {
        [] => Err(unknown_action()),
        [one] => Ok(*one),
        many => Err(Refusal::input(
            "action_ambiguous",
            "/domain",
            "one of the domains that declare the action type",
        )
        .with(
            "domains",
            json!(many.iter().map(|(s, _)| &s.domain).collect::<Vec<_>>()),
        )
        .into()),
    }
}
pub(crate) fn valid_actor_field(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}
fn effective_client(ctx: &Context) -> String {
    if ctx.client.is_empty() {
        "cli".to_string()
    } else {
        ctx.client.clone()
    }
}
pub(crate) fn check_actor_bounds(
    ctx: &Context,
    agent: &Option<String>,
    session: &Option<String>,
) -> Result<(), Failure> {
    let client = effective_client(ctx);
    let agent = agent.clone().or_else(|| ctx.agent.clone());
    let session = session.clone().or_else(|| ctx.session.clone());
    for (field, value) in [
        ("/client", Some(client.as_str())),
        ("/agent", agent.as_deref()),
        ("/session", session.as_deref()),
        ("/role", ctx.role.as_deref()),
    ] {
        if value.is_some_and(|v| !valid_actor_field(v)) {
            return Err(invalid_actor_field(field).into());
        }
    }
    Ok(())
}
/// The refusal of an actor member (`/client`, `/agent`, `/session`, `/role`).
pub(crate) fn invalid_actor_field(field: &str) -> Refusal {
    Refusal::input(
        "invalid_request",
        field,
        "1 to 64 ASCII characters: letters, digits, '.', '_', ':', '-'",
    )
}
pub(crate) fn check_parameters_size(params: &Value) -> Result<(), Failure> {
    if serde_json::to_string(&canonical(params)).is_ok_and(|s| s.len() > crate::MAX_REQUEST) {
        return Err(Refusal::input(
            "invalid_request",
            "/parameters",
            "canonical JSON at most 65536 bytes",
        )
        .into());
    }
    Ok(())
}
pub(crate) fn actor_json(
    ctx: &Context,
    identity: &EngineIdentity,
    agent: &Option<String>,
    session: &Option<String>,
) -> Value {
    let agent = agent.clone().or_else(|| ctx.agent.clone());
    let session = session.clone().or_else(|| ctx.session.clone());
    let client = effective_client(ctx);
    // The caller's claim: `client` always, the others when held. Sorted.
    let mut claimed = vec!["client"];
    if agent.is_some() {
        claimed.push("agent");
    }
    if ctx.role.is_some() {
        claimed.push("role");
    }
    if session.is_some() {
        claimed.push("session");
    }
    claimed.sort_unstable();
    let mut m = Map::new();
    m.insert("principal".into(), json!(identity.principal));
    m.insert("host".into(), json!(identity.host));
    m.insert("claimed".into(), json!(claimed));
    m.insert("client".into(), json!(client));
    m.insert("actor_trust".into(), json!(ctx.actor_trust()));
    if let Some(a) = agent {
        m.insert("agent".into(), json!(a));
    }
    if let Some(s) = session {
        m.insert("session".into(), json!(s));
    }
    if let Some(r) = &ctx.role {
        m.insert("role".into(), json!(r));
    }
    Value::Object(m)
}
fn effective_agent(ctx: &Context, agent: &Option<String>) -> Option<String> {
    agent.clone().or_else(|| ctx.agent.clone())
}
pub(crate) fn valid_request_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}
fn derive_request_action_id(client: &str, agent: Option<&str>, request_id: &str) -> String {
    let agent = agent.unwrap_or("");
    let mut buf = Vec::new();
    for field in [client, agent, request_id] {
        buf.extend_from_slice(format!("{}:", field.len()).as_bytes());
        buf.extend_from_slice(field.as_bytes());
    }
    let h = sha256_hex(&buf);
    format!("act-rq-{}", &h[..32])
}
/// The action id `action.md` R9 derives from a client, an agent and a
/// request id (`read-sql.md` R33).
pub(crate) fn request_action_id(client: &str, agent: Option<&str>, request_id: &str) -> String {
    derive_request_action_id(client, agent, request_id)
}
fn allocate_action_id(
    now: u64,
    action_type: &str,
    params: &Value,
    basis: &Value,
    log_len: usize,
    request_action_id: &Option<String>,
) -> String {
    if let Some(r) = request_action_id {
        return r.clone();
    }
    let seed = canonical_string(&json!({
        "now":now,"action_type":action_type,"parameters":params,"basis":basis,"log_len":log_len
    }));
    let h = sha256_hex(seed.as_bytes());
    format!("act-{now}-{}", &h[..16])
}

fn parse_decimal_ok(s: &str) -> bool {
    let rest = s.strip_prefix('-').unwrap_or(s);
    if rest.is_empty() || rest.starts_with('+') {
        return false;
    }
    let (int, frac) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    !int.is_empty()
        && int.bytes().all(|b| b.is_ascii_digit())
        && frac.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
}
pub(crate) fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}
fn cmp_values(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if let (Some(xi), Some(yi)) = (x.as_i64(), y.as_i64()) {
                Some(xi.cmp(&yi))
            } else if let (Some(xu), Some(yu)) = (x.as_u64(), y.as_u64()) {
                Some(xu.cmp(&yu))
            } else {
                x.as_f64()?.partial_cmp(&y.as_f64()?)
            }
        }
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        _ => None,
    }
}
/// Two operands of a comparison of a declared decimal (R111): both strings
/// in the decimal spelling, in `ont-core`'s decimal order; any other operand
/// is unevaluable.
fn decimal_order(a: &Value, b: &Value) -> Result<std::cmp::Ordering, Failure> {
    match (a, b) {
        (Value::String(x), Value::String(y)) => ont_core::schema::compare_decimal(x, y)
            .ok_or_else(|| Refusal::new("criterion_not_evaluable").into()),
        _ => Err(Refusal::new("criterion_not_evaluable").into()),
    }
}
fn value_matches(schema: &Schema, ty: &PropertyType, v: &Value) -> bool {
    match ty {
        PropertyType::Scalar(s) => match s {
            ScalarType::String => v.is_string(),
            ScalarType::Integer | ScalarType::Timestamp => {
                v.as_i64().is_some() || v.as_u64().is_some()
            }
            ScalarType::Boolean => v.is_boolean(),
            ScalarType::Decimal => v.as_str().is_some_and(parse_decimal_ok),
            ScalarType::Date => v.as_str().is_some_and(valid_date),
        },
        PropertyType::Ref(r) => {
            let Ok(id) = serde_json::from_value::<Id>(v.clone()) else {
                return false;
            };
            // A reference to an interface admits an id of any type that
            // implements it (action.md R116).
            id.validate().is_ok() && schema.reference_admits(&r.target, &id.object_type)
        }
        PropertyType::Array(a) => v
            .as_array()
            .is_some_and(|items| items.iter().all(|i| value_matches(schema, &a.array, i))),
        PropertyType::Struct(st) => {
            let Some(map) = v.as_object() else {
                return false;
            };
            map.len() == st.struct_.len()
                && st
                    .struct_
                    .iter()
                    .all(|(k, t)| map.get(k).is_some_and(|fv| value_matches(schema, t, fv)))
        }
        PropertyType::ValueType(vt) => {
            // The core check includes the value type's pattern.
            schema
                .validate_value(&PropertyType::ValueType(vt.clone()), v)
                .is_ok()
        }
    }
}
/// One declared parameter, as [`check_parameter_values`] reads it: of an
/// action type or of a function.
pub(crate) struct DeclaredParameter<'a> {
    pub name: &'a str,
    pub ty: &'a PropertyType,
    pub required: bool,
    pub max_bytes: Option<u64>,
}

/// Check supplied parameters against their declarations. Every undeclared
/// one, every missing required one and every value of the wrong type is
/// reported in one `invalid_parameter` (`declared_by` names where the caller
/// finds the declarations); a `null` optional one is left out.
pub(crate) fn check_parameter_values(
    schema: &Schema,
    declared: &[DeclaredParameter<'_>],
    params: &Value,
    declared_by: &str,
) -> Result<BTreeMap<String, Value>, Failure> {
    let (out, problems) = parameter_problems(schema, declared, params, declared_by)?;
    refuse_problems(schema, declared, problems)?;
    Ok(out)
}

/// One fault of a supplied parameter.
struct Problem {
    field: String,
    rule: String,
    hint: String,
}
impl Problem {
    fn new(field: String, rule: impl Into<String>, hint: String) -> Self {
        Self {
            field,
            rule: rule.into(),
            hint,
        }
    }
}

/// The accepted values and every fault: undeclared names first, then the
/// declared parameters in declaration order.
fn parameter_problems(
    schema: &Schema,
    declared: &[DeclaredParameter<'_>],
    params: &Value,
    declared_by: &str,
) -> Result<(BTreeMap<String, Value>, Vec<Problem>), Failure> {
    let Some(obj) = params.as_object() else {
        return Err(Refusal::input("invalid_request", "/parameters", "a JSON object").into());
    };
    let mut problems = Vec::new();
    for key in obj.keys() {
        if !declared.iter().any(|d| d.name == key) {
            let hint = if declared.is_empty() {
                "This operation takes no parameters.".to_string()
            } else {
                let list: Vec<String> = declared
                    .iter()
                    .map(|d| {
                        let req = if d.required { " (required)" } else { "" };
                        format!("{}: {}{}", d.name, short_parameter_type(d.ty), req)
                    })
                    .collect();
                format!("Declared parameters: {}", list.join(", "))
            };
            problems.push(Problem::new(
                parameter_field(key),
                format!("parameter must be declared by {declared_by}"),
                hint,
            ));
        }
    }
    let mut out = BTreeMap::new();
    for def in declared {
        let name = def.name;
        match obj.get(name) {
            None => {
                if def.required {
                    problems.push(Problem::new(
                        parameter_field(name),
                        "required parameter",
                        format!(
                            "Pass required parameter '{name}' of type {}.",
                            describe_parameter_type(schema, def.ty)
                        ),
                    ));
                }
            }
            Some(Value::Null) if !def.required => {}
            Some(v) => {
                if !value_matches(schema, def.ty, v) {
                    let hint = if base_type(schema, def.ty) == Some(ScalarType::Date)
                        && v.as_str().is_some_and(is_time)
                    {
                        format!("Parameter '{name}' takes a date YYYY-MM-DD, not a time.")
                    } else {
                        format!(
                            "Parameter '{name}' requires type {}.",
                            describe_parameter_type(schema, def.ty)
                        )
                    };
                    problems.push(Problem::new(
                        parameter_field(name),
                        format!(
                            "must satisfy declared type {} and its value-type constraints",
                            serde_json::to_value(def.ty).unwrap_or(Value::Null)
                        ),
                        hint,
                    ));
                } else if let (Some(limit), Value::String(s)) = (def.max_bytes, v)
                    && s.len() as u64 > limit
                {
                    problems.push(Problem::new(
                        parameter_field(name),
                        format!("string at most {limit} UTF-8 bytes"),
                        format!(
                            "Parameter '{name}' (type {}) must be at most {limit} UTF-8 bytes.",
                            describe_parameter_type(schema, def.ty)
                        ),
                    ));
                } else {
                    out.insert(name.to_string(), v.clone());
                }
            }
        }
    }
    Ok((out, problems))
}

/// The one refusal of `problems`: `field`, `rule` and `parameter` of the first,
/// every one under `problems`, the declared `parameters` and, when one can be
/// built from the types alone, an `example` of the required ones.
fn refuse_problems(
    schema: &Schema,
    declared: &[DeclaredParameter<'_>],
    problems: Vec<Problem>,
) -> Result<(), Failure> {
    let Some(first) = problems.first() else {
        return Ok(());
    };
    let hints: Vec<&str> = problems.iter().map(|p| p.hint.as_str()).collect();
    let listed: Vec<Value> = problems
        .iter()
        .map(|p| {
            let mut one = parameter_refusal(&p.field, &p.rule).extra;
            one.insert("hint".into(), json!(p.hint));
            Value::Object(one)
        })
        .collect();
    let parameters: Vec<Value> = declared
        .iter()
        .map(|d| json!({"name":d.name,"type":d.ty,"required":d.required}))
        .collect();
    let mut refusal = parameter_refusal(&first.field, &first.rule)
        .with("hint", json!(hints.join(" ")))
        .with("problems", Value::Array(listed))
        .with("parameters", Value::Array(parameters));
    let example: Option<Map<String, Value>> = declared
        .iter()
        .filter(|d| d.required)
        .map(|d| {
            example_value(schema, d.ty)
                .filter(|v| {
                    d.max_bytes
                        .zip(v.as_str())
                        .is_none_or(|(limit, s)| s.len() as u64 <= limit)
                })
                .map(|v| (d.name.to_string(), v))
        })
        .collect();
    if let Some(example) = example {
        refusal = refusal.with("example", Value::Object(example));
    }
    Err(refusal.into())
}

/// A synthetic value of `ty` that passes its type check, if one is found.
fn example_value(schema: &Schema, ty: &PropertyType) -> Option<Value> {
    let zeros = |n: usize| json!("0".repeat(n));
    let candidates = match ty {
        PropertyType::Scalar(s) => vec![match s {
            ScalarType::String => json!("example"),
            ScalarType::Integer => json!(1),
            ScalarType::Boolean => json!(true),
            ScalarType::Decimal => json!("1"),
            ScalarType::Timestamp => json!(1_767_225_600),
            ScalarType::Date => json!("2026-01-01"),
        }],
        PropertyType::Ref(r) => schema
            .object_types
            .keys()
            .filter(|t| schema.reference_admits(&r.target, t))
            .map(|t| {
                json!({"object_type":t,"native_key":"example","namespace":{
                    "instance":schema.namespace.instance,"account":schema.namespace.account}})
            })
            .collect(),
        PropertyType::Array(a) => vec![json!([example_value(schema, &a.array)?])],
        PropertyType::Struct(st) => vec![Value::Object(
            st.struct_
                .iter()
                .map(|(k, t)| Some((k.clone(), example_value(schema, t)?)))
                .collect::<Option<_>>()?,
        )],
        PropertyType::ValueType(vt) => {
            let def = schema.value_types.get(&vt.value_type)?;
            let mut all: Vec<Value> = def.enum_values.clone().unwrap_or_default();
            all.extend(def.min.clone());
            all.extend(def.max.clone());
            all.extend(example_value(schema, &PropertyType::Scalar(def.base)));
            all.extend([
                json!("2026-01-01T00:00:00Z"),
                zeros(16),
                zeros(32),
                zeros(40),
                zeros(64),
                json!("/tmp/example"),
                json!("example.service"),
            ]);
            all
        }
    };
    candidates
        .into_iter()
        .find(|v| value_matches(schema, ty, v))
}

/// The scalar a type rests on: its own, or its value type's base.
pub(crate) fn base_type(schema: &Schema, ty: &PropertyType) -> Option<ScalarType> {
    match ty {
        PropertyType::Scalar(s) => Some(*s),
        PropertyType::ValueType(vt) => schema.value_types.get(&vt.value_type).map(|d| d.base),
        _ => None,
    }
}

/// A date followed by a time of day.
fn is_time(s: &str) -> bool {
    s.get(..10).is_some_and(valid_date) && matches!(s.as_bytes().get(10), Some(b'T' | b' '))
}

pub(crate) fn validate_parameters(
    schema: &Schema,
    at: &ActionType,
    params: &Value,
) -> Result<BTreeMap<String, Value>, Failure> {
    let declared: Vec<DeclaredParameter<'_>> = at
        .parameters
        .iter()
        .map(|(name, def)| DeclaredParameter {
            name,
            ty: &def.ty,
            required: def.required,
            max_bytes: def.max_bytes,
        })
        .collect();
    let (out, mut problems) = parameter_problems(schema, &declared, params, "action list")?;
    // The validated id supplies the local creation key, so its namespace must
    // name this domain too. Both entry points and the apply transaction use this.
    for rule in &at.rules {
        if let Some(target) = rule
            .create_object
            .as_ref()
            .or(rule.create_or_modify_object.as_ref())
            && let Some(name) = schema
                .object_types
                .get(target)
                .and_then(|ty| ty.primary_key.from.as_deref())
                .and_then(|pointer| at.create_key_parameter(target, pointer))
            && let Some(id) = out.get(name).and_then(id_from_value)
            && id.namespace != schema.namespace
        {
            problems.push(Problem::new(
                format!("{}/namespace", parameter_field(name)),
                "key reference namespace must equal the action domain namespace",
                format!(
                    "Parameter '{name}' (type {}) must use namespace {{\"instance\":\"{}\",\"account\":\"{}\"}}.",
                    at.parameters
                        .get(name)
                        .map(|d| describe_parameter_type(schema, &d.ty))
                        .unwrap_or_else(|| "ref".to_string()),
                    schema.namespace.instance,
                    schema.namespace.account
                ),
            ));
        }
    }
    refuse_problems(schema, &declared, problems)?;
    Ok(out)
}

#[derive(Default, Clone)]
struct Snapshot {
    heads: BTreeMap<String, SchemaHead>,
    // Only the documented creation-occupancy exception may inspect this set.
    unreadable_occupied: BTreeSet<String>,
}
impl Snapshot {
    fn key(id: &Id) -> String {
        canonical_string(&serde_json::to_value(id).unwrap_or(Value::Null))
    }
    fn insert(&mut self, h: SchemaHead) {
        self.heads.insert(Self::key(&h.id), h);
    }
    fn head(&self, id: &Id) -> Option<&SchemaHead> {
        self.heads.get(&Self::key(id))
    }
    fn live(&self, id: &Id) -> Option<&SchemaHead> {
        self.head(id).filter(|h| !h.retracted)
    }
    fn scan_type(&self, object_type: &str) -> Vec<&SchemaHead> {
        self.heads
            .values()
            .filter(|h| h.id.object_type == object_type && !h.retracted)
            .collect()
    }
}
fn field_value<'a>(head: &'a SchemaHead, prop: &str) -> Option<&'a Value> {
    match head.head.observation.fields.get(prop) {
        Some(Knowledge::Value(v)) => Some(v),
        _ => None,
    }
}
fn id_from_value(v: &Value) -> Option<Id> {
    serde_json::from_value(v.clone()).ok()
}
fn ids_from_value(v: &Value) -> Vec<Id> {
    if let Some(id) = id_from_value(v) {
        return vec![id];
    }
    v.as_array()
        .map(|a| a.iter().filter_map(id_from_value).collect())
        .unwrap_or_default()
}
// Resolve only after the native read policy admits the original object. Both
// rule and criterion expressions use this boundary; no read refusal adds data.
fn reference_head<'a>(
    snap: &'a Snapshot,
    id: &Id,
    principal: &Principal,
    now: u64,
) -> Result<&'a SchemaHead, Failure> {
    let head = snap.head(id);
    if let Some(h) = head
        && !admit_scope(principal, &h.id, &h.scope, now)?
    {
        return Err(Refusal::new("rule_reference_unavailable").into());
    }
    head.filter(|h| !h.retracted)
        .ok_or_else(|| Refusal::new("rule_reference_unavailable").into())
}
// Native Get admission needs only identity and scope. The empty observation
// list prevents fields/revisions from being read merely to authorize a load.
fn admit_scope(principal: &Principal, id: &Id, scope: &Scope, now: u64) -> Result<bool, Failure> {
    let object = Object {
        id: id.clone(),
        scope: scope.clone(),
        head: String::new(),
        observations: vec![],
    };
    let admission = principal
        .authority()
        .admit(principal.session())
        .map_err(|_| internal!("authority_failure"))?;
    match admission.query(
        &crate::get::OneObject(Some(object)),
        Query::Get { id: id.clone() },
        now,
    ) {
        Ok(Response::Ok { .. }) => Ok(true),
        Ok(Response::Refused { .. }) | Err(ont_core::Error::Unavailable) => Ok(false),
        Err(_) => Err(internal!("authority_failure").into()),
    }
}
// Check rule reference preconditions before expected revisions, so an unreadable,
// missing source is never misreported as an ordinary revision race. Availability
// of every rule reference is checked before staleness. Criteria resolve their
// own references in evaluation order, so skipped operands are never prechecked.
#[derive(Default)]
struct ReferenceInputs {
    basis: BTreeMap<String, Value>,
    stale: bool,
}
fn check_reference_inputs(
    principal: &Principal,
    snap: &Snapshot,
    at: &ActionType,
    params: &BTreeMap<String, Value>,
    now: u64,
) -> Result<ReferenceInputs, Failure> {
    fn walk(
        principal: &Principal,
        snap: &Snapshot,
        params: &BTreeMap<String, Value>,
        now: u64,
        value: &Value,
        inputs: &mut ReferenceInputs,
    ) -> Result<(), Failure> {
        match value {
            Value::String(s) => {
                if let Some((name, _)) = s.strip_prefix('$').and_then(|p| p.split_once('.'))
                    && let Some(value) = params.get(name)
                {
                    let id = id_from_value(value).ok_or_else(|| {
                        invalid_parameter(
                            &parameter_field(name),
                            "an object id of the parameter target type",
                        )
                    })?;
                    let head = reference_head(snap, &id, principal, now)?;
                    inputs.basis.insert(
                        Snapshot::key(&id),
                        json!({"id":id,"revision":head.head.observation.revision}),
                    );
                    inputs.stale |= now > head.head.observation.fresh_until;
                }
            }
            Value::Array(a) => {
                for value in a {
                    walk(principal, snap, params, now, value, inputs)?;
                }
            }
            Value::Object(m) => {
                for value in m.values() {
                    walk(principal, snap, params, now, value, inputs)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut inputs = ReferenceInputs::default();
    for rule in &at.rules {
        for value in rule.set.values() {
            walk(principal, snap, params, now, value, &mut inputs)?;
        }
        if let Some(value) = rule.set_reference.as_ref().and_then(|r| r.value.as_ref()) {
            walk(principal, snap, params, now, value, &mut inputs)?;
        }
    }
    Ok(inputs)
}
struct Eval<'a, 'r> {
    principal: &'a Principal,
    set: &'a SchemaSet,
    /// The action's own schema: its parameters' value types and its links.
    schema: &'a Schema,
    snap: &'a Snapshot,
    params: &'a BTreeMap<String, Value>,
    actor: &'a Value,
    now: u64,
    basis: BTreeMap<String, Value>,
    at: &'a ActionType,
    /// The source and the calls of the action's function values; none
    /// where no function runs.
    run: Option<FnRun<'r>>,
}
impl Eval<'_, '_> {
    /// The first operand of a comparison: a function value outside `linked`
    /// is called (`specs/ont/action-sql.md` R22), any other value read as
    /// [`Eval::resolve`] reads it.
    fn operand(
        &mut self,
        v: &Value,
        ctx: Option<&SchemaHead>,
        property_position: bool,
    ) -> Result<Option<Value>, Failure> {
        if ctx.is_none()
            && let Some(call) = function_call(v)
        {
            return self.call_function(call);
        }
        self.resolve(v, ctx, property_position)
    }
    /// The answer of a function value in a criterion: each argument read
    /// as a literal, `$p` or `$p.prop`; one that reads none runs no call
    /// (none, so the comparison is not evaluable).
    fn call_function(&mut self, call: FunctionCall<'_>) -> Result<Option<Value>, Failure> {
        let mut args = Map::new();
        for (name, arg) in call.args.into_iter().flatten() {
            let Some(value) = self.resolve(arg, None, false)? else {
                return Ok(None);
            };
            args.insert(name.clone(), value);
        }
        let Some(run) = self.run.as_mut() else {
            return Err(function_kind_unsupported(call.function).into());
        };
        run.calls
            .call(
                &mut *run.source,
                run.grants,
                self.schema,
                call.function,
                args,
                self.now,
            )
            .map(Some)
    }
    fn note(&mut self, head: &SchemaHead) {
        self.basis.insert(
            Snapshot::key(&head.id),
            json!({"id":head.id,"revision":head.head.observation.revision}),
        );
    }
    fn not_evaluable() -> Failure {
        Refusal::new("criterion_not_evaluable").into()
    }
    fn resolve_param_ref(&mut self, p: &str) -> Result<Option<Value>, Failure> {
        let Some((name, prop)) = p.split_once('.') else {
            return Ok(None);
        };
        let Some(value) = self.params.get(name) else {
            return Ok(None);
        };
        let id = id_from_value(value).ok_or_else(|| {
            invalid_parameter(
                &parameter_field(name),
                "an object id of the parameter target type",
            )
        })?;
        let head = reference_head(self.snap, &id, self.principal, self.now)?.clone();
        self.note(&head);
        if self.now > head.head.observation.fresh_until {
            return Err(Refusal::new("rule_value_stale").into());
        }
        Ok(field_value(&head, prop).cloned().filter(|v| !v.is_null()))
    }
    fn resolve_property(
        &mut self,
        name: &str,
        ctx: Option<&SchemaHead>,
    ) -> Result<Option<Value>, Failure> {
        if let Some(head) = ctx {
            // linked() admits every candidate before passing it as context.
            let head = head.clone();
            self.note(&head);
            return Ok(field_value(&head, name).cloned().filter(|v| !v.is_null()));
        }
        // Bare name: only with exactly one reference parameter.
        let mut refs = self
            .at
            .parameters
            .iter()
            .filter(|(_, d)| matches!(d.ty, PropertyType::Ref(_)));
        let Some((pname, _)) = refs.next() else {
            return Ok(None);
        };
        if refs.next().is_some() {
            return Ok(None);
        }
        let Some(id) = self.params.get(pname).and_then(id_from_value) else {
            return Ok(None);
        };
        let Some(head) = self.visible_head(&id)? else {
            return Ok(None);
        };
        self.note(&head);
        Ok(field_value(&head, name).cloned().filter(|v| !v.is_null()))
    }
    fn resolve(
        &mut self,
        v: &Value,
        ctx: Option<&SchemaHead>,
        property_position: bool,
    ) -> Result<Option<Value>, Failure> {
        if let Value::String(s) = v {
            if let Some(p) = s.strip_prefix('$') {
                if p == "now" {
                    return Ok(Some(json!(application_time(self.now)?)));
                }
                if p.contains('.') {
                    return self.resolve_param_ref(p);
                }
                return Ok(self.params.get(p).cloned());
            }
            if property_position {
                return self.resolve_property(s, ctx);
            }
        }
        Ok(Some(v.clone()))
    }
    fn values_equal(a: &Value, b: &Value) -> Result<bool, Failure> {
        if a == b {
            return Ok(true);
        }
        if let Some(ord) = cmp_values(a, b) {
            return Ok(ord == std::cmp::Ordering::Equal);
        }
        // Same JSON kind: equality is decidable; different kinds are not.
        let same_kind = matches!(
            (a, b),
            (Value::String(_), Value::String(_))
                | (Value::Bool(_), Value::Bool(_))
                | (Value::Array(_), Value::Array(_))
                | (Value::Object(_), Value::Object(_))
                | (Value::Null, Value::Null)
        );
        if same_kind {
            Ok(false)
        } else {
            Err(Self::not_evaluable())
        }
    }
    fn eval_group(
        &mut self,
        all: &Option<Vec<Condition>>,
        any: &Option<Vec<Condition>>,
        none: &Option<Vec<Condition>>,
        ctx: Option<&SchemaHead>,
    ) -> Result<bool, Failure> {
        if let Some(cs) = all {
            return self.eval_all(cs, ctx);
        }
        if let Some(cs) = any {
            let mut out = false;
            for c in cs {
                out |= self.eval(c, ctx)?;
            }
            return Ok(out);
        }
        if let Some(cs) = none {
            let mut out = true;
            for c in cs {
                out &= !self.eval(c, ctx)?;
            }
            return Ok(out);
        }
        Ok(true)
    }
    fn eval_all(&mut self, cs: &[Condition], ctx: Option<&SchemaHead>) -> Result<bool, Failure> {
        for c in cs {
            if !self.eval(c, ctx)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn eval(&mut self, c: &Condition, ctx: Option<&SchemaHead>) -> Result<bool, Failure> {
        match c {
            Condition::Present(s) => {
                let Some(p) = s.strip_prefix('$') else {
                    return Ok(false);
                };
                if let Some((name, prop)) = p.split_once('.') {
                    let Some(value) = self.params.get(name) else {
                        return Ok(false);
                    };
                    let id = id_from_value(value).ok_or_else(|| {
                        invalid_parameter(
                            &parameter_field(name),
                            "an object id of the parameter target type",
                        )
                    })?;
                    let head = reference_head(self.snap, &id, self.principal, self.now)?.clone();
                    self.note(&head);
                    return Ok(field_value(&head, prop).is_some());
                }
                Ok(self.params.contains_key(p))
            }
            Condition::Exists(s) => self.exists_fresh(s, false),
            Condition::Fresh(s) => self.exists_fresh(s, true),
            Condition::Eq(p) => self.compare_eq(p, ctx),
            Condition::Ne(p) => Ok(!self.compare_eq(p, ctx)?),
            Condition::In(p) => {
                let decimal = self.declared_decimal(&p[0], ctx, true)
                    || self.declared_decimal(&p[1], ctx, false);
                let a = self
                    .operand(&p[0], ctx, true)?
                    .ok_or_else(Self::not_evaluable)?;
                let b = self
                    .resolve(&p[1], ctx, false)?
                    .ok_or_else(Self::not_evaluable)?;
                if decimal {
                    // Every member is compared as a decimal (R111).
                    return match b {
                        Value::Array(items) => {
                            let mut out = false;
                            for i in &items {
                                out |= decimal_order(&a, i)? == std::cmp::Ordering::Equal;
                            }
                            Ok(out)
                        }
                        _ => Ok(false),
                    };
                }
                Ok(match b {
                    Value::Array(items) => items
                        .iter()
                        .any(|i| a == *i || cmp_values(&a, i) == Some(std::cmp::Ordering::Equal)),
                    _ => false,
                })
            }
            Condition::Lt(p) => self.compare_order(p, ctx, |o| o == std::cmp::Ordering::Less),
            Condition::Le(p) => self.compare_order(p, ctx, |o| o != std::cmp::Ordering::Greater),
            Condition::Gt(p) => self.compare_order(p, ctx, |o| o == std::cmp::Ordering::Greater),
            Condition::Ge(p) => self.compare_order(p, ctx, |o| o != std::cmp::Ordering::Less),
            Condition::Actor(v) => {
                let want = self.resolve(v, ctx, false)?;
                Ok(match want {
                    // The principal alone: `agent` is the caller's claim
                    // (`specs/ont/action.md` R103).
                    Some(Value::String(s)) => {
                        self.actor.get("principal").and_then(|x| x.as_str()) == Some(s.as_str())
                    }
                    Some(Value::Object(m)) => {
                        m.iter().all(|(k, val)| self.actor.get(k) == Some(val))
                    }
                    Some(_) | None => false,
                })
            }
            Condition::Linked(link) => self.linked(link),
            Condition::All(cs) => self.eval_all(cs, ctx),
            Condition::Any(cs) => {
                let mut out = false;
                for x in cs {
                    out |= self.eval(x, ctx)?;
                }
                Ok(out)
            }
            Condition::NoneOf(cs) => {
                let mut out = true;
                for x in cs {
                    out &= !self.eval(x, ctx)?;
                }
                Ok(out)
            }
        }
    }
    fn compare_eq(&mut self, p: &[Value; 2], ctx: Option<&SchemaHead>) -> Result<bool, Failure> {
        let property_position = !p.iter().any(|v| v.as_str() == Some("$now"));
        let decimal = self.declared_decimal(&p[0], ctx, property_position)
            || self.declared_decimal(&p[1], ctx, false);
        let a = self
            .operand(&p[0], ctx, property_position)?
            .ok_or_else(Self::not_evaluable)?;
        let b = self
            .resolve(&p[1], ctx, false)?
            .ok_or_else(Self::not_evaluable)?;
        if decimal {
            return Ok(decimal_order(&a, &b)? == std::cmp::Ordering::Equal);
        }
        Self::values_equal(&a, &b)
    }
    fn compare_order(
        &mut self,
        p: &[Value; 2],
        ctx: Option<&SchemaHead>,
        ok: impl Fn(std::cmp::Ordering) -> bool,
    ) -> Result<bool, Failure> {
        let property_position = !p.iter().any(|v| v.as_str() == Some("$now"));
        let decimal = self.declared_decimal(&p[0], ctx, property_position)
            || self.declared_decimal(&p[1], ctx, false);
        let a = self
            .operand(&p[0], ctx, property_position)?
            .ok_or_else(Self::not_evaluable)?;
        let b = self
            .resolve(&p[1], ctx, false)?
            .ok_or_else(Self::not_evaluable)?;
        if decimal {
            return decimal_order(&a, &b).map(&ok);
        }
        cmp_values(&a, &b).map(&ok).ok_or_else(Self::not_evaluable)
    }
    /// Whether a comparison operand names a parameter or a property whose
    /// declared type is `decimal` (R111); a literal names none. The operand
    /// is read as [`Eval::resolve`] reads it.
    fn declared_decimal(
        &self,
        v: &Value,
        ctx: Option<&SchemaHead>,
        property_position: bool,
    ) -> bool {
        if ctx.is_none()
            && let Some(call) = function_call(v)
        {
            // A function value names a decimal by its `returns` (R111).
            return self
                .schema
                .functions
                .get(call.function)
                .and_then(|def| def.returns.as_ref())
                .is_some_and(|ty| ont_core::schema::is_decimal_type(self.schema, ty));
        }
        let Value::String(s) = v else {
            return false;
        };
        if let Some(p) = s.strip_prefix('$') {
            if p == "now" {
                return false;
            }
            if let Some((name, prop)) = p.split_once('.') {
                return match self.at.parameters.get(name).map(|d| &d.ty) {
                    Some(PropertyType::Ref(r)) => self.property_decimal(&r.target, prop),
                    _ => false,
                };
            }
            return self
                .at
                .parameters
                .get(p)
                .is_some_and(|d| ont_core::schema::is_decimal_type(self.schema, &d.ty));
        }
        if !property_position {
            return false;
        }
        if let Some(head) = ctx {
            return self.property_decimal(&head.id.object_type, s);
        }
        // A bare name: a property of the action's only reference parameter.
        let mut refs = self.at.parameters.values().filter_map(|d| match &d.ty {
            PropertyType::Ref(r) => Some(&r.target),
            _ => None,
        });
        match (refs.next(), refs.next()) {
            (Some(target), None) => self.property_decimal(target, s),
            _ => false,
        }
    }
    fn property_decimal(&self, object_type: &str, property: &str) -> bool {
        self.set.schema_of(object_type).is_some_and(|schema| {
            schema
                .object_types
                .get(object_type)
                .and_then(|t| t.properties.get(property))
                .is_some_and(|p| ont_core::schema::is_decimal_type(schema, &p.ty))
        })
    }
    // Presence-style reads hide inadmissible heads exactly as missing heads.
    // All admission decisions still go through the shared reference boundary.
    fn visible_head(&self, id: &Id) -> Result<Option<SchemaHead>, Failure> {
        match reference_head(self.snap, id, self.principal, self.now) {
            Ok(head) => Ok(Some(head.clone())),
            Err(Failure::Refused(r)) if r.code == "rule_reference_unavailable" => Ok(None),
            Err(failure) => Err(failure),
        }
    }
    fn exists_fresh(&mut self, s: &str, fresh: bool) -> Result<bool, Failure> {
        let Some(p) = s.strip_prefix('$') else {
            return Ok(false);
        };
        let Some(v) = self.params.get(p).cloned() else {
            return Ok(false);
        };
        if let Some(id) = id_from_value(&v) {
            match self.visible_head(&id)? {
                Some(head) => {
                    self.note(&head);
                    Ok(!fresh || self.now <= head.head.observation.fresh_until)
                }
                None => Ok(false),
            }
        } else {
            Ok(!v.is_null())
        }
    }
    fn linked(&mut self, link: &ont_core::schema::LinkedConditionWire) -> Result<bool, Failure> {
        let Some(pname) = link.from.strip_prefix('$') else {
            return Err(Refusal::new("criterion_not_evaluable")
                .with("link", json!(link.link))
                .into());
        };
        let Some(from_val) = self.params.get(pname).cloned() else {
            return Ok(false);
        };
        let Some(from_id) = id_from_value(&from_val) else {
            return Ok(false);
        };
        // The link of the action's own schema (R107); a link of the same name
        // in another installed domain is not followed.
        let Some(lt) = own_link(self.schema, &link.link).cloned() else {
            return Err(Refusal::new("criterion_not_evaluable")
                .with("link", json!(link.link))
                .into());
        };
        let mut candidates: Vec<SchemaHead> = Vec::new();
        if lt.names.forward == link.link {
            if let Some(src) = self.visible_head(&from_id)? {
                self.note(&src);
                if let Some(v) = field_value(&src, &lt.via).cloned() {
                    for tid in ids_from_value(&v) {
                        if let Some(t) = self.visible_head(&tid)? {
                            candidates.push(t);
                        }
                    }
                }
            }
        } else if let Some(src) = self.visible_head(&from_id)? {
            self.note(&src);
            for h in self.snap.scan_type(&lt.from) {
                let Some(head) = self.visible_head(&h.id)? else {
                    continue;
                };
                if let Some(v) = field_value(&head, &lt.via)
                    && ids_from_value(v).contains(&from_id)
                {
                    candidates.push(head);
                }
            }
        }
        for cand in candidates {
            self.note(&cand);
            match &link.condition {
                None => return Ok(true),
                Some(g) => {
                    if self.eval_group(&g.all, &g.any, &g.none, Some(&cand))? {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
}
type CriteriaOutcome = (Vec<Value>, BTreeMap<String, Value>, Vec<Criterion>);
type ObjectState = (BTreeMap<String, Knowledge>, Option<String>, bool, Scope);
#[allow(clippy::too_many_arguments)]
fn eval_criteria(
    principal: &Principal,
    set: &SchemaSet,
    schema: &Schema,
    snap: &Snapshot,
    at: &ActionType,
    params: &BTreeMap<String, Value>,
    actor: &Value,
    now: u64,
    run: Option<FnRun<'_>>,
) -> Result<CriteriaOutcome, Failure> {
    let mut ev = Eval {
        principal,
        set,
        schema,
        snap,
        params,
        actor,
        now,
        basis: BTreeMap::new(),
        at,
        run,
    };
    let mut results = Vec::new();
    let mut failed = Vec::new();
    for crit in &at.submission_criteria {
        let passed = match ev.eval_group(&crit.all, &crit.any, &crit.none, None) {
            Ok(passed) => passed,
            Err(Failure::Refused(r)) if r.code == "rule_value_stale" => {
                results.push(json!({"code":crit.code,"message":crit.message,"passed":false,"precondition":"rule_value_stale"}));
                failed.push(crit.clone());
                continue;
            }
            Err(failure) => return Err(failure),
        };
        results.push(json!({"code":crit.code,"message":crit.message,"passed":passed}));
        if !passed {
            failed.push(crit.clone());
        }
    }
    Ok((results, ev.basis, failed))
}

#[derive(Clone)]
struct Planned {
    id: Id,
    scope: Scope,
    change: Change,
    supersedes: Option<String>,
    fields: BTreeMap<String, Knowledge>,
    revision: String,
    inputs: BTreeMap<String, String>,
}
struct Planner<'a> {
    /// The action type's name, for a refusal's pointer.
    action_name: String,
    principal: &'a Principal,
    schema: &'a Schema,
    set: &'a SchemaSet,
    snap: Snapshot,
    params: &'a BTreeMap<String, Value>,
    /// The actor the action log entry of this call records (R12, R13):
    /// its `role` is a rule's `$actor.role` (R120).
    actor: &'a Value,
    /// Per index of a planned edit, the properties its rule set from
    /// `$actor.role` and the value written (R120; `validate` shows them).
    actor_values: BTreeMap<usize, Map<String, Value>>,
    action_id: String,
    now: u64,
    basis: BTreeMap<String, Value>,
    edit_index: usize,
    planned: Vec<Planned>,
    overlay: BTreeMap<String, ObjectState>,
}
impl<'a> Planner<'a> {
    fn substitute(&mut self, v: &Value) -> Result<Option<Value>, Failure> {
        match v {
            Value::String(s) => {
                let Some(p) = s.strip_prefix('$') else {
                    return Ok(Some(v.clone()));
                };
                if p == "now" {
                    return Ok(Some(json!(application_time(self.now)?)));
                }
                if let Some((name, prop)) = p.split_once('.') {
                    let Some(value) = self.params.get(name) else {
                        return Ok(None);
                    };
                    let id = id_from_value(value).ok_or_else(|| {
                        invalid_parameter(
                            &parameter_field(name),
                            "an object id of the parameter target type",
                        )
                    })?;
                    let head = reference_head(&self.snap, &id, self.principal, self.now)?;
                    self.basis.insert(
                        Snapshot::key(&id),
                        json!({"id":id,"revision":head.head.observation.revision}),
                    );
                    if self.now > head.head.observation.fresh_until {
                        return Err(Refusal::new("rule_value_stale").into());
                    }
                    return field_value(head, prop)
                        .cloned()
                        .filter(|v| !v.is_null())
                        .map(Some)
                        .ok_or_else(|| {
                            Refusal::new("rule_value_unavailable")
                                .with("parameter", json!(name))
                                .with("property", json!(prop))
                                .into()
                        });
                }
                Ok(self.params.get(p).cloned())
            }
            Value::Array(values) => {
                let mut out = Vec::new();
                for value in values {
                    let Some(value) = self.substitute(value)? else {
                        return Ok(None);
                    };
                    out.push(value);
                }
                Ok(Some(Value::Array(out)))
            }
            Value::Object(values) => {
                let mut out = Map::new();
                for (key, value) in values {
                    let Some(value) = self.substitute(value)? else {
                        return Ok(None);
                    };
                    out.insert(key.clone(), value);
                }
                Ok(Some(Value::Object(out)))
            }
            _ => Ok(Some(v.clone())),
        }
    }

    fn state(&self, id: &Id) -> Option<ObjectState> {
        if let Some(s) = self.overlay.get(&Snapshot::key(id)) {
            return Some(s.clone());
        }
        self.snap.head(id).map(|h| {
            (
                h.head.observation.fields.clone(),
                Some(h.head.observation.revision.clone()),
                h.retracted,
                h.scope.clone(),
            )
        })
    }
    /// The object a rule of R108 edits: the supplied value of the parameter
    /// its `target` names, or of the only declared reference parameter to
    /// its type. `None` when the request does not supply it; no other
    /// parameter value is read as a target.
    fn rule_target(
        &self,
        at: &ActionType,
        rule: &ActionRule,
        object_type: &str,
    ) -> Result<Option<Id>, Failure> {
        let name = at.rule_target_parameter(rule, object_type).map_err(|()| {
            let i = at
                .rules
                .iter()
                .position(|r| std::ptr::eq(r, rule))
                .unwrap_or(0);
            ambiguous_rule_target(&self.action_name, i)
        })?;
        Ok(name
            .and_then(|name| self.params.get(name))
            .and_then(id_from_value)
            .filter(|id| id.object_type == object_type))
    }
    /// The refusal of a rule whose target the request does not supply: at the
    /// parameter `target` names; without `target`, at the only reference
    /// parameter when the request gives it a value that is no object id,
    /// else at `/parameters` (as on the base).
    fn missing_target(
        &self,
        at: &ActionType,
        rule: &ActionRule,
        object_type: &str,
        what: &str,
    ) -> Failure {
        let (field, hint) = match (&rule.target, at.rule_target_parameter(rule, object_type)) {
            (Some(_), Ok(Some(name))) => (
                parameter_field(name),
                format!(
                    "Pass parameter '{name}' of type {}.",
                    at.parameters
                        .get(name)
                        .map(|d| describe_parameter_type(self.schema, &d.ty))
                        .unwrap_or_else(|| format!("{{\"ref\":\"{object_type}\"}}"))
                ),
            ),
            (None, Ok(Some(name))) if self.params.contains_key(name) => (
                parameter_field(name),
                format!(
                    "Parameter '{name}' requires type {}.",
                    at.parameters
                        .get(name)
                        .map(|d| describe_parameter_type(self.schema, &d.ty))
                        .unwrap_or_else(|| format!("{{\"ref\":\"{object_type}\"}}"))
                ),
            ),
            _ => (
                "/parameters".to_string(),
                format!(
                    "Pass a reference parameter of type {{\"ref\":\"{object_type}\"}} (see ont action list)."
                ),
            ),
        };
        invalid_parameter_with_hint(&field, what, hint)
    }
    fn required_target(
        &self,
        at: &ActionType,
        rule: &ActionRule,
        object_type: &str,
        what: &str,
    ) -> Result<Id, Failure> {
        self.rule_target(at, rule, object_type)?
            .ok_or_else(|| self.missing_target(at, rule, object_type, what))
    }
    /// Like [`Planner::create_key`], but answers `Ok(None)` when the
    /// designated key parameter is absent from `self.params` (used by
    /// `action options` when other required parameters are missing).
    fn create_key_is_supplied(
        &self,
        at: &ActionType,
        object_type: &str,
    ) -> Result<Option<String>, Failure> {
        let ty = self
            .schema
            .object_types
            .get(object_type)
            .ok_or_else(|| Failure::from(Refusal::new("unknown_type")))?;
        if ty.primary_key.from.as_deref() == Some("$action_id") {
            return Ok(Some(self.action_id.clone()));
        }
        let name = ty
            .primary_key
            .from
            .as_deref()
            .and_then(|pointer| at.create_key_parameter(object_type, pointer))
            .ok_or_else(|| {
                invalid_parameter(
                    "/parameters",
                    "schema does not determine the primary-key parameter",
                )
            })?;
        if !self.params.contains_key(name) {
            return Ok(None);
        }
        self.create_key(at, object_type).map(Some)
    }
    fn create_key(&self, at: &ActionType, object_type: &str) -> Result<String, Failure> {
        let ty = self
            .schema
            .object_types
            .get(object_type)
            .ok_or_else(|| Failure::from(Refusal::new("unknown_type")))?;
        if ty.primary_key.from.as_deref() == Some("$action_id") {
            return Ok(self.action_id.clone());
        }
        let name = ty
            .primary_key
            .from
            .as_deref()
            .and_then(|pointer| at.create_key_parameter(object_type, pointer))
            .ok_or_else(|| {
                invalid_parameter(
                    "/parameters",
                    "schema does not determine the primary-key parameter",
                )
            })?;
        let value = self.params.get(name).and_then(|v| v.get("native_key"));
        value
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                let parent = parameter_field(name);
                invalid_parameter(
                    &if value.is_some() {
                        format!("{parent}/native_key")
                    } else {
                        parent
                    },
                    "schema rule requires native_key in its designated reference parameter",
                )
            })
    }
    // Snapshot contains only admitted live heads; hidden parameters equal missing.
    fn scope_for_create(&self, at: &ActionType, object_type: &str) -> Scope {
        let mut keys = BTreeMap::new();
        if !self.schema.scope_keys.is_empty() {
            for name in self.params.keys() {
                let _ = at;
                if let Some(v) = self.params.get(name)
                    && let Some(id) = id_from_value(v)
                    && let Some(h) = self.snap.live(&id)
                    && let Scope::Domain { keys: ks, .. } = &h.scope
                {
                    keys = ks.clone();
                    break;
                }
            }
        }
        let _ = object_type;
        Scope::Domain {
            namespace: self.schema.namespace.clone(),
            domain: self.schema.domain.clone(),
            keys,
        }
    }
    fn push(
        &mut self,
        id: Id,
        scope: Scope,
        change: Change,
        supersedes: Option<String>,
        fields: BTreeMap<String, Knowledge>,
    ) -> Value {
        let revision = format!("{}#{}", self.action_id, self.edit_index);
        self.edit_index += 1;
        let retracted = change == Change::Retraction;
        self.overlay.insert(
            Snapshot::key(&id),
            (
                fields.clone(),
                Some(revision.clone()),
                retracted,
                scope.clone(),
            ),
        );
        let inputs = if change == Change::Update {
            self.planned
                .iter()
                .rev()
                .find(|p| p.id == id)
                .map(|p| p.inputs.clone())
                .unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        self.planned.push(Planned {
            id: id.clone(),
            scope,
            change: change.clone(),
            supersedes,
            fields,
            revision: revision.clone(),
            inputs,
        });
        json!({"id":id,"revision":revision,"change":serde_json::to_value(change).unwrap_or(Value::Null)})
    }
    /// The plan of a test of the planner alone: no function runs.
    #[cfg(test)]
    fn plan(&mut self, at: &ActionType) -> Result<Vec<Value>, Failure> {
        self.plan_with(at, None)
    }
    /// The answer of a function value as a `set` value: each argument
    /// substituted as a rule value; one that gives none runs no call (the
    /// member is skipped); a null answer is refused
    /// `function_answer_invalid` (`specs/ont/action-sql.md` R22).
    fn call_function(
        &mut self,
        call: FunctionCall<'_>,
        run: &mut Option<FnRun<'_>>,
    ) -> Result<Option<Value>, Failure> {
        let mut args = Map::new();
        for (name, arg) in call.args.into_iter().flatten() {
            let Some(value) = self.substitute(arg)? else {
                return Ok(None);
            };
            args.insert(name.clone(), value);
        }
        let Some(run) = run.as_mut() else {
            return Err(function_kind_unsupported(call.function).into());
        };
        let answer = run.calls.call(
            &mut *run.source,
            run.grants,
            self.schema,
            call.function,
            args,
            self.now,
        )?;
        if answer.is_null() {
            return Err(Refusal::new("function_answer_invalid")
                .with("function", json!(call.function))
                .into());
        }
        Ok(Some(answer))
    }
    fn plan_with(
        &mut self,
        at: &ActionType,
        run: Option<FnRun<'_>>,
    ) -> Result<Vec<Value>, Failure> {
        self.plan_with_mode(at, run, false)
    }
    /// Run `at`'s rules over the snapshot and overlay. With `partial = true`
    /// (`specs/ont/action-sql.md` R31), rules whose target or key parameter is
    /// not yet supplied are skipped so `action options` shares this exact
    /// planner without inventing parameter values.
    fn plan_with_mode(
        &mut self,
        at: &ActionType,
        mut run: Option<FnRun<'_>>,
        partial: bool,
    ) -> Result<Vec<Value>, Failure> {
        let mut edits = Vec::new();
        for rule in &at.rules {
            let first_edit = self.planned.len();
            // Defensive: only Ontology-owned types.
            let targets: Vec<String> = [
                rule.create_object.clone(),
                rule.modify_object.clone(),
                rule.create_or_modify_object.clone(),
                rule.delete_object.clone(),
                rule.set_reference.as_ref().map(|r| r.object_type.clone()),
                rule.clear_reference.as_ref().map(|r| r.object_type.clone()),
            ]
            .into_iter()
            .flatten()
            .collect();
            for t in &targets {
                match self.set.owner(t) {
                    Some(Owner::Ontology) => {}
                    Some(Owner::Source(_)) => {
                        return Err(Refusal::new("action_edits_source_owned")
                            .with("object_type", json!(t))
                            .into());
                    }
                    None => return Err(Refusal::new("unknown_type").into()),
                }
            }
            let first_out = edits.len();
            let mut set_map = BTreeMap::new();
            let mut actor_set = Map::new();
            for (key, value) in &rule.set {
                // R120: the role the log records, refused when it has none.
                if rule.actor_role_value(self.schema, at, key) == Some(true) {
                    let role = self
                        .actor
                        .get("role")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            Failure::from(
                                Refusal::new("rule_value_unavailable")
                                    .with("parameter", json!("actor"))
                                    .with("property", json!("role")),
                            )
                        })?;
                    actor_set.insert(key.clone(), json!(role));
                    set_map.insert(key.clone(), json!(role));
                    continue;
                }
                let value = match function_call(value) {
                    Some(call) => self.call_function(call, &mut run)?,
                    None => self.substitute(value)?,
                };
                if let Some(value) = value {
                    set_map.insert(key.clone(), value);
                }
            }
            if !rule.set.is_empty()
                && set_map.is_empty()
                && (rule.create_object.is_some()
                    || rule.modify_object.is_some()
                    || rule.create_or_modify_object.is_some())
            {
                if let Some(t) = &rule.modify_object {
                    if partial && self.rule_target(at, rule, t)?.is_none() {
                        continue;
                    }
                    self.modify_target(at, rule, t, None)?;
                }
                continue;
            }
            if let Some(t) = &rule.create_object {
                if partial && self.create_key_is_supplied(at, t)?.is_none() {
                    continue;
                }
                edits.push(self.do_create(at, rule, t, &set_map, false)?);
            } else if let Some(t) = &rule.create_or_modify_object {
                // Pointer keys designate the upsert target as well as new keys.
                if self
                    .schema
                    .object_types
                    .get(t)
                    .and_then(|ty| ty.primary_key.from.as_deref())
                    .is_some_and(|p| p.starts_with('/'))
                {
                    if partial && self.create_key_is_supplied(at, t)?.is_none() {
                        continue;
                    }
                    edits.push(self.do_create(at, rule, t, &set_map, true)?);
                } else {
                    // Action-id keyed types edit the object of their target
                    // parameter (R108); an absent target creates.
                    let target = self.rule_target(at, rule, t)?;
                    if let Some(id) = &target
                        && self.snap.unreadable_occupied.contains(&Snapshot::key(id))
                    {
                        return Err(Refusal::new("rule_reference_unavailable").into());
                    }
                    if let Some(id) = target
                        && self.state(&id).is_some_and(|(_, _, r, _)| !r)
                    {
                        edits.push(self.do_modify(at, rule, t, &set_map, Some(id))?);
                    } else {
                        edits.push(self.do_create(at, rule, t, &set_map, true)?);
                    }
                }
            } else if let Some(t) = &rule.modify_object {
                if partial && self.rule_target(at, rule, t)?.is_none() {
                    continue;
                }
                edits.push(self.do_modify(at, rule, t, &set_map, None)?);
            } else if let Some(t) = &rule.delete_object {
                if partial && self.rule_target(at, rule, t)?.is_none() {
                    continue;
                }
                let id = self.required_target(
                    at,
                    rule,
                    t,
                    "an object id parameter whose object_type matches the rule target",
                )?;
                let (_, head, _, scope) = self.target_state(&id)?;
                edits.push(self.push(id, scope, Change::Retraction, head, BTreeMap::new()));
            } else if let Some(r) = &rule.set_reference {
                if partial && self.rule_target(at, rule, &r.object_type)?.is_none() {
                    continue;
                }
                edits.extend(self.do_set_ref(at, rule, r, false)?);
            } else if let Some(r) = &rule.clear_reference {
                if partial && self.rule_target(at, rule, &r.object_type)?.is_none() {
                    continue;
                }
                edits.extend(self.do_set_ref(at, rule, r, true)?);
            }
            if !actor_set.is_empty() {
                for i in first_out..edits.len() {
                    self.actor_values.insert(i, actor_set.clone());
                }
            }
            let mut assignments: BTreeMap<String, Option<String>> = rule
                .set
                .iter()
                .filter(|(property, _)| set_map.contains_key(*property))
                .map(|(property, value)| {
                    // An answer is a literal: it names no input.
                    let input = match function_call(value) {
                        Some(_) => None,
                        None => rule_input(self.params, value),
                    };
                    (property.clone(), input)
                })
                .collect();
            if let Some(r) = &rule.set_reference {
                assignments.insert(
                    r.property.clone(),
                    r.value.as_ref().and_then(|v| rule_input(self.params, v)),
                );
            }
            if let Some(r) = &rule.clear_reference {
                assignments.insert(r.property.clone(), None);
            }
            for planned in &mut self.planned[first_edit..] {
                for (property, input) in &assignments {
                    if let Some(input) = input {
                        planned.inputs.insert(property.clone(), input.clone());
                    } else {
                        planned.inputs.remove(property);
                    }
                }
            }
        }
        Ok(edits)
    }
    fn do_create(
        &mut self,
        at: &ActionType,
        rule: &ActionRule,
        t: &str,
        set_map: &BTreeMap<String, Value>,
        or_modify: bool,
    ) -> Result<Value, Failure> {
        let key = self.create_key(at, t)?;
        let id = Id {
            object_type: t.to_string(),
            namespace: self.schema.namespace.clone(),
            native_key: key,
        };
        if self.snap.unreadable_occupied.contains(&Snapshot::key(&id)) {
            return Err(if or_modify {
                Refusal::new("rule_reference_unavailable").into()
            } else {
                revision_conflict(&id)
            });
        }
        if let Some((fields, head, retracted, scope)) = self.state(&id)
            && !retracted
        {
            let _ = (fields, head, scope);
            if or_modify {
                // The key (from a parameter or a pointer) names an
                // existing object: plan a modification, as in validate.
                return self.do_modify(at, rule, t, set_map, Some(id));
            }
            return Err(revision_conflict(&id));
        }
        let _ = at;
        let scope = self.scope_for_create(at, t);
        let fields: BTreeMap<String, Knowledge> = set_map
            .iter()
            .map(|(k, v)| (k.clone(), Knowledge::Value(v.clone())))
            .collect();
        Ok(self.push(id, scope, Change::Initial, None, fields))
    }
    fn modify_target(
        &self,
        at: &ActionType,
        rule: &ActionRule,
        t: &str,
        target: Option<Id>,
    ) -> Result<(Id, ObjectState), Failure> {
        let id = match target {
            Some(id) => id,
            None => self.required_target(
                at,
                rule,
                t,
                "an object id parameter whose object_type matches the rule target",
            )?,
        };
        Ok((id.clone(), self.target_state(&id)?))
    }
    // Admit original live heads even after an earlier rule overlaid them. Only
    // newly created/recreated objects have no original live head to admit.
    fn target_state(&self, id: &Id) -> Result<ObjectState, Failure> {
        if self.snap.live(id).is_some() || !self.overlay.contains_key(&Snapshot::key(id)) {
            reference_head(&self.snap, id, self.principal, self.now)?;
        }
        self.state(id)
            .filter(|(_, _, retracted, _)| !retracted)
            .ok_or_else(|| Refusal::new("rule_reference_unavailable").into())
    }
    fn do_modify(
        &mut self,
        at: &ActionType,
        rule: &ActionRule,
        t: &str,
        set_map: &BTreeMap<String, Value>,
        target: Option<Id>,
    ) -> Result<Value, Failure> {
        let (id, (cur, head, _, scope)) = self.modify_target(at, rule, t, target)?;
        let mut fields = cur;
        if let Some(ty) = self.schema.object_types.get(&id.object_type) {
            fields.retain(|k, _| ty.properties.contains_key(k));
        }
        for (k, v) in set_map {
            fields.insert(k.clone(), Knowledge::Value(v.clone()));
        }
        Ok(self.push(id, scope, Change::Update, head, fields))
    }
    fn do_set_ref(
        &mut self,
        at: &ActionType,
        rule: &ActionRule,
        r: &ont_core::schema::ReferenceRule,
        clear: bool,
    ) -> Result<Option<Value>, Failure> {
        let id = self.required_target(
            at,
            rule,
            &r.object_type,
            "an object id parameter whose object_type matches the reference rule target",
        )?;
        let (cur, head, _, scope) = self.target_state(&id)?;
        let mut fields = cur;
        if let Some(ty) = self.schema.object_types.get(&id.object_type) {
            fields.retain(|k, _| ty.properties.contains_key(k));
        }
        if clear {
            fields.insert(r.property.clone(), Knowledge::Missing);
        } else {
            let raw = r.value.as_ref().ok_or_else(|| {
                invalid_parameter("/parameters", "schema rule requires a reference value")
            })?;
            let Some(v) = self.substitute(raw)? else {
                return Ok(None);
            };
            // Array ref: add unique.
            let is_array = self
                .schema
                .object_types
                .get(&r.object_type)
                .and_then(|ty| ty.properties.get(&r.property))
                .is_some_and(|p| matches!(p.ty, PropertyType::Array(_)));
            if is_array {
                let mut arr: Vec<Value> = match fields.get(&r.property) {
                    Some(Knowledge::Value(Value::Array(a))) => a.clone(),
                    _ => Vec::new(),
                };
                if !arr.contains(&v) {
                    arr.push(v);
                }
                fields.insert(r.property.clone(), Knowledge::Value(Value::Array(arr)));
            } else {
                fields.insert(r.property.clone(), Knowledge::Value(v));
            }
        }
        Ok(Some(self.push(id, scope, Change::Update, head, fields)))
    }
}
/// The one field check shared by validate and apply: every planned
/// object (except a retraction, whose fields are empty by definition)
/// must satisfy the store's field validation before anything is written.
fn check_planned(set: &SchemaSet, planner: &Planner<'_>) -> Result<(), Failure> {
    for p in &planner.planned {
        if p.change == Change::Retraction {
            continue;
        }
        if let Err(v) = set.validate_fields(&p.id.object_type, &p.fields) {
            let prop = v
                .pointer
                .strip_prefix("/fields/")
                .unwrap_or(&v.pointer)
                .replace("~1", "/")
                .replace("~0", "~");
            let field = p
                .inputs
                .get(&prop)
                .map(String::as_str)
                .unwrap_or("/parameters");
            return Err(parameter_refusal(field, "schema rule produces a property that must satisfy its declared type, required flag and value-type constraints")
                .with("property", json!(prop)).into());
        }
    }
    Ok(())
}
fn revision_conflict(id: &Id) -> Failure {
    Refusal::new("revision_conflict")
        .with("id", serde_json::to_value(id).unwrap_or(Value::Null))
        .into()
}

pub(crate) fn application_time(secs: u64) -> Result<String, Failure> {
    if secs > FRESH_UNTIL_MAX {
        return Err(Refusal::new("application_time_out_of_range").into());
    }
    let stamp = utc_stamp(secs);
    Ok(format!(
        "{}-{}-{}T{}:{}:{}Z",
        &stamp[..4],
        &stamp[4..6],
        &stamp[6..8],
        &stamp[9..11],
        &stamp[11..13],
        &stamp[13..15]
    ))
}
fn uses_now(at: &ActionType) -> bool {
    fn contains(v: &Value) -> bool {
        match v {
            Value::String(s) => s == "$now",
            Value::Array(a) => a.iter().any(contains),
            Value::Object(m) => m.values().any(contains),
            _ => false,
        }
    }
    at.rules.iter().any(|r| {
        r.set.values().any(contains)
            || r.set_reference
                .as_ref()
                .and_then(|r| r.value.as_ref())
                .is_some_and(contains)
    }) || at.submission_criteria.iter().any(|c| {
        [&c.all, &c.any, &c.none]
            .into_iter()
            .flatten()
            .any(|cs| serde_json::to_value(cs).as_ref().is_ok_and(contains))
    })
}
/// `secs` as `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn utc_string(secs: u64) -> String {
    let stamp = utc_stamp(secs);
    format!(
        "{}-{}-{}T{}:{}:{}Z",
        &stamp[..stamp.len() - 12],
        &stamp[stamp.len() - 12..stamp.len() - 10],
        &stamp[stamp.len() - 10..stamp.len() - 8],
        &stamp[stamp.len() - 7..stamp.len() - 5],
        &stamp[stamp.len() - 5..stamp.len() - 3],
        &stamp[stamp.len() - 3..stamp.len() - 1]
    )
}
fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let tod = secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!(
        "{year:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}
fn pins_for(set: &SchemaSet, domain: &str) -> BTreeMap<String, ont_core::schema::SchemaPin> {
    set.pin(domain)
        .map(|p| (domain.to_string(), p.clone()))
        .into_iter()
        .collect()
}
fn check_expected(
    snap: &Snapshot,
    expected: &Option<Vec<ExpectedHead>>,
    principal: &Principal,
    now: u64,
) -> Result<Vec<Value>, Failure> {
    let mut basis = Vec::new();
    if let Some(list) = expected {
        for e in list {
            let head = reference_head(snap, &e.id, principal, now)?;
            if head.head.observation.revision != e.revision {
                return Err(revision_conflict(&e.id));
            }
            basis.push(json!({"id":e.id,"revision":e.revision}));
        }
    }
    Ok(basis)
}
fn insert_snap(snap: &mut Snapshot, h: SchemaHead, max: usize) -> Result<(), Failure> {
    let is_new = snap.head(&h.id).is_none();
    snap.insert(h);
    if is_new && snap.heads.len() > max {
        return Err(Refusal::new("snapshot_too_large").into());
    }
    Ok(())
}
/// The link type of `schema` whose forward or reverse name is `name`; link
/// names are unique inside one schema and may repeat across domains.
fn own_link<'a>(schema: &'a Schema, name: &str) -> Option<&'a ont_core::schema::LinkType> {
    schema
        .link_types
        .values()
        .find(|lt| lt.names.forward == name || lt.names.reverse == name)
}
fn collect_linked_scans(
    schema: &Schema,
    snap: &Snapshot,
    params: &BTreeMap<String, Value>,
    c: &Condition,
    out: &mut BTreeSet<(String, String, Id)>,
) {
    match c {
        Condition::Linked(link) => {
            // Only the action's own schema's link is scanned (R107).
            if let Some(lt) = own_link(schema, &link.link)
                && lt.names.reverse == link.link
                && let Some(id) = link
                    .from
                    .strip_prefix('$')
                    .and_then(|p| params.get(p))
                    .and_then(id_from_value)
                && snap.live(&id).is_some()
            {
                out.insert((lt.from.clone(), lt.via.clone(), id));
            }
            if let Some(g) = &link.condition {
                for cs in [&g.all, &g.any, &g.none].into_iter().flatten() {
                    for x in cs {
                        collect_linked_scans(schema, snap, params, x, out);
                    }
                }
            }
        }
        Condition::All(cs) | Condition::Any(cs) | Condition::NoneOf(cs) => {
            for x in cs {
                collect_linked_scans(schema, snap, params, x, out);
            }
        }
        _ => {}
    }
}
pub(crate) trait SnapshotSource {
    fn fetch_access(&mut self, id: &Id) -> Result<Option<HeadAccess>, Failure>;
    fn fetch_head(&mut self, access: &HeadAccess) -> Result<Option<SchemaHead>, Failure>;
    /// One answer per access, in order, each equal to `fetch_head` of that
    /// access: the admitted heads of a scan page loaded at once
    /// (`specs/ont/read-sql.md` R45). The second store core batches them.
    fn fetch_heads(&mut self, accesses: &[HeadAccess]) -> Vec<Result<Option<SchemaHead>, Failure>> {
        accesses.iter().map(|a| self.fetch_head(a)).collect()
    }
    #[allow(clippy::too_many_arguments)]
    fn fetch_linked(
        &mut self,
        ty: &str,
        via: &str,
        target: &Id,
        scopes: &[Scope],
        now: u64,
        limit: usize,
        after: Option<&Id>,
    ) -> Result<Vec<HeadAccess>, Failure>;
    fn fetch_scan(
        &mut self,
        ty: &str,
        limit: usize,
        after: Option<&Id>,
    ) -> Result<Vec<HeadAccess>, Failure>;
}
/// The reads of a validation: the snapshot's sources and the number of
/// applied actions an action id is allocated from.
pub(crate) trait ActionSource: SnapshotSource {
    fn action_count(&mut self) -> Result<usize, Failure>;
    /// Whether the function values of an action run on this source (the
    /// second core's); the present core refuses such an action
    /// (`specs/ont/fn.md` R39).
    fn runs_functions(&self) -> bool {
        false
    }
    /// The answer of the function `name` of kind sql of `schema`, its
    /// arguments checked, read in the state this source reads
    /// (`specs/ont/action-sql.md` R22), each view its text reads read by a
    /// grant of `grants` in a role-checked domain (`specs/ont/fn.md` R40);
    /// a refusal names no function.
    fn run_function(
        &mut self,
        schema: &Schema,
        name: &str,
        def: &FunctionDef,
        args: &BTreeMap<String, Value>,
        now: u64,
        grants: &GrantView,
    ) -> Result<Value, Failure> {
        let _ = (schema, def, args, now, grants);
        Err(function_kind_unsupported(name).into())
    }
    /// The greatest sequence of an applied action of `domain`'s file, in
    /// the state this source reads (`specs/ont/action-sql.md` R24).
    fn last_applied_seq(&mut self, domain: &str) -> Result<Option<u64>, Failure> {
        let _ = domain;
        Ok(None)
    }
}

/// The refusal of a function value where no function runs
/// (`specs/ont/fn.md` R39).
fn function_kind_unsupported(function: &str) -> Refusal {
    Refusal::new("function_kind_unsupported")
        .with("kind", json!("sql"))
        .with("function", json!(function))
}

/// The present core's refusal of an action type with a function value,
/// after its grant check and before its parameters (`specs/ont/fn.md`
/// R39): nothing runs.
fn refuse_function_values(runs_functions: bool, at: &ActionType) -> Result<(), Failure> {
    match at.function_names().first() {
        Some(name) if !runs_functions => Err(function_kind_unsupported(name).into()),
        _ => Ok(()),
    }
}

/// The function runs of one action (`specs/ont/action-sql.md` R22 to R24):
/// the keys answered with their answers, the entries of the runs in order
/// and the last applied action sequence, read at the first run.
#[derive(Debug, Default)]
pub(crate) struct FunctionCalls {
    answered: BTreeMap<(String, String), Value>,
    entries: Vec<Value>,
    action_seq: Option<Option<u64>>,
}
impl FunctionCalls {
    /// The entries of the runs, in order.
    pub(crate) fn entries(&self) -> &[Value] {
        &self.entries
    }
    /// The answer of the function `name` of `schema` with `args`: the
    /// arguments checked as a direct call's (`specs/ont/fn.md` R6); an
    /// equal key already answered in this action gives its answer, else
    /// one run on `source`, its reads admitted by `grants`, and one entry.
    /// A refusal carries `function`.
    fn call(
        &mut self,
        source: &mut dyn ActionSource,
        grants: &GrantView,
        schema: &Schema,
        name: &str,
        args: Map<String, Value>,
        now: u64,
    ) -> Result<Value, Failure> {
        let named = |f: Failure| -> Failure {
            match f {
                Failure::Refused(r) => r.with("function", json!(name)).into(),
                other => other,
            }
        };
        let Some(def) = schema.functions.get(name) else {
            return Err(named(Refusal::new("unknown_function").into()));
        };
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
        let checked =
            check_parameter_values(schema, &declared, &Value::Object(args), "the function")
                .map_err(named)?;
        let parameters = canonical_string(&json!(checked));
        let key = (name.to_string(), parameters);
        if let Some(answer) = self.answered.get(&key) {
            return Ok(answer.clone());
        }
        if def.kind != FunctionKind::Sql {
            return Err(Refusal::new("function_kind_unsupported")
                .with("kind", json!(def.kind.as_str()))
                .with("function", json!(name))
                .into());
        }
        let action_seq = match self.action_seq {
            Some(seq) => seq,
            None => {
                let seq = source.last_applied_seq(&schema.domain)?;
                self.action_seq = Some(seq);
                seq
            }
        };
        let answer = source
            .run_function(schema, name, def, &checked, now, grants)
            .map_err(named)?;
        let text = answer.to_string();
        let mut entry = json!({
            "function":name,
            "text_sha256":sha256_hex(def.sql.as_bytes()),
            "parameters_sha256":sha256_hex(key.1.as_bytes()),
            "now":now,
            "action_seq":action_seq,
            "answer_sha256":sha256_hex(text.as_bytes())
        });
        if text.len() <= ont_sql::MAX_LOGGED_ANSWER_BYTES {
            entry["answer"] = answer.clone();
        }
        self.entries.push(entry);
        self.answered.insert(key, answer.clone());
        Ok(answer)
    }
}

/// The source and the calls of one action's function values, and the
/// grants that apply to the action's role, by which a function's reads are
/// admitted (`specs/ont/fn.md` R40).
pub(crate) struct FnRun<'r> {
    source: &'r mut dyn ActionSource,
    calls: &'r mut FunctionCalls,
    grants: &'r GrantView,
}
/// The transaction of an apply: its schema set, the domain it may write,
/// the replay lookup, the appends and the log row.
pub(crate) trait ActionTx: ActionSource {
    fn schema_set(&self) -> &SchemaSet;
    fn admit_domain(&self, domain: &str) -> Result<(), Failure>;
    fn find_action(&mut self, action_id: &str) -> Result<Option<ActionLogEntry>, Failure>;
    fn append(&mut self, item: &Append) -> Result<(), Failure>;
    /// The entries of the action's function runs for the next applied row
    /// (`specs/ont/action-sql.md` R24); the present core keeps none.
    fn set_functions(&mut self, entries: Vec<Value>) {
        let _ = entries;
    }
    fn log_action(&mut self, entry: &ActionLogEntry) -> Result<(), Failure>;
}
// All payload fetches pass here after metadata-only native admission. Filtered
// heads never enter the snapshot or its bound. Occupancy retains no payload.
fn load_access(
    snap: &mut Snapshot,
    access: HeadAccess,
    principal: &Principal,
    now: u64,
    max: usize,
    source: &mut dyn SnapshotSource,
) -> Result<(), Failure> {
    if access.retracted {
        return Ok(());
    }
    if !admit_scope(principal, &access.id, &access.scope, now)? {
        return Ok(());
    }
    load_admitted(snap, access, None, principal, now, max, source)
}
/// The rest of `load_access` for an access admitted by `admit_scope`, its
/// head `fetched` beforehand by a scan page's batched load or fetched here.
#[allow(clippy::too_many_arguments)]
fn load_admitted(
    snap: &mut Snapshot,
    access: HeadAccess,
    fetched: Option<Result<Option<SchemaHead>, Failure>>,
    principal: &Principal,
    now: u64,
    max: usize,
    source: &mut dyn SnapshotSource,
) -> Result<(), Failure> {
    let key = Snapshot::key(&access.id);
    if snap.heads.contains_key(&key) {
        return Ok(());
    }
    let fetched = match fetched {
        Some(fetched) => fetched,
        None => source.fetch_head(&access),
    };
    if let Some(h) = fetched? {
        // Store rechecks admitted metadata before fetching this payload.
        if !h.retracted && admit_scope(principal, &h.id, &h.scope, now)? {
            insert_snap(snap, h, max)?;
        }
    }
    Ok(())
}
/// `load_access` of each access of a scan page in order, the heads of the
/// page's admitted accesses not yet held fetched by one `fetch_heads` call
/// (`specs/ont/read-sql.md` R45) after `admit_scope` of each access up to
/// the first failure; an access refused by admission, or retracted, is
/// never fetched.
fn load_page(
    snap: &mut Snapshot,
    page: Vec<HeadAccess>,
    principal: &Principal,
    now: u64,
    max: usize,
    source: &mut dyn SnapshotSource,
) -> Result<(), Failure> {
    let (admitted, mut failed) = crate::around::admit_page(&page, |access| {
        admit_scope(principal, &access.id, &access.scope, now)
    });
    let wanted: Vec<usize> = (0..admitted.len())
        .filter(|&i| admitted[i] && !snap.heads.contains_key(&Snapshot::key(&page[i].id)))
        .collect();
    let mut fetched = crate::around::prefetch(&page, &wanted, |w| source.fetch_heads(w));
    for (i, access) in page.into_iter().enumerate() {
        let Some(&admit) = admitted.get(i) else {
            if let Some(e) = failed.take() {
                return Err(e);
            }
            break;
        };
        if admit {
            let fetched = fetched.get_mut(i).and_then(Option::take);
            load_admitted(snap, access, fetched, principal, now, max, source)?;
        }
    }
    Ok(())
}
fn load_named(
    snap: &mut Snapshot,
    id: &Id,
    principal: &Principal,
    now: u64,
    max: usize,
    source: &mut dyn SnapshotSource,
) -> Result<(), Failure> {
    if snap.head(id).is_none()
        && let Some(access) = source.fetch_access(id)?
    {
        load_access(snap, access, principal, now, max, source)?;
    }
    Ok(())
}
// Only creation targets retain an unreadable occupancy bit. Ordinary named
// reads and scans discard rejected metadata, so hidden scans retain no IDs.
fn load_creation_target(
    snap: &mut Snapshot,
    id: &Id,
    principal: &Principal,
    now: u64,
    max: usize,
    source: &mut dyn SnapshotSource,
) -> Result<(), Failure> {
    if snap.head(id).is_none()
        && let Some(access) = source.fetch_access(id)?
    {
        if !access.retracted && !admit_scope(principal, &access.id, &access.scope, now)? {
            snap.unreadable_occupied.insert(Snapshot::key(id));
        } else {
            load_access(snap, access, principal, now, max, source)?;
        }
    }
    Ok(())
}
// Preserve existing eager loads except for parameters used only by bare
// present. Rule planning also reads parameter heads implicitly (targets and
// inherited scope), so those dependencies are retained too.
fn presence_only_parameters(
    at: &ActionType,
    set: &SchemaSet,
    params: &BTreeMap<String, Value>,
) -> BTreeSet<String> {
    fn references(value: &Value, reads: &mut BTreeSet<String>) {
        match value {
            Value::String(s) => {
                if let Some(p) = s.strip_prefix('$') {
                    reads.insert(p.split_once('.').map_or(p, |(name, _)| name).into());
                }
            }
            Value::Array(values) => {
                for value in values {
                    references(value, reads);
                }
            }
            Value::Object(values) => {
                for value in values.values() {
                    references(value, reads);
                }
            }
            _ => {}
        }
    }
    fn condition(
        c: &Condition,
        at: &ActionType,
        linked_context: bool,
        only: &mut BTreeSet<String>,
        reads: &mut BTreeSet<String>,
    ) {
        match c {
            Condition::Present(s) if !s.contains('.') => {
                if let Some(p) = s.strip_prefix('$') {
                    only.insert(p.into());
                }
            }
            Condition::All(cs) | Condition::Any(cs) | Condition::NoneOf(cs) => {
                for c in cs {
                    condition(c, at, linked_context, only, reads);
                }
            }
            Condition::Linked(link) => {
                references(&json!(link.from), reads);
                if let Some(g) = &link.condition {
                    for cs in [&g.all, &g.any, &g.none].into_iter().flatten() {
                        for c in cs {
                            condition(c, at, true, only, reads);
                        }
                    }
                }
            }
            _ => {
                references(&serde_json::to_value(c).unwrap_or(Value::Null), reads);
                // Legacy bare-property comparisons implicitly read the action's
                // reference parameter. Retain that dependency as well.
                if let Condition::Eq(p)
                | Condition::Ne(p)
                | Condition::In(p)
                | Condition::Lt(p)
                | Condition::Le(p)
                | Condition::Gt(p)
                | Condition::Ge(p) = c
                    && !linked_context
                    && p[0].as_str().is_some_and(|s| !s.starts_with('$'))
                {
                    reads.extend(
                        at.parameters
                            .iter()
                            .filter(|(_, p)| matches!(p.ty, PropertyType::Ref(_)))
                            .map(|(name, _)| name.clone()),
                    );
                }
            }
        }
    }
    let mut only = BTreeSet::new();
    let mut reads = BTreeSet::new();
    for c in &at.submission_criteria {
        for cs in [&c.all, &c.any, &c.none].into_iter().flatten() {
            for c in cs {
                condition(c, at, false, &mut only, &mut reads);
            }
        }
    }
    for rule in &at.rules {
        references(
            &serde_json::to_value(rule).unwrap_or(Value::Null),
            &mut reads,
        );
        // Target operations select a supplied reference by its declared type.
        let targets = [
            rule.modify_object.as_deref(),
            rule.delete_object.as_deref(),
            rule.create_or_modify_object.as_deref(),
            rule.set_reference.as_ref().map(|r| r.object_type.as_str()),
            rule.clear_reference
                .as_ref()
                .map(|r| r.object_type.as_str()),
        ];
        for (name, p) in &at.parameters {
            if matches!(&p.ty, PropertyType::Ref(r) if targets.contains(&Some(r.target.as_str())))
                || params
                    .get(name)
                    .and_then(id_from_value)
                    .is_some_and(|id| targets.contains(&Some(id.object_type.as_str())))
            {
                reads.insert(name.clone());
            }
        }
        if rule
            .create_object
            .as_deref()
            .or(rule.create_or_modify_object.as_deref())
            .and_then(|t| set.schema_of(t))
            .is_some_and(|s| !s.scope_keys.is_empty())
        {
            // Creation can inherit scope from any supplied reference parameter.
            reads.extend(params.keys().cloned());
        }
    }
    only.retain(|name| !reads.contains(name));
    only
}
#[allow(clippy::too_many_arguments)]
fn load_snapshot(
    ctx: &Context,
    set: &SchemaSet,
    schema: &Schema,
    principal: &Principal,
    at: &ActionType,
    params: &BTreeMap<String, Value>,
    expected: &Option<Vec<ExpectedHead>>,
    source: &mut dyn SnapshotSource,
) -> Result<Snapshot, Failure> {
    let max = ctx.snapshot_max_heads;
    let page = ctx.snapshot_page_size.max(1);
    let mut snap = Snapshot::default();
    let mut ids: Vec<Id> = Vec::new();
    let presence_only = presence_only_parameters(at, set, params);
    for (name, v) in params {
        if !presence_only.contains(name) {
            ids.extend(ids_from_value(v));
        }
    }
    if let Some(list) = expected {
        for e in list {
            ids.push(e.id.clone());
        }
    }
    for id in &ids {
        load_named(&mut snap, id, principal, ctx.now, max, source)?;
    }
    // One hop: objects referenced by the heads just loaded (linked
    // forward targets and reference fields).
    let mut hop: Vec<Id> = Vec::new();
    for h in snap.heads.values() {
        for v in h.head.observation.fields.values() {
            if let Knowledge::Value(v) = v {
                hop.extend(ids_from_value(v));
            }
        }
    }
    for id in &hop {
        load_named(&mut snap, id, principal, ctx.now, max, source)?;
    }
    // Reverse `linked` conditions page candidates; list references retain type scans.
    let mut scan_types = BTreeSet::new();
    for crit in &at.submission_criteria {
        for cs in [&crit.all, &crit.any, &crit.none].into_iter().flatten() {
            for c in cs {
                collect_linked_scans(schema, &snap, params, c, &mut scan_types);
            }
        }
    }
    for (ty, via, target) in &scan_types {
        let list_reference = set
            .properties(ty)
            .and_then(|props| props.get(via))
            .is_some_and(|prop| matches!(prop.ty, ont_core::schema::PropertyType::Array(_)));
        let scopes = crate::search::read_scopes(principal, ty);
        let mut after: Option<Id> = None;
        loop {
            let heads = if list_reference {
                source.fetch_scan(ty, page, after.as_ref())?
            } else {
                source.fetch_linked(ty, via, target, &scopes, ctx.now, page, after.as_ref())?
            };
            let full = heads.len() == page;
            after = heads.last().map(|h| h.id.clone());
            load_page(&mut snap, heads, principal, ctx.now, max, source)?;
            if !full {
                break;
            }
        }
    }
    Ok(snap)
}
fn augment_planner(
    planner: &mut Planner<'_>,
    at: &ActionType,
    max: usize,
    source: &mut dyn SnapshotSource,
) -> Result<(), Failure> {
    let mut targets: Vec<(String, String)> = Vec::new();
    for rule in &at.rules {
        // Action-id upserts retain their existing reference-target behavior.
        // Pointer-key targets below come only from the designated key parameter.
        if let Some(t) = &rule.create_or_modify_object
            && planner
                .schema
                .object_types
                .get(t)
                .is_some_and(|ty| ty.primary_key.from.as_deref() == Some("$action_id"))
            && let Ok(Some(id)) = planner.rule_target(at, rule, t)
        {
            load_creation_target(
                &mut planner.snap,
                &id,
                planner.principal,
                planner.now,
                max,
                source,
            )?;
        }
        for t in [
            rule.create_object.clone(),
            rule.create_or_modify_object.clone(),
        ]
        .into_iter()
        .flatten()
        {
            if let Ok(key) = planner.create_key(at, &t) {
                targets.push((t, key));
            }
        }
    }
    for (t, key) in targets {
        let id = Id {
            object_type: t,
            namespace: planner.schema.namespace.clone(),
            native_key: key,
        };
        load_creation_target(
            &mut planner.snap,
            &id,
            planner.principal,
            planner.now,
            max,
            source,
        )?;
    }
    Ok(())
}
pub fn list_actions(ctx: &Context, req: &ListActionsRequest) -> Result<Answer, Failure> {
    list_actions_sql(ctx, req, &ctx.store)
}

/// `action list` on the second store core (`specs/ont/read-sql.md` R37),
/// for `ont_action_list` and `/v1/action/list` with `--sql-store`: DIR
/// opened (R3), a `domain` that is not installed refused, the read's
/// binding of R35 on that domain's schema or on every one, then the body
/// of [`list_actions`]. The store is dropped before the answer.
pub fn list_actions_sql(
    ctx: &Context,
    req: &ListActionsRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    list_actions_sql_inner(ctx, req, dir)
        .map_err(|f| crate::usage::attach_command_hint(crate::usage::Command::ActionList, f))
}

fn list_actions_sql_inner(
    ctx: &Context,
    req: &ListActionsRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    let store = crate::sql::open_read_only(dir)?;
    let set = store.schema_set();
    refuse_unknown_domain(set, req)?;
    let principal = crate::sql::read_principal(
        ctx,
        dir,
        set,
        &crate::sql::domain_schemas(set, req.domain.as_deref()),
    )?;
    list_actions_bound(set, req, &principal)
}

/// A `domain` of `action list` that is not installed.
fn refuse_unknown_domain(set: &SchemaSet, req: &ListActionsRequest) -> Result<(), Failure> {
    if let Some(d) = &req.domain
        && set.schema(d).is_none()
    {
        return Err(Refusal::input(
            "unknown_domain",
            "/domain",
            "a domain installed in this store",
        )
        .into());
    }
    Ok(())
}

/// The body of `action list` over `set`, admitted by `principal`.
fn list_actions_bound(
    set: &SchemaSet,
    req: &ListActionsRequest,
    principal: &Principal,
) -> Result<Answer, Failure> {
    let view = principal.view();
    let domains: Vec<String> = match &req.domain {
        Some(d) => vec![d.clone()],
        None => set.pins().keys().cloned().collect(),
    };
    let mut actions = Vec::new();
    for domain in &domains {
        let Some(schema) = set.schema(domain) else {
            continue;
        };
        let granted = view.action_types(domain);
        for (name, at) in &schema.action_types {
            if !granted.contains(name) {
                continue;
            }
            let mut edit_types: Vec<String> = Vec::new();
            for r in &at.rules {
                for t in [
                    r.create_object.clone(),
                    r.modify_object.clone(),
                    r.create_or_modify_object.clone(),
                    r.delete_object.clone(),
                    r.set_reference.as_ref().map(|x| x.object_type.clone()),
                    r.clear_reference.as_ref().map(|x| x.object_type.clone()),
                ]
                .into_iter()
                .flatten()
                {
                    if !edit_types.contains(&t) {
                        edit_types.push(t);
                    }
                }
            }
            actions.push(json!({
                "domain":domain,"name":name,"description":at.description,
                "parameters":at.parameters.iter().map(|(pname,p)| {
                    let allowed = match &p.ty {
                        PropertyType::ValueType(vt) => schema.value_types.get(&vt.value_type)
                            .and_then(|d| d.enum_values.clone()).map(Value::Array).unwrap_or(Value::Null),
                        _ => Value::Null,
                    };
                    json!({"name":pname,"type":serde_json::to_value(&p.ty).unwrap_or(Value::Null),"required":p.required,"description":p.description,"allowed_values":allowed,"max_bytes":p.max_bytes})
                }).collect::<Vec<_>>(),
                "criteria":at.submission_criteria,
                "criterion_codes":at.submission_criteria.iter().map(|c| c.code.clone()).collect::<Vec<_>>(),
                "edits_object_types":edit_types
            }));
        }
    }
    let pins: BTreeMap<_, _> = domains
        .iter()
        .filter_map(|d| set.pin(d).map(|p| (d.clone(), p.clone())))
        .collect();
    Ok(Answer::Enveloped {
        pins,
        revision: principal.revision()?,
        result: json!({"actions":actions}),
    })
}

/// Whether every `$name` inside a JSON value is `param` or `now`.
fn value_uses_only_param(v: &Value, param: &str) -> bool {
    match v {
        Value::String(s) => match s.strip_prefix('$') {
            Some(rest) => {
                let name = rest.split_once('.').map_or(rest, |(n, _)| n);
                name == param || name == "now"
            }
            None => true,
        },
        Value::Array(items) => items.iter().all(|x| value_uses_only_param(x, param)),
        Value::Object(map) => map.values().all(|x| value_uses_only_param(x, param)),
        _ => true,
    }
}

/// Whether a criterion's conditions reference no `$name` other than `param`
/// and `$now` (`specs/ont/action-sql.md` R30).
fn criterion_uses_only_param(crit: &Criterion, param: &str) -> bool {
    [&crit.all, &crit.any, &crit.none]
        .into_iter()
        .flatten()
        .flatten()
        .all(|c| {
            serde_json::to_value(c)
                .ok()
                .is_some_and(|v| value_uses_only_param(&v, param))
        })
}

fn blocked_entry(name: &str, code: &str, message: impl Into<String>) -> Value {
    json!({"action_type": name, "code": code, "message": message.into()})
}

fn blocked_refusal(name: &str, r: &Refusal) -> Value {
    let message = r
        .extra
        .get("message")
        .or_else(|| r.extra.get("hint"))
        .or_else(|| r.extra.get("rule"))
        .and_then(Value::as_str)
        .unwrap_or(r.code);
    blocked_entry(name, r.code, message)
}

/// `action options` on the SQL store directory `ctx.store`.
pub fn action_options(ctx: &Context, req: &ActionOptionsRequest) -> Result<Answer, Failure> {
    action_options_sql(ctx, req, &ctx.store)
}

/// Read-only `action options` on the SQL store core under `dir`
/// (`specs/ont/action-sql.md` R29 to R32). Writes no row, imports no
/// `busy.jsonl`, holds no writer lock, and refuses missing or unreadable
/// objects exactly as `ont get` does.
pub fn action_options_sql(
    ctx: &Context,
    req: &ActionOptionsRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    action_options_sql_inner(ctx, req, dir)
        .map_err(|f| crate::usage::attach_command_hint(crate::usage::Command::ActionOptions, f))
}

fn action_options_sql_inner(
    ctx: &Context,
    req: &ActionOptionsRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    let store = crate::sql::open_read_only(dir)?;
    let set = store.schema_set().clone();
    let obj_schema = set.schema_of(&req.id.object_type).cloned();
    if let Some(schema) = &obj_schema
        && role_checked(schema)
    {
        if let Some(role) = ctx.role.as_deref()
            && !valid_actor_field(role)
        {
            return Err(invalid_actor_field("/role").into());
        }
        if let Some(server) = ctx.server_role.as_ref().map(Option::as_deref)
            && server != ctx.role.as_deref()
        {
            return Err(crate::principal::role_not_admitted("not_server_role").into());
        }
    }
    let schema_refs: Vec<&Schema> = obj_schema.iter().collect();
    let principal = crate::sql::read_principal(ctx, dir, &set, &schema_refs)?;
    let opened = crate::sql::check_readable_for_options(ctx, &store, &req.id, &principal)?;
    let Some(schema) = obj_schema else {
        return Err(Refusal::new(ont_core::Error::Unavailable.code()).into());
    };
    if let Some(name) = &req.action_type
        && !schema.action_types.contains_key(name)
    {
        return Err(Refusal::input(
            "unknown_action",
            "/action_type",
            "an installed action type; use action list",
        )
        .into());
    }
    let identity = ctx.identity()?;
    check_actor_bounds(ctx, &None, &None)?;
    let roles_path = dir.join(crate::principal::ROLES_FILE);
    let roles = RoleResolver::new(&roles_path, &identity.principal, ctx.role.as_deref())
        .with_server_role(ctx.server_role.as_ref().map(Option::as_deref));
    let mut source = match opened {
        Some((domain, snap)) => crate::sql::SqlActionRead::new_with_snapshot(&store, domain, snap),
        None => crate::sql::SqlActionRead::new(&store),
    };
    action_options_bound(
        ctx,
        req,
        &identity,
        &set,
        &schema,
        &principal,
        &roles,
        &mut source,
    )
}

#[allow(clippy::too_many_arguments)]
fn action_options_bound(
    ctx: &Context,
    req: &ActionOptionsRequest,
    identity: &EngineIdentity,
    set: &SchemaSet,
    schema: &Schema,
    principal: &Principal,
    roles: &RoleResolver<'_>,
    source: &mut dyn ActionSource,
) -> Result<Answer, Failure> {
    let actor = actor_json(ctx, identity, &None, &None);
    let id_value = serde_json::to_value(&req.id)
        .map_err(|_| Failure::Internal(internal!("id_serialize_failed")))?;
    let mut ready = Vec::new();
    let mut blocked = Vec::new();
    let mut ambiguous = Vec::new();
    let mut cached_log_len: Option<usize> = None;

    let action_names: Vec<&String> = match &req.action_type {
        Some(name) => schema
            .action_types
            .get_key_value(name)
            .map(|(k, _)| k)
            .into_iter()
            .collect(),
        None => schema.action_types.keys().collect(),
    };

    for name in action_names {
        let Some(at) = schema.action_types.get(name) else {
            continue;
        };
        let action_principal = match admit_action(set, schema, name, roles) {
            Ok(p) => p,
            Err(Failure::Refused(r)) if matches!(r.code, "not_granted" | "action_forbidden") => {
                // Without action_type, omit ungranted actions (matching action list).
                // When the caller explicitly names action_type, report why it is blocked.
                if req.action_type.is_some() {
                    blocked.push(blocked_refusal(name, &r));
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        let admitting: Vec<String> = at
            .parameters
            .iter()
            .filter(|(_, p)| {
                p.required
                    && matches!(&p.ty, PropertyType::Ref(r) if schema.reference_admits(&r.target, &req.id.object_type))
            })
            .map(|(pname, _)| pname.clone())
            .collect();
        if admitting.is_empty() {
            if req.action_type.is_some() {
                let optional: Vec<&str> = at
                    .parameters
                    .iter()
                    .filter(|(_, p)| {
                        !p.required
                            && matches!(&p.ty, PropertyType::Ref(r) if schema.reference_admits(&r.target, &req.id.object_type))
                    })
                    .map(|(pname, _)| pname.as_str())
                    .collect();
                let message = if optional.is_empty() {
                    format!(
                        "Action '{name}' has no required reference parameter admitting '{}'.",
                        req.id.object_type
                    )
                } else {
                    format!(
                        "Action '{name}' has no required reference parameter admitting '{}'; optional: {}.",
                        req.id.object_type,
                        optional.join(", ")
                    )
                };
                blocked.push(blocked_entry(name, "invalid_parameter", message));
            }
            continue;
        }
        if admitting.len() > 1 {
            ambiguous.push(json!({"action_type": name, "parameters": admitting}));
            continue;
        }
        let p = &admitting[0];
        let missing: Vec<Value> = at
            .parameters
            .iter()
            .filter(|(pname, def)| def.required && *pname != p)
            .map(|(pname, def)| json!({"name": pname, "type": def.ty}))
            .collect();

        if let Err(Failure::Refused(r)) =
            check_create_keys(schema, at, name).and_then(|()| check_rule_targets(schema, at, name))
        {
            blocked.push(blocked_refusal(name, &r));
            continue;
        }

        let mut params = BTreeMap::new();
        params.insert(p.clone(), id_value.clone());
        let params_value =
            Value::Object(params.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
        if missing.is_empty()
            && let Err(Failure::Refused(r)) = check_parameters_size(&params_value)
                .and_then(|()| validate_parameters(schema, at, &params_value).map(|_| ()))
        {
            blocked.push(blocked_refusal(name, &r));
            continue;
        }

        let judgeable: Vec<Criterion> = at
            .submission_criteria
            .iter()
            .filter(|c| criterion_uses_only_param(c, p))
            .cloned()
            .collect();
        let mut undecided: Vec<String> = at
            .submission_criteria
            .iter()
            .filter(|c| !criterion_uses_only_param(c, p))
            .map(|c| c.code.clone())
            .collect();

        let mut snap_at = at.clone();
        snap_at.submission_criteria = judgeable.clone();
        let snap = match load_snapshot(
            ctx,
            set,
            schema,
            &action_principal,
            &snap_at,
            &params,
            &None,
            &mut *source,
        ) {
            Ok(snap) => snap,
            Err(Failure::Refused(r)) => {
                blocked.push(blocked_refusal(name, &r));
                continue;
            }
            Err(e) => return Err(e),
        };

        let references =
            match check_reference_inputs(&action_principal, &snap, at, &params, ctx.now) {
                Ok(refs) => refs,
                Err(Failure::Refused(r)) => {
                    blocked.push(blocked_refusal(name, &r));
                    continue;
                }
                Err(e) => return Err(e),
            };

        let mut first_blocked: Option<(String, String)> = None;
        let mut crit_refused: Option<Value> = None;
        let mut stale_ref = references.stale;
        let mut calls = FunctionCalls::default();

        for crit in &judgeable {
            let mut one_at = at.clone();
            one_at.submission_criteria = vec![crit.clone()];
            match eval_criteria(
                &action_principal,
                set,
                schema,
                &snap,
                &one_at,
                &params,
                &actor,
                ctx.now,
                Some(FnRun {
                    source: &mut *source,
                    calls: &mut calls,
                    grants: action_principal.view(),
                }),
            ) {
                Ok((results, _, failed)) => {
                    if results
                        .first()
                        .is_some_and(|r| r["precondition"] == "rule_value_stale")
                    {
                        stale_ref = true;
                    } else if !failed.is_empty() && first_blocked.is_none() {
                        first_blocked = Some((crit.code.clone(), crit.message.clone()));
                    }
                }
                Err(Failure::Refused(r)) if r.code == "rule_value_stale" => {
                    stale_ref = true;
                }
                Err(Failure::Refused(r)) => {
                    crit_refused = Some(blocked_refusal(name, &r));
                    break;
                }
                Err(Failure::Internal(ref i)) if i.code != "store_failure" => {
                    undecided.push(crit.code.clone());
                }
                Err(e) => return Err(e),
            }
        }

        if let Some(entry) = crit_refused {
            blocked.push(entry);
            continue;
        }
        if stale_ref {
            blocked.push(blocked_entry(name, "rule_value_stale", "rule_value_stale"));
            continue;
        }
        if let Some((code, message)) = first_blocked {
            blocked.push(blocked_entry(name, &code, message));
            continue;
        }

        // Run the shared planner even when missing or undecided is non-empty
        // (`partial = true`): every refusal that `{p: id}` and the action
        // alone already cause belongs in `blocked` (`specs/ont/action-sql.md` R31).
        let partial = !missing.is_empty() || !undecided.is_empty();
        let needs_action_id = !partial
            || at.rules.iter().any(|r| {
                [
                    r.create_object.as_deref(),
                    r.create_or_modify_object.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(|t| {
                    schema
                        .object_types
                        .get(t)
                        .and_then(|ty| ty.primary_key.from.as_deref())
                        == Some("$action_id")
                })
            });
        let check_rest = || -> Result<(), Failure> {
            let action_id = if needs_action_id {
                let log_len = match cached_log_len {
                    Some(n) => n,
                    None => {
                        let n = source.action_count()?;
                        cached_log_len = Some(n);
                        n
                    }
                };
                let params_canon = canonical(&params_value);
                let basis_json = Value::Array(references.basis.values().cloned().collect());
                allocate_action_id(ctx.now, name, &params_canon, &basis_json, log_len, &None)
            } else {
                String::new()
            };
            let mut planner = Planner {
                action_name: name.clone(),
                principal: &action_principal,
                schema,
                set,
                snap,
                params: &params,
                actor: &actor,
                actor_values: BTreeMap::new(),
                action_id,
                now: ctx.now,
                basis: BTreeMap::new(),
                edit_index: 0,
                planned: Vec::new(),
                overlay: BTreeMap::new(),
            };
            augment_planner(&mut planner, at, ctx.snapshot_max_heads, &mut *source)?;
            planner.plan_with_mode(
                at,
                Some(FnRun {
                    source: &mut *source,
                    calls: &mut calls,
                    grants: action_principal.view(),
                }),
                partial,
            )?;
            if !partial {
                check_planned(set, &planner)?;
            }
            Ok(())
        };
        match check_rest() {
            Ok(()) => {}
            Err(Failure::Refused(r)) => {
                blocked.push(blocked_refusal(name, &r));
                continue;
            }
            Err(e) => return Err(e),
        }

        ready.push(json!({
            "action_type": name,
            "parameter": p,
            "missing": missing,
            "undecided": undecided,
        }));
    }

    let pins = pins_for(set, &schema.domain);
    let revision = principal.revision()?;
    let mut result = json!({
        "id": req.id,
        "ready": ready,
        "blocked": blocked,
        "ambiguous": ambiguous,
    });
    if req.action_type.is_none() {
        let mut omitted = 0usize;
        while crate::cli::enveloped_bytes(&pins, revision, result.clone(), ctx.now)
            > MAX_OPTIONS_BYTES
        {
            let popped = if result["ambiguous"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
            {
                result["ambiguous"].as_array_mut().and_then(Vec::pop)
            } else if result["blocked"].as_array().is_some_and(|a| !a.is_empty()) {
                result["blocked"].as_array_mut().and_then(Vec::pop)
            } else if result["ready"].as_array().is_some_and(|a| !a.is_empty()) {
                result["ready"].as_array_mut().and_then(Vec::pop)
            } else {
                None
            };
            if popped.is_none() {
                break;
            }
            omitted += 1;
            result["truncated"] = json!(true);
            result["omitted"] = json!(omitted);
            result["hint"] = json!(
                "Answer exceeded 6000 bytes; ask for one action with \"action_type\" in the request."
            );
        }
    }
    Ok(Answer::Enveloped {
        pins,
        revision,
        result,
    })
}

// Installed schemas remain readable even if a newer admission rule rejects
// their key declarations. Refuse only the affected action, after authorization.
pub(crate) fn check_create_keys(
    schema: &Schema,
    at: &ActionType,
    name: &str,
) -> Result<(), Failure> {
    for rule in &at.rules {
        let Some(target) = rule
            .create_object
            .as_ref()
            .or(rule.create_or_modify_object.as_ref())
        else {
            continue;
        };
        if let Some(pointer) = schema
            .object_types
            .get(target)
            .and_then(|ty| ty.primary_key.from.as_deref())
            .filter(|p| p.starts_with('/'))
            && at.create_key_parameter(target, pointer).is_none()
        {
            return Err(Refusal::new("ambiguous_create_key")
                .with(
                    "pointer",
                    json!(format!(
                        "/action_types/{}",
                        name.replace('~', "~0").replace('/', "~1")
                    )),
                )
                .into());
        }
    }
    Ok(())
}

// An installed schema may keep a rule whose target parameter it does not
// determine (`specs/ont/action.md` R110); refuse only the affected action,
// after authorization and before anything is read or written.
pub(crate) fn check_rule_targets(
    schema: &Schema,
    at: &ActionType,
    name: &str,
) -> Result<(), Failure> {
    for (i, rule) in at.rules.iter().enumerate() {
        if let Some(t) = rule.targeted_type(schema)
            && at.rule_target_parameter(rule, t).is_err()
        {
            return Err(ambiguous_rule_target(name, i));
        }
    }
    Ok(())
}
fn ambiguous_rule_target(name: &str, rule: usize) -> Failure {
    Refusal::new("ambiguous_rule_target")
        .with(
            "pointer",
            json!(format!(
                "/action_types/{}/rules/{rule}",
                name.replace('~', "~0").replace('/', "~1")
            )),
        )
        .into()
}

/// The grant check of an action found in the domain of `schema`
/// (`specs/ont/action.md` R112 to R114): the role is resolved, the
/// principal bound with the grants that apply to it, and the action must be
/// listed by one of them in that domain; else `not_granted` in a
/// role-checked domain and `action_forbidden` in any other.
pub(crate) fn admit_action(
    set: &SchemaSet,
    schema: &Schema,
    name: &str,
    roles: &RoleResolver<'_>,
) -> Result<Principal, Failure> {
    let role = roles.resolve(schema)?;
    let principal = Principal::bind_role(set, role)?;
    if !principal.view().action_types(&schema.domain).contains(name) {
        if role_checked(schema) {
            let roles = holding_roles(schema, |g| g.actions.iter().any(|a| a == name));
            return Err(not_granted(&roles).into());
        }
        return Err(Refusal::new("action_forbidden").into());
    }
    // Every function the action type names is granted too (`specs/ont/fn.md` R38).
    if role_checked(schema)
        && let Some(at) = schema.action_types.get(name)
    {
        let granted = principal.view().functions(&schema.domain);
        if let Some(function) = at
            .function_names()
            .into_iter()
            .find(|f| !granted.contains(*f))
        {
            let roles = holding_roles(schema, |g| g.functions.iter().any(|f| f == function));
            return Err(not_granted(&roles).with("function", json!(function)).into());
        }
    }
    Ok(principal)
}

pub fn validate_action(ctx: &Context, req: &ValidateActionRequest) -> Result<Answer, Failure> {
    validate_action_sql(ctx, req, &ctx.store)
}

/// The validation from the resolution of the action type on, over `source`,
/// with the roles file beside `roles_store` (`principal::roles_path`);
/// `calls` holds the action's function runs (`specs/ont/action-sql.md` R26).
fn validate_with(
    ctx: &Context,
    req: &ValidateActionRequest,
    identity: &EngineIdentity,
    set: &SchemaSet,
    roles_store: &Path,
    source: &mut dyn ActionSource,
    calls: &mut FunctionCalls,
) -> Result<Answer, Failure> {
    let (schema, at) = resolve_action_type(set, &req.action_type, req.domain.as_deref())?;
    let (schema, at) = (schema.clone(), at.clone());
    // In a role-checked domain the claimed members are bounded before the
    // role is resolved; elsewhere the order of the base stays.
    let checked = role_checked(&schema);
    if checked {
        check_actor_bounds(ctx, &req.agent, &req.session)?;
    }
    let roles = RoleResolver::new(roles_store, &identity.principal, ctx.role.as_deref())
        .with_server_role(ctx.server_role.as_ref().map(Option::as_deref));
    let principal = admit_action(set, &schema, &req.action_type, &roles)?;
    refuse_function_values(source.runs_functions(), &at)?;
    if !checked {
        check_actor_bounds(ctx, &req.agent, &req.session)?;
    }
    check_parameters_size(&req.parameters)?;
    if let Some(r) = &req.request_id
        && !valid_request_id(r)
    {
        return Err(Refusal::input(
            "invalid_request",
            "/request_id",
            "1 to 64 ASCII characters: letters, digits, '.', '_', '-'",
        )
        .into());
    }
    check_create_keys(&schema, &at, &req.action_type)?;
    check_rule_targets(&schema, &at, &req.action_type)?;
    let params = validate_parameters(&schema, &at, &req.parameters)?;
    let params_canon = canonical(&Value::Object(
        params.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
    ));
    let actor = actor_json(ctx, identity, &req.agent, &req.session);
    let snap = load_snapshot(
        ctx,
        set,
        &schema,
        &principal,
        &at,
        &params,
        &req.expected,
        &mut *source,
    )?;
    let references = check_reference_inputs(&principal, &snap, &at, &params, ctx.now)?;
    let (criteria, basis_map, failed) = eval_criteria(
        &principal,
        set,
        &schema,
        &snap,
        &at,
        &params,
        &actor,
        ctx.now,
        Some(FnRun {
            source: &mut *source,
            calls: &mut *calls,
            grants: principal.view(),
        }),
    )?;
    let stale = references.stale
        || criteria
            .iter()
            .any(|c| c["precondition"] == "rule_value_stale");
    let expected_basis = match check_expected(&snap, &req.expected, &principal, ctx.now) {
        // Apply gives stale values precedence over expected-revision refusals.
        // Retain the usual valid:false preview when expected itself passes.
        Err(Failure::Refused(_)) if stale => return Err(Refusal::new("rule_value_stale").into()),
        result => result?,
    };
    let mut basis: Vec<Value> = references.basis.values().cloned().collect();
    for b in basis_map.values() {
        if !basis.contains(b) {
            basis.push(b.clone());
        }
    }
    for b in expected_basis {
        if !basis.contains(&b) {
            basis.push(b);
        }
    }
    let valid = failed.is_empty() && !stale;
    let mut edits = Vec::new();
    if valid {
        let basis_json = Value::Array(basis.clone());
        let request_action_id = req.request_id.as_ref().map(|r| {
            derive_request_action_id(
                &effective_client(ctx),
                effective_agent(ctx, &req.agent).as_deref(),
                r,
            )
        });
        let action_id = match request_action_id {
            Some(id) => id,
            None => {
                let log_len = source.action_count()?;
                allocate_action_id(
                    ctx.now,
                    &req.action_type,
                    &params_canon,
                    &basis_json,
                    log_len,
                    &None,
                )
            }
        };
        let mut planner = Planner {
            action_name: req.action_type.clone(),
            principal: &principal,
            schema: &schema,
            set,
            snap: snap.clone(),
            params: &params,
            actor: &actor,
            actor_values: BTreeMap::new(),
            action_id,
            now: ctx.now,
            basis: BTreeMap::new(),
            edit_index: 0,
            planned: Vec::new(),
            overlay: BTreeMap::new(),
        };
        augment_planner(&mut planner, &at, ctx.snapshot_max_heads, &mut *source)?;
        edits = planner.plan_with(
            &at,
            Some(FnRun {
                source: &mut *source,
                calls: &mut *calls,
                grants: principal.view(),
            }),
        )?;
        check_planned(set, &planner)?;
        // R120: the edit of a rule that sets `$actor.role` shows the value;
        // the apply answer's and the log's edits keep their form.
        for (i, values) in &planner.actor_values {
            if let Some(edit) = edits.get_mut(*i) {
                edit["values"] = Value::Object(values.clone());
            }
        }
        for b in planner.basis.values() {
            if !basis.contains(b) {
                basis.push(b.clone());
            }
        }
    }
    let mut result = json!({"valid":valid,"criteria":criteria,"basis":basis,"edits":edits,"action_type":req.action_type});
    if uses_now(&at) {
        result["application_time"] = json!("set_at_application");
    }
    if stale {
        result["preconditions"] = json!([{"code":"rule_value_stale","passed":false}]);
    }
    if !calls.entries().is_empty() {
        result["functions"] = json!(calls.entries());
    }
    Ok(Answer::Enveloped {
        pins: pins_for(set, &schema.domain),
        revision: principal.revision()?,
        result,
    })
}

pub(crate) enum ApplyOutcome {
    Applied { action_id: String, edits: Value },
    Already { action_id: String, edits: Value },
}

/// Fixed recovery text keyed only by criterion codes, never request values or
/// interpolated criterion messages. Unknown domain criteria use a generic repair.
fn submission_hint(codes: &[String]) -> String {
    let mut hints = Vec::new();
    for code in codes {
        let hint = match code.as_str() {
            "decision_already_current" => {
                "a current decision already owns the topic and supersede_decision takes its Id"
            }
            "duplicate_active_hold" => {
                "an active hold already covers the effect and lift_hold takes its Id once its condition is satisfied"
            }
            "older_measurement" => {
                "a later observation already exists and record_measurement needs the latest observation time, with equal-time correction allowed"
            }
            "task_not_current" => "the task must be current; run ont index --source task_states",
            "hold_not_active" => "lift_hold requires an active hold",
            _ => "satisfy the failed criteria listed in failures before retrying",
        };
        if !hints.contains(&hint) {
            hints.push(hint);
        }
    }
    format!("Resolve the submission criteria: {}.", hints.join("; "))
}

/// Refusal codes of the store or of a failure, never recorded in
/// `refusals.jsonl`; `unknown_action`, `unknown_domain`, `action_ambiguous`
/// and `invalid_request` arise before the action type is known except
/// `invalid_request` at `/parameters`.
fn records_refusal(code: &str) -> bool {
    !code.starts_with("store_")
        && !matches!(
            code,
            "unknown_action"
                | "unknown_domain"
                | "action_ambiguous"
                | "projection_stale"
                | "action_domain_mismatch"
                | "action_schema_mismatch"
                | "duplicate_action_id"
                | "schema_pin_mismatch"
                | "authority_failure"
        )
}

/// Apply one action on the SQL store directory `ctx.store`.
pub fn apply_action(ctx: &Context, req: &ApplyActionRequest) -> Result<Answer, Failure> {
    apply_action_sql(ctx, req, &ctx.store)
}

/// The body of an apply inside its one transaction (`specs/ont/action.md`
/// R4): role and grant check against the transaction's set, the replay, the
/// snapshot, the criteria, the plan, the appends and the log row; `calls`
/// holds the action's function runs, which read the state before its
/// appends (`specs/ont/action-sql.md` R22).
pub(crate) fn apply_in_tx(
    ctx: &Context,
    req: &ApplyActionRequest,
    roles: &RoleResolver<'_>,
    params_canon: &Value,
    actor: &Value,
    tx: &mut dyn ActionTx,
    calls: &mut FunctionCalls,
) -> Result<ApplyOutcome, Failure> {
    let tx_set = tx.schema_set().clone();
    let (tschema, tat) = resolve_action_type(&tx_set, &req.action_type, req.domain.as_deref())?;
    let (tschema, tat) = (tschema.clone(), tat.clone());
    tx.admit_domain(&tschema.domain)?;
    let tprincipal = admit_action(&tx_set, &tschema, &req.action_type, roles)?;
    refuse_function_values(tx.runs_functions(), &tat)?;
    check_create_keys(&tschema, &tat, &req.action_type)?;
    check_rule_targets(&tschema, &tat, &req.action_type)?;
    let tparams = validate_parameters(&tschema, &tat, &req.parameters)?;
    // Idempotent retry inside the transaction.
    if let Some(rid) = &req.request_id {
        let derived = derive_request_action_id(
            &effective_client(ctx),
            effective_agent(ctx, &req.agent).as_deref(),
            rid,
        );
        if let Some(entry) = tx.find_action(&derived)? {
            if entry.action_type == req.action_type
                && entry.domain == tschema.domain
                && canonical(&entry.parameters) == *params_canon
            {
                return Ok(ApplyOutcome::Already {
                    action_id: derived,
                    edits: entry.edits.clone(),
                });
            }
            return Err(Refusal::new("request_id_reused").into());
        }
    }
    let snap = load_snapshot(
        ctx,
        &tx_set,
        &tschema,
        &tprincipal,
        &tat,
        &tparams,
        &req.expected,
        &mut *tx,
    )?;
    let references = check_reference_inputs(&tprincipal, &snap, &tat, &tparams, ctx.now)?;
    let (criteria, basis_map, failed) = eval_criteria(
        &tprincipal,
        &tx_set,
        &tschema,
        &snap,
        &tat,
        &tparams,
        actor,
        ctx.now,
        Some(FnRun {
            source: &mut *tx,
            calls: &mut *calls,
            grants: tprincipal.view(),
        }),
    )?;
    if references.stale
        || criteria
            .iter()
            .any(|c| c["precondition"] == "rule_value_stale")
    {
        return Err(Refusal::new("rule_value_stale").into());
    }
    let expected_basis = check_expected(&snap, &req.expected, &tprincipal, ctx.now)?;
    if !failed.is_empty() {
        let codes: Vec<String> = failed.iter().map(|c| c.code.clone()).collect();
        let failures: Vec<Value> = failed
            .iter()
            .map(|c| json!({"code":c.code,"message":c.message}))
            .collect();
        let message = failed
            .first()
            .map(|c| c.message.clone())
            .unwrap_or_default();
        return Err(Refusal::new("submission_criteria")
            .with("hint", json!(submission_hint(&codes)))
            .with("failed", json!(codes))
            .with("failures", json!(failures))
            .with("message", json!(message))
            .into());
    }
    let mut basis: Vec<Value> = references.basis.values().cloned().collect();
    for b in basis_map.values() {
        if !basis.contains(b) {
            basis.push(b.clone());
        }
    }
    for b in expected_basis {
        if !basis.contains(&b) {
            basis.push(b);
        }
    }
    let basis_json = Value::Array(basis.clone());
    let request_action_id = req.request_id.as_ref().map(|r| {
        derive_request_action_id(
            &effective_client(ctx),
            effective_agent(ctx, &req.agent).as_deref(),
            r,
        )
    });
    let action_id = match request_action_id {
        Some(id) => id,
        None => {
            let log_len = tx.action_count()?;
            allocate_action_id(
                ctx.now,
                &req.action_type,
                params_canon,
                &basis_json,
                log_len,
                &None,
            )
        }
    };
    let mut planner = Planner {
        action_name: req.action_type.clone(),
        principal: &tprincipal,
        schema: &tschema,
        set: &tx_set,
        snap: snap.clone(),
        params: &tparams,
        actor,
        actor_values: BTreeMap::new(),
        action_id: action_id.clone(),
        now: ctx.now,
        basis: BTreeMap::new(),
        edit_index: 0,
        planned: Vec::new(),
        overlay: BTreeMap::new(),
    };
    augment_planner(&mut planner, &tat, ctx.snapshot_max_heads, &mut *tx)?;
    let edits = planner.plan_with(
        &tat,
        Some(FnRun {
            source: &mut *tx,
            calls: &mut *calls,
            grants: tprincipal.view(),
        }),
    )?;
    check_planned(&tx_set, &planner)?;
    for b in planner.basis.values() {
        if !basis.contains(b) {
            basis.push(b.clone());
        }
    }
    let basis_json = Value::Array(basis);
    let edits_json = Value::Array(edits.clone());
    let pin_version = tx_set.pin(&tschema.domain).map(|p| p.version).unwrap_or(0);
    let record = json!({"action_id":action_id,"action_type":req.action_type,"domain":tschema.domain,"schema_domain":tschema.domain,"schema_version":pin_version,"actor":actor,"submitted_at":ctx.now,"parameters":params_canon,"basis":basis_json,"edits":edits_json,"outcome":"applied"});
    let artifact = sha256_hex(canonical_string(&record).as_bytes());
    let planned = planner.planned.clone();
    for (i, p) in planned.iter().enumerate() {
        let obs = Observation {
            revision: p.revision.clone(),
            source_revision: action_id.clone(),
            observed_at: ctx.now,
            fresh_until: FRESH_UNTIL_MAX,
            change: p.change.clone(),
            supersedes: p.supersedes.clone(),
            coverage: Coverage::Complete,
            fields: p.fields.clone(),
            lineage: Lineage {
                artifact_sha256: artifact.clone(),
                pointer: format!("/edits/{i}"),
            },
        };
        tx.append(&Append {
            id: p.id.clone(),
            scope: p.scope.clone(),
            observation: obs,
        })?;
    }
    let entry = ActionLogEntry {
        action_id: action_id.clone(),
        action_type: req.action_type.clone(),
        domain: tschema.domain.clone(),
        schema_domain: tschema.domain.clone(),
        schema_version: pin_version,
        actor: actor.clone(),
        submitted_at: ctx.now,
        parameters: params_canon.clone(),
        basis: basis_json,
        edits: edits_json,
        outcome: "applied".to_string(),
    };
    tx.set_functions(calls.entries().to_vec());
    tx.log_action(&entry)?;
    Ok(ApplyOutcome::Applied {
        action_id,
        edits: entry.edits.clone(),
    })
}

/// `action validate` on the SQL store core under `dir`
/// (`specs/ont/action-sql.md` R1 to R3, R17 to R19): the present core's
/// validation over one snapshot a domain file, the roles file
/// `DIR/roles.json`; a refusal an apply records is a refused row.
pub fn validate_action_sql(
    ctx: &Context,
    req: &ValidateActionRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    // Read once, before any refusal: the one identity this call uses.
    let identity = ctx.identity()?;
    let store = crate::sql::open_read_only(dir)?;
    if !ctx.read_only && store.check_not_frozen().is_ok() {
        crate::sql::import_busy_read_only(&store);
    }
    let set = store.schema_set().clone();
    let mut calls = FunctionCalls::default();
    let result = {
        let mut source = crate::sql::SqlActionRead::new(&store);
        validate_with(
            ctx,
            req,
            &identity,
            &set,
            &dir.join("roles.json"),
            &mut source,
            &mut calls,
        )
    };
    // A request that fails a check an apply makes before its open is
    // recorded nowhere, whatever it answers (R17).
    let checked = req.request_id.as_deref().is_none_or(valid_request_id)
        && check_actor_bounds(ctx, &req.agent, &req.session).is_ok()
        && check_parameters_size(&req.parameters).is_ok();
    if let Err(Failure::Refused(refusal)) = &result
        && checked
        && !ctx.read_only
        && let Ok((schema, _)) = resolve_action_type(&set, &req.action_type, req.domain.as_deref())
    {
        let call = RefusedCall {
            domain: schema.domain.clone(),
            action_type: req.action_type.clone(),
            actor: actor_json(ctx, &identity, &req.agent, &req.session),
            parameters: canonical(&req.parameters),
            basis: refused_basis(json!({"op":"validate_action"}), refusal),
            request_id: req.request_id.clone(),
            functions: calls.entries().to_vec(),
        };
        if refusal.code == "store_busy" {
            append_busy_line(ctx, &store, &call, "store_busy", None);
        } else if records_refusal(refusal.code) {
            write_refused_read_only(ctx, &store, &call, refusal);
        }
    }
    result.map_err(|f| crate::usage::attach_command_hint(crate::usage::Command::ActionValidate, f))
}

/// Embed `field` and `parameter` (when present as strings on `refusal`) into
/// the JSON `basis` column of a refused `action_log` row without changing the
/// store format (`specs/ont/action-sql.md` R10, R17, R18).
fn refused_basis(base: Value, refusal: &Refusal) -> Value {
    let field = refusal.extra.get("field").and_then(Value::as_str);
    let parameter = refusal.extra.get("parameter").and_then(Value::as_str);
    if field.is_none() && parameter.is_none() {
        return base;
    }
    let mut map = match base {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    if let Some(f) = field {
        map.insert("field".into(), json!(f));
    }
    if let Some(p) = parameter {
        map.insert("parameter".into(), json!(p));
    }
    Value::Object(map)
}

/// What a refused row of the second core holds but its code and `failed`
/// (`specs/ont/action-sql.md` R10, R17, R18).
struct RefusedCall {
    domain: String,
    action_type: String,
    actor: Value,
    /// The request's parameters, canonical.
    parameters: Value,
    basis: Value,
    request_id: Option<String>,
    /// The entries of the function runs answered before the refusal
    /// (`specs/ont/action-sql.md` R25); busy lines hold none.
    functions: Vec<Value>,
}
impl RefusedCall {
    fn row(&self, now: u64, code: &str, failed: Option<Value>) -> ont_sql::ActionRow {
        ont_sql::ActionRow {
            action_id: None,
            action_type: self.action_type.clone(),
            actor: self.actor.clone(),
            submitted_at: now,
            parameters: self.parameters.clone(),
            basis: self.basis.clone(),
            edits: Vec::new(),
            outcome: "refused".to_string(),
            code: Some(code.to_string()),
            failed,
            request_id: self.request_id.clone(),
            elapsed_ms: None,
            functions: self.functions.clone(),
        }
    }
    /// The line of `busy.jsonl` that stands for the row (R18): canonical
    /// JSON of its members.
    fn busy_line(&self, now: u64, code: &str, failed: Option<Value>) -> String {
        let mut m = Map::new();
        m.insert("action_type".into(), json!(self.action_type));
        m.insert("actor".into(), self.actor.clone());
        m.insert("basis".into(), self.basis.clone());
        m.insert("code".into(), json!(code));
        m.insert("domain".into(), json!(self.domain));
        if let Some(failed) = failed {
            m.insert("failed".into(), failed);
        }
        m.insert("parameters".into(), self.parameters.clone());
        if let Some(r) = &self.request_id {
            m.insert("request_id".into(), json!(r));
        }
        m.insert("submitted_at".into(), json!(now));
        canonical_string(&Value::Object(m))
    }
}

/// `failed` of a refused row: the failed codes of `submission_criteria` only.
fn refused_failed(refusal: &Refusal) -> Option<Value> {
    if refusal.code == "submission_criteria" {
        refusal.extra.get("failed").cloned()
    } else {
        None
    }
}

/// One line in `busy.jsonl` beside the domain files (R18); none in a read
/// only call. The answer never depends on it.
fn append_busy_line(
    ctx: &Context,
    store: &crate::backend::Store,
    call: &RefusedCall,
    code: &str,
    failed: Option<Value>,
) {
    if !ctx.read_only {
        crate::log::append_busy(store.dir(), &call.busy_line(ctx.now, code, failed));
    }
}

/// The refused row of `refusal` in its own transaction after the call's
/// (R10, R17); a write refused `store_busy` is a line of `busy.jsonl`
/// (R18). The answer is the same whether or not either is written.
fn write_refused(
    ctx: &Context,
    store: &mut crate::backend::Store,
    call: &RefusedCall,
    refusal: &Refusal,
) {
    let failed = refused_failed(refusal);
    let row = call.row(ctx.now, refusal.code, failed.clone());
    if let Err(e) = store.write(&call.domain, |w| w.log_action(&row).map(|_| ()))
        && e.code == "store_busy"
    {
        append_busy_line(ctx, store, call, refusal.code, failed);
    }
}

/// The refused row of `action validate` (R17, R28): opens only the target
/// domain file read-write for the append, skipping silently on EROFS/EACCES
/// while still falling back to `busy.jsonl` on `store_busy`.
fn write_refused_read_only(
    ctx: &Context,
    store: &crate::backend::Store,
    call: &RefusedCall,
    refusal: &Refusal,
) {
    let failed = refused_failed(refusal);
    let row = call.row(ctx.now, refusal.code, failed.clone());
    if let Err(e) = store.write_domain(&call.domain, |w| w.log_action(&row).map(|_| ()))
        && e.code == "store_busy"
    {
        append_busy_line(ctx, store, call, refusal.code, failed);
    }
}

/// `action apply` on the second store core with `--sql-store DIR`
/// (`specs/ont/action-sql.md` R1, R2, R4 to R10, R18, R19): the present
/// core's apply in one IMMEDIATE transaction on the file of the action
/// type's domain; a refusal the present core records in `refusals.jsonl` is
/// a `refused` row of that file, written in a second transaction after the
/// first rolled back.
pub fn apply_action_sql(
    ctx: &Context,
    req: &ApplyActionRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    apply_action_sql_inner(ctx, req, dir)
        .map_err(|f| crate::usage::attach_command_hint(crate::usage::Command::ActionApply, f))
}

fn apply_action_sql_inner(
    ctx: &Context,
    req: &ApplyActionRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    // Read once, before any refusal: the one identity this call uses.
    let identity = ctx.identity()?;
    crate::refuse_read_only(ctx)?;
    if let Some(r) = &req.request_id
        && !valid_request_id(r)
    {
        return Err(Refusal::input(
            "invalid_request",
            "/request_id",
            "1 to 64 ASCII characters: letters, digits, '.', '_', '-'",
        )
        .into());
    }
    check_actor_bounds(ctx, &req.agent, &req.session)?;
    check_parameters_size(&req.parameters)?;
    let mut store = crate::sql::open(dir)?;
    store.check_not_frozen()?;
    if !ctx.read_only {
        crate::sql::import_busy(&mut store);
    }
    let mut found: Option<String> = None;
    let mut calls = FunctionCalls::default();
    let result = apply_found_sql(ctx, &identity, req, dir, &mut store, &mut found, &mut calls);
    if let (Err(Failure::Refused(refusal)), Some(domain)) = (&result, &found) {
        let call = RefusedCall {
            domain: domain.clone(),
            action_type: req.action_type.clone(),
            actor: actor_json(ctx, &identity, &req.agent, &req.session),
            parameters: canonical(&req.parameters),
            basis: refused_basis(json!([]), refusal),
            request_id: req.request_id.clone(),
            functions: calls.entries().to_vec(),
        };
        if refusal.code == "store_busy" {
            append_busy_line(ctx, &store, &call, "store_busy", None);
        } else if records_refusal(refusal.code) {
            // The answer is the same whether or not the row is written (R10).
            write_refused(ctx, &mut store, &call, refusal);
        }
    }
    result
}

/// The apply on the second core after its open: as `apply_found`, with the
/// transaction on the domain file of the action type (`specs/ont/action-sql.md`
/// R4); `found` is the domain a refused row goes to and `calls` the
/// action's function runs, whose entries it holds (R25).
fn apply_found_sql(
    ctx: &Context,
    identity: &EngineIdentity,
    req: &ApplyActionRequest,
    dir: &Path,
    store: &mut crate::backend::Store,
    found: &mut Option<String>,
    calls: &mut FunctionCalls,
) -> Result<Answer, Failure> {
    let started = std::time::Instant::now();
    let set = store.schema_set().clone();
    let (schema, at) = resolve_action_type(&set, &req.action_type, req.domain.as_deref())?;
    let (schema, at) = (schema.clone(), at.clone());
    *found = Some(schema.domain.clone());
    // The roles file is DIR/roles.json (`principal::roles_path` of a path in DIR).
    let roles_file = dir.join("roles.json");
    let roles = RoleResolver::new(&roles_file, &identity.principal, ctx.role.as_deref())
        .with_server_role(ctx.server_role.as_ref().map(Option::as_deref));
    let principal = admit_action(&set, &schema, &req.action_type, &roles)?;
    let revision = principal.revision()?;
    check_create_keys(&schema, &at, &req.action_type)?;
    check_rule_targets(&schema, &at, &req.action_type)?;
    let params = validate_parameters(&schema, &at, &req.parameters)?;
    let params_canon = canonical(&Value::Object(
        params.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
    ));
    let actor = actor_json(ctx, identity, &req.agent, &req.session);
    let mut captured: Option<Failure> = None;
    let mut outcome: Option<ApplyOutcome> = None;
    let write_result = store.write(&schema.domain, |w| {
        let tx_set = w.schema_set().clone();
        let mut tx =
            crate::sql::SqlActionTx::new(w, &schema.domain, ctx.now, req.request_id.clone());
        tx.set_started(started);
        match apply_in_tx(ctx, req, &roles, &params_canon, &actor, &mut tx, calls) {
            Ok(o) => {
                outcome = Some(o);
                Ok(())
            }
            Err(f) => {
                // The row names the domain this transaction resolved to.
                if let Ok((tschema, _)) =
                    resolve_action_type(&tx_set, &req.action_type, req.domain.as_deref())
                {
                    *found = Some(tschema.domain.clone());
                }
                captured = Some(f);
                Err(ont_sql::Refusal {
                    code: "action_refused",
                    violations: Vec::new(),
                })
            }
        }
    });
    if let Some(f) = captured {
        return Err(f);
    }
    if let Err(e) = write_result {
        return Err(crate::sql::action_err(e));
    }
    let (outcome, action_id, edits) = match outcome {
        Some(ApplyOutcome::Already { action_id, edits }) => ("already_applied", action_id, edits),
        Some(ApplyOutcome::Applied { action_id, edits }) => ("applied", action_id, edits),
        None => return Err(Failure::Internal(internal!("authority_failure"))),
    };
    Ok(Answer::Enveloped {
        pins: pins_for(store.schema_set(), &schema.domain),
        revision,
        result: json!({"outcome":outcome,"action_id":action_id,"edits":edits,"action_type":req.action_type,"actor_trust":ctx.actor_trust()}),
    })
}

/// The most actions one batch takes (`specs/ont/action-sql.md` R13).
const MAX_BATCH: usize = 64;

/// The refusal of a request id's form at `field`.
pub(crate) fn invalid_request_id(field: &str) -> Failure {
    Refusal::input(
        "invalid_request",
        field,
        "1 to 64 ASCII characters: letters, digits, '.', '_', '-'",
    )
    .into()
}

/// A refusal raised by a check of item `i` names it (R14).
fn with_item(failure: Failure, i: usize) -> Failure {
    match failure {
        Failure::Refused(r) => Failure::Refused(r.with("item", json!(i))),
        other => other,
    }
}

/// The request id of a batch item: `<batch request_id>/<item request_id>`
/// (R15); no single apply's request id holds a `/`.
fn item_request_id(req: &ApplyBatchRequest, item: &BatchItem) -> String {
    format!("{}/{}", req.request_id, item.request_id)
}

/// What a batch found before its refusal: the domain of item 0 and how
/// many items had their action type resolved.
#[derive(Default)]
struct BatchFound {
    domain: Option<String>,
    resolved: usize,
    /// The entries of the refusing item's function runs (R25).
    functions: Vec<Value>,
}

/// `action batch` on the second store core with `--sql-store DIR`
/// (`specs/ont/action-sql.md` R13 to R19): the actions of the request, in
/// order, in one IMMEDIATE transaction on the file of item 0's domain, all
/// applied or none; a refusal of item k an apply records is one refused row
/// of that item, written after the rollback.
pub fn apply_batch_sql(
    ctx: &Context,
    req: &ApplyBatchRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    apply_batch_sql_inner(ctx, req, dir)
        .map_err(|f| crate::usage::attach_command_hint(crate::usage::Command::ActionBatch, f))
}

fn apply_batch_sql_inner(
    ctx: &Context,
    req: &ApplyBatchRequest,
    dir: &Path,
) -> Result<Answer, Failure> {
    // Read once, before any refusal: the one identity this call uses.
    let identity = ctx.identity()?;
    crate::refuse_read_only(ctx)?;
    if !valid_request_id(&req.request_id) {
        return Err(invalid_request_id("/request_id"));
    }
    if req.actions.is_empty() || req.actions.len() > MAX_BATCH {
        return Err(Refusal::input("invalid_request", "/actions", "1 to 64 actions").into());
    }
    let mut seen = BTreeSet::new();
    for (i, item) in req.actions.iter().enumerate() {
        let field = format!("/actions/{i}/request_id");
        if !valid_request_id(&item.request_id) {
            return Err(invalid_request_id(&field));
        }
        if !seen.insert(item.request_id.as_str()) {
            return Err(
                Refusal::input("invalid_request", &field, "distinct within the batch").into(),
            );
        }
    }
    check_actor_bounds(ctx, &req.agent, &req.session)?;
    for (i, item) in req.actions.iter().enumerate() {
        check_parameters_size(&item.parameters).map_err(|f| with_item(f, i))?;
    }
    let mut store = crate::sql::open(dir)?;
    store.check_not_frozen()?;
    if !ctx.read_only {
        crate::sql::import_busy(&mut store);
    }
    let mut found = BatchFound::default();
    let result = batch_found_sql(ctx, &identity, req, dir, &mut store, &mut found);
    if let (Err(Failure::Refused(refusal)), Some(domain)) = (&result, &found.domain) {
        let actor = actor_json(ctx, &identity, &req.agent, &req.session);
        let call_of = |i: usize, basis: Value| {
            req.actions.get(i).map(|item| RefusedCall {
                domain: domain.clone(),
                action_type: item.action_type.clone(),
                actor: actor.clone(),
                parameters: canonical(&item.parameters),
                basis,
                request_id: Some(item_request_id(req, item)),
                functions: found.functions.clone(),
            })
        };
        let item = refusal
            .extra
            .get("item")
            .and_then(Value::as_u64)
            .and_then(|k| usize::try_from(k).ok());
        if refusal.code == "store_busy" {
            if let Some(call) = call_of(0, json!({"op":"apply_batch"})) {
                append_busy_line(ctx, &store, &call, "store_busy", None);
            }
        } else if refusal.code != "batch_domain_mismatch"
            && records_refusal(refusal.code)
            && let Some(k) = item
            && k < found.resolved
            && let Some(call) = call_of(
                k,
                refused_basis(json!({"op":"apply_batch","item":k}), refusal),
            )
        {
            write_refused(ctx, &mut store, &call, refusal);
        }
    }
    result
}

/// The checks of one item before the transaction, as `apply_found_sql`'s:
/// its canonical parameters and its principal's revision.
fn batch_item_checks(
    set: &SchemaSet,
    roles: &RoleResolver<'_>,
    req: &ApplyBatchRequest,
    i: usize,
    item: &BatchItem,
    found: &mut BatchFound,
) -> Result<(Value, u64), Failure> {
    let (schema, at) = resolve_action_type(set, &item.action_type, req.domain.as_deref())?;
    match &found.domain {
        None => found.domain = Some(schema.domain.clone()),
        Some(d) if *d != schema.domain => {
            return Err(Refusal::input(
                "batch_domain_mismatch",
                &format!("/actions/{i}/action_type"),
                "an action type of the domain of the batch's first action",
            )
            .into());
        }
        Some(_) => {}
    }
    found.resolved = i + 1;
    let principal = admit_action(set, schema, &item.action_type, roles)?;
    let revision = principal.revision()?;
    check_create_keys(schema, at, &item.action_type)?;
    check_rule_targets(schema, at, &item.action_type)?;
    let params = validate_parameters(schema, at, &item.parameters)?;
    let params_canon = canonical(&Value::Object(
        params.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
    ));
    Ok((params_canon, revision))
}

/// The batch after its open (R14 to R16): every item checked in order, then
/// one transaction of the domain file in which each item is applied as
/// `apply_in_tx` with its own request id; the first refusal rolls it back.
fn batch_found_sql(
    ctx: &Context,
    identity: &EngineIdentity,
    req: &ApplyBatchRequest,
    dir: &Path,
    store: &mut crate::backend::Store,
    found: &mut BatchFound,
) -> Result<Answer, Failure> {
    let set = store.schema_set().clone();
    // The roles file is DIR/roles.json (`principal::roles_path` of a path in DIR).
    let roles_file = dir.join("roles.json");
    let roles = RoleResolver::new(&roles_file, &identity.principal, ctx.role.as_deref());
    let mut canons = Vec::with_capacity(req.actions.len());
    let mut revision = None;
    for (i, item) in req.actions.iter().enumerate() {
        let (params_canon, item_revision) =
            batch_item_checks(&set, &roles, req, i, item, found).map_err(|f| with_item(f, i))?;
        revision.get_or_insert(item_revision);
        canons.push(params_canon);
    }
    let (Some(domain), Some(revision)) = (found.domain.clone(), revision) else {
        return Err(Failure::Internal(internal!("authority_failure")));
    };
    let actor = actor_json(ctx, identity, &req.agent, &req.session);
    let mut captured: Option<Failure> = None;
    let mut outcomes: Vec<ApplyOutcome> = Vec::with_capacity(req.actions.len());
    let write_result = store.write(&domain, |w| {
        let mut tx = crate::sql::SqlActionTx::new(w, &domain, ctx.now, None);
        for (i, (item, params_canon)) in req.actions.iter().zip(&canons).enumerate() {
            let item_started = std::time::Instant::now();
            let request_id = item_request_id(req, item);
            tx.set_request_id(Some(request_id.clone()));
            tx.set_started(item_started);
            let item_req = ApplyActionRequest {
                op: None,
                action_type: item.action_type.clone(),
                domain: Some(domain.clone()),
                parameters: item.parameters.clone(),
                agent: req.agent.clone(),
                session: req.session.clone(),
                expected: item.expected.clone(),
                request_id: Some(request_id),
            };
            // Each item is an action: its own function runs (R27).
            let mut calls = FunctionCalls::default();
            let result = apply_in_tx(
                ctx,
                &item_req,
                &roles,
                params_canon,
                &actor,
                &mut tx,
                &mut calls,
            );
            // An item whose outcome is not item 0's is a reused request id (R15).
            let mixed = match (&result, outcomes.first()) {
                (Ok(o), Some(first)) => {
                    matches!(o, ApplyOutcome::Already { .. })
                        != matches!(first, ApplyOutcome::Already { .. })
                }
                _ => false,
            };
            let result = if mixed {
                Err(Refusal::new("request_id_reused").into())
            } else {
                result
            };
            match result {
                Ok(o) => outcomes.push(o),
                Err(f) => {
                    captured = Some(with_item(f, i));
                    found.functions = calls.entries().to_vec();
                    return Err(ont_sql::Refusal {
                        code: "action_refused",
                        violations: Vec::new(),
                    });
                }
            }
        }
        Ok(())
    });
    if let Some(f) = captured {
        return Err(f);
    }
    if let Err(e) = write_result {
        return Err(crate::sql::action_err(e));
    }
    let replayed = outcomes
        .first()
        .is_some_and(|o| matches!(o, ApplyOutcome::Already { .. }));
    let items: Vec<Value> = outcomes
        .into_iter()
        .zip(&req.actions)
        .map(|(o, item)| {
            let (outcome, action_id, edits) = match o {
                ApplyOutcome::Already { action_id, edits } => ("already_applied", action_id, edits),
                ApplyOutcome::Applied { action_id, edits } => ("applied", action_id, edits),
            };
            json!({"outcome":outcome,"action_id":action_id,"edits":edits,"action_type":item.action_type})
        })
        .collect();
    if items.len() != req.actions.len() {
        return Err(Failure::Internal(internal!("authority_failure")));
    }
    Ok(Answer::Enveloped {
        pins: pins_for(store.schema_set(), &domain),
        revision,
        result: json!({
            "outcome": if replayed { "already_applied" } else { "applied" },
            "request_id": req.request_id,
            "items": items,
            "actor_trust": ctx.actor_trust()
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store_types::SchemaObservation;
    use ont_core::schema::{ActionRule, Schema};
    use std::path::PathBuf;

    struct CountingSource {
        access: Option<HeadAccess>,
        payload_reads: usize,
        access_reads: usize,
        scans: usize,
    }
    impl SnapshotSource for CountingSource {
        fn fetch_access(&mut self, _: &Id) -> Result<Option<HeadAccess>, Failure> {
            self.access_reads += 1;
            Ok(self.access.clone())
        }
        fn fetch_head(&mut self, _: &HeadAccess) -> Result<Option<SchemaHead>, Failure> {
            self.payload_reads += 1;
            panic!("unadmitted payload read")
        }
        fn fetch_linked(
            &mut self,
            _: &str,
            _: &str,
            _: &Id,
            _: &[Scope],
            _: u64,
            _: usize,
            _: Option<&Id>,
        ) -> Result<Vec<HeadAccess>, Failure> {
            self.scans += 1;
            panic!("scan from unadmitted source")
        }
        fn fetch_scan(
            &mut self,
            _: &str,
            _: usize,
            _: Option<&Id>,
        ) -> Result<Vec<HeadAccess>, Failure> {
            self.scans += 1;
            panic!("scan from unadmitted source")
        }
    }

    /// A synthetic source of `set_hold`: the named task and the holds linked
    /// to it, every head in memory, served in pages of `fetch_linked`; it
    /// counts the single head fetches and the length of each batched one.
    struct PagedSource {
        heads: BTreeMap<String, SchemaHead>,
        holds: Vec<HeadAccess>,
        batch: bool,
        singles: usize,
        batches: Vec<usize>,
    }
    impl PagedSource {
        fn head(&self, access: &HeadAccess) -> Option<SchemaHead> {
            self.heads
                .get(&access.id.native_key)
                .filter(|h| !h.retracted && h.scope == access.scope)
                .cloned()
        }
    }
    impl SnapshotSource for PagedSource {
        fn fetch_access(&mut self, id: &Id) -> Result<Option<HeadAccess>, Failure> {
            Ok(self.heads.get(&id.native_key).map(|h| HeadAccess {
                id: h.id.clone(),
                scope: h.scope.clone(),
                retracted: h.retracted,
            }))
        }
        fn fetch_head(&mut self, access: &HeadAccess) -> Result<Option<SchemaHead>, Failure> {
            self.singles += 1;
            Ok(self.head(access))
        }
        fn fetch_heads(
            &mut self,
            accesses: &[HeadAccess],
        ) -> Vec<Result<Option<SchemaHead>, Failure>> {
            if !self.batch {
                return accesses.iter().map(|a| self.fetch_head(a)).collect();
            }
            for a in accesses {
                assert!(!a.retracted, "a retracted access reached a batched load");
                assert!(
                    matches!(&a.scope, Scope::Domain { keys, .. }
                        if keys.get("tenant").map(String::as_str) == Some("allowed")),
                    "an unadmitted access reached a batched load"
                );
            }
            self.batches.push(accesses.len());
            accesses.iter().map(|a| Ok(self.head(a))).collect()
        }
        fn fetch_linked(
            &mut self,
            ty: &str,
            _: &str,
            _: &Id,
            _: &[Scope],
            _: u64,
            limit: usize,
            after: Option<&Id>,
        ) -> Result<Vec<HeadAccess>, Failure> {
            assert_eq!(ty, "hold");
            Ok(self
                .holds
                .iter()
                .filter(|a| after.is_none_or(|after| a.id.native_key > after.native_key))
                .take(limit)
                .cloned()
                .collect())
        }
        fn fetch_scan(
            &mut self,
            _: &str,
            _: usize,
            _: Option<&Id>,
        ) -> Result<Vec<HeadAccess>, Failure> {
            Ok(vec![])
        }
    }

    #[test]
    fn action_scan_page_loads_in_one_batch() {
        // spec: specs/ont/read-sql.md#R45
        let mut wire: Value =
            serde_json::from_slice(include_bytes!("../tests/fixtures/action-work.json")).unwrap();
        wire["scope_keys"] = json!(["tenant"]);
        wire["grants"][0]["scope"] = json!({"tenant":"allowed"});
        wire["object_types"]["task"]["owner"] = json!("ontology");
        wire["object_types"]["task"]["primary_key"] = json!({"from":"$action_id"});
        for prop in wire["object_types"]["task"]["properties"]
            .as_object_mut()
            .unwrap()
            .values_mut()
        {
            prop.as_object_mut().unwrap().remove("from");
        }
        let checked =
            Schema::check_bytes(&serde_json::to_vec(&wire).unwrap(), &BTreeSet::new()).unwrap();
        let at = checked.schema().action_types["set_hold"].clone();
        let set = SchemaSet::new(vec![checked]).unwrap();
        let schema = set.schema("work").unwrap();
        let principal = Principal::bind(&set).unwrap();
        let head = |ty: &str, key: &str, tenant: &str, retracted: bool| {
            let id = Id {
                object_type: ty.into(),
                namespace: schema.namespace.clone(),
                native_key: key.into(),
            };
            let pin = ont_core::schema::SchemaPin {
                domain: "work".into(),
                version: schema.version,
                sha256: "0".repeat(64),
            };
            SchemaHead {
                scope: Scope::domain(
                    id.namespace.clone(),
                    "work",
                    BTreeMap::from([("tenant".into(), tenant.into())]),
                )
                .unwrap(),
                id,
                head: SchemaObservation {
                    observation: serde_json::from_value(json!({
                        "revision":"r0","source_revision":"s0","observed_at":1,"fresh_until":2000,
                        "change":"initial","coverage":"complete","fields":{},
                        "lineage":{"artifact_sha256":"a".repeat(64),"pointer":"/synthetic"}
                    }))
                    .unwrap(),
                    ingested_at: 1,
                    schema_pin: pin.clone(),
                },
                retracted,
                schema_pin: pin,
            }
        };
        let task = head("task", "t", "allowed", false);
        let params = BTreeMap::from([
            ("task".into(), serde_json::to_value(&task.id).unwrap()),
            ("effect".into(), json!("e")),
            ("until".into(), json!("u")),
        ]);
        // 20 holds in pages of 8: h03 retracted, h05 and h06 unreadable.
        let mut heads = BTreeMap::from([("t".to_string(), task)]);
        let mut holds = Vec::new();
        for i in 0..20 {
            let key = format!("h{i:02}");
            let tenant = if i == 5 || i == 6 {
                "blocked"
            } else {
                "allowed"
            };
            let h = head("hold", &key, tenant, i == 3);
            holds.push(HeadAccess {
                id: h.id.clone(),
                scope: h.scope.clone(),
                retracted: h.retracted,
            });
            heads.insert(key, h);
        }
        for max in [1000, 12] {
            let ctx = Context::with_snapshot_bounds(PathBuf::new(), 1000, 8, max);
            let mut answers = Vec::new();
            for batch in [true, false] {
                let mut source = PagedSource {
                    heads: heads.clone(),
                    holds: holds.clone(),
                    batch,
                    singles: 0,
                    batches: vec![],
                };
                let snap = load_snapshot(
                    &ctx,
                    &set,
                    schema,
                    &principal,
                    &at,
                    &params,
                    &None,
                    &mut source,
                )
                .map(|snap| (snap.heads, snap.unreadable_occupied))
                .map_err(|e| format!("{e:?}"));
                if batch {
                    // The named task alone is read singly; each scan page's
                    // admitted heads are read by one batched call.
                    // The bound of 12 heads refuses inside the second page.
                    assert_eq!(source.singles, 1);
                    let pages = if max == 1000 {
                        vec![5, 8, 4]
                    } else {
                        vec![5, 8]
                    };
                    assert_eq!(source.batches, pages);
                } else if max == 1000 {
                    assert_eq!(source.singles, 1 + 17);
                }
                answers.push(snap);
            }
            assert_eq!(answers[0], answers[1], "{max}");
            match &answers[0] {
                Ok((heads, _)) => assert_eq!((max, heads.len()), (1000, 1 + 17)),
                Err(e) => assert!(max == 12 && e.contains("snapshot_too_large"), "{e}"),
            }
        }
    }

    #[test]
    fn unreadable_named_heads_fetch_no_payload_and_start_no_scan() {
        let mut wire: Value =
            serde_json::from_slice(include_bytes!("../tests/fixtures/action-work.json")).unwrap();
        wire["scope_keys"] = json!(["tenant"]);
        wire["grants"][0]["scope"] = json!({"tenant":"allowed"});
        wire["object_types"]["task"]["owner"] = json!("ontology");
        wire["object_types"]["task"]["primary_key"] = json!({"from":"$action_id"});
        for prop in wire["object_types"]["task"]["properties"]
            .as_object_mut()
            .unwrap()
            .values_mut()
        {
            prop.as_object_mut().unwrap().remove("from");
        }
        let checked =
            Schema::check_bytes(&serde_json::to_vec(&wire).unwrap(), &BTreeSet::new()).unwrap();
        let at = checked.schema().action_types["set_hold"].clone();
        let set = SchemaSet::new(vec![checked]).unwrap();
        let principal = Principal::bind(&set).unwrap();
        let id = Id {
            object_type: "task".into(),
            namespace: set.schema("work").unwrap().namespace.clone(),
            native_key: "unavailable".into(),
        };
        let params = BTreeMap::from([("task".into(), serde_json::to_value(&id).unwrap())]);
        let ctx = Context::with_snapshot_bounds(PathBuf::new(), 1000, 1, 1);
        for hidden in [false, true] {
            let mut source = CountingSource {
                access: hidden.then(|| HeadAccess {
                    id: id.clone(),
                    scope: Scope::domain(
                        id.namespace.clone(),
                        "work",
                        BTreeMap::from([("tenant".into(), "blocked".into())]),
                    )
                    .unwrap(),
                    retracted: false,
                }),
                payload_reads: 0,
                access_reads: 0,
                scans: 0,
            };
            let snap = load_snapshot(
                &ctx,
                &set,
                set.schema("work").unwrap(),
                &principal,
                &at,
                &params,
                &None,
                &mut source,
            )
            .unwrap();
            assert!(snap.heads.is_empty());
            assert!(snap.unreadable_occupied.is_empty());
            assert_eq!(source.payload_reads, 0);
            assert_eq!(source.scans, 0);
        }
    }

    #[test]
    fn present_parameter_fetches_no_metadata_payload_or_scans() {
        // spec: specs/ont/action.md#R76
        // spec: specs/ont/action.md#R82
        let mut wire: Value =
            serde_json::from_slice(include_bytes!("../tests/fixtures/action-work.json")).unwrap();
        wire["scope_keys"] = json!(["tenant"]);
        wire["grants"][0]["scope"] = json!({"tenant":"allowed"});
        wire["object_types"]["task"]["owner"] = json!("ontology");
        wire["object_types"]["task"]["primary_key"] = json!({"from":"$action_id"});
        for prop in wire["object_types"]["task"]["properties"]
            .as_object_mut()
            .unwrap()
            .values_mut()
        {
            prop.as_object_mut().unwrap().remove("from");
        }
        wire["action_types"]["probe_presence"] = json!({
            "parameters":{"task":{"type":{"ref":"task"}}},
            "submission_criteria":[{"code":"present","message":"Supply task.","all":[{"present":"$task"}]}]
        });
        wire["grants"][0]["actions"]
            .as_array_mut()
            .unwrap()
            .push(json!("probe_presence"));
        let checked =
            Schema::check_bytes(&serde_json::to_vec(&wire).unwrap(), &BTreeSet::new()).unwrap();
        let at = checked.schema().action_types["probe_presence"].clone();
        let set = SchemaSet::new(vec![checked]).unwrap();
        let principal = Principal::bind(&set).unwrap();
        let id = Id {
            object_type: "task".into(),
            namespace: set.schema("work").unwrap().namespace.clone(),
            native_key: "target".into(),
        };
        let ctx = Context::with_snapshot_bounds(PathBuf::new(), 1000, 1, 1);
        // A live readable target must also avoid the payload fetch that would
        // panic in this source. A dangling target therefore behaves identically.
        for state in ["omitted", "live", "missing", "retracted", "unreadable"] {
            let params = if state == "omitted" {
                BTreeMap::new()
            } else {
                BTreeMap::from([("task".into(), json!(id))])
            };
            let mut source = CountingSource {
                access: (!matches!(state, "omitted" | "missing")).then(|| HeadAccess {
                    id: id.clone(),
                    scope: Scope::domain(
                        id.namespace.clone(),
                        "work",
                        BTreeMap::from([(
                            "tenant".into(),
                            if state == "unreadable" {
                                "blocked"
                            } else {
                                "allowed"
                            }
                            .into(),
                        )]),
                    )
                    .unwrap(),
                    retracted: state == "retracted",
                }),
                payload_reads: 0,
                scans: 0,
                access_reads: 0,
            };
            let snap = load_snapshot(
                &ctx,
                &set,
                set.schema("work").unwrap(),
                &principal,
                &at,
                &params,
                &None,
                &mut source,
            )
            .unwrap();
            let (results, basis, failed) = eval_criteria(
                &principal,
                &set,
                set.schema("work").unwrap(),
                &snap,
                &at,
                &params,
                &json!({}),
                1000,
                None,
            )
            .unwrap();
            assert_eq!(results[0]["passed"], state != "omitted", "{state}");
            assert_eq!(failed.is_empty(), state != "omitted");
            assert!(basis.is_empty());
            assert!(snap.heads.is_empty());
            assert_eq!(
                (source.access_reads, source.payload_reads, source.scans),
                (0, 0, 0),
                "{state}"
            );
            if state == "omitted" {
                let mut property_at = at.clone();
                property_at.submission_criteria[0].all =
                    Some(vec![Condition::Present("$task.directory".into())]);
                let snap = load_snapshot(
                    &ctx,
                    &set,
                    set.schema("work").unwrap(),
                    &principal,
                    &property_at,
                    &params,
                    &None,
                    &mut source,
                )
                .unwrap();
                let (results, basis, _) = eval_criteria(
                    &principal,
                    &set,
                    set.schema("work").unwrap(),
                    &snap,
                    &property_at,
                    &params,
                    &json!({}),
                    1000,
                    None,
                )
                .unwrap();
                assert_eq!(results[0]["passed"], false);
                assert!(basis.is_empty());
                assert_eq!(
                    (source.access_reads, source.payload_reads, source.scans),
                    (0, 0, 0)
                );
            }
        }
    }

    #[test]
    fn application_time_utc_boundaries() {
        // spec: specs/ont/action.md#R52
        // spec: specs/ont/action.md#R55
        assert_eq!(application_time(0).unwrap(), "1970-01-01T00:00:00Z");
        assert_eq!(
            application_time(951_782_400).unwrap(),
            "2000-02-29T00:00:00Z"
        );
        assert_eq!(
            application_time(FRESH_UNTIL_MAX).unwrap(),
            "9999-12-31T23:59:59Z"
        );
        assert!(application_time(FRESH_UNTIL_MAX + 1).is_err());
    }

    #[test]
    fn planner_refuses_source_owned() {
        // spec: specs/ont/action.md#R8
        let fixture: &[u8] = include_bytes!("../tests/fixtures/action-work.json");
        let checked = Schema::check_bytes(fixture, &BTreeSet::new()).unwrap();
        let schema = checked.schema().clone();
        let set = SchemaSet::new(vec![checked]).unwrap();
        let at = ActionType {
            description: None,
            parameters: BTreeMap::new(),
            submission_criteria: Vec::new(),
            rules: vec![ActionRule {
                create_object: Some("task".to_string()),
                modify_object: None,
                create_or_modify_object: None,
                delete_object: None,
                set_reference: None,
                clear_reference: None,
                set: BTreeMap::new(),
                target: None,
            }],
        };
        let params = BTreeMap::new();
        let principal = Principal::bind(&set).unwrap();
        let mut planner = Planner {
            action_name: "probe".to_string(),
            principal: &principal,
            schema: &schema,
            set: &set,
            snap: Snapshot::default(),
            params: &params,
            actor: &Value::Null,
            actor_values: BTreeMap::new(),
            action_id: "act-test".to_string(),
            now: 1000,
            basis: BTreeMap::new(),
            edit_index: 0,
            planned: Vec::new(),
            overlay: BTreeMap::new(),
        };
        let err = planner.plan(&at).unwrap_err();
        match err {
            Failure::Refused(r) => assert_eq!(r.code, "action_edits_source_owned"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn retry_id_length_prefixed() {
        // spec: specs/ont/action.md#R9
        assert_ne!(
            derive_request_action_id("a:b", None, "rid-1"),
            derive_request_action_id("a", Some("b:"), "rid-1")
        );
        assert!(derive_request_action_id("a:b", None, "rid-1").starts_with("act-rq-"));
    }
    // Private planner guards are exercised directly where typed request/schema
    // admission would otherwise reject the malformed input first.
    fn with_feedback_planner(params: BTreeMap<String, Value>, run: impl FnOnce(&mut Planner<'_>)) {
        let checked = Schema::check_bytes(
            include_bytes!("../tests/fixtures/render-board.json"),
            &BTreeSet::new(),
        )
        .unwrap();
        let schema = checked.schema().clone();
        let set = SchemaSet::new(vec![checked]).unwrap();
        let principal = Principal::bind(&set).unwrap();
        let mut planner = Planner {
            action_name: "probe".to_string(),
            principal: &principal,
            schema: &schema,
            set: &set,
            snap: Snapshot::default(),
            params: &params,
            actor: &Value::Null,
            actor_values: BTreeMap::new(),
            action_id: "act-feedback".into(),
            now: 1000,
            basis: BTreeMap::new(),
            edit_index: 0,
            planned: Vec::new(),
            overlay: BTreeMap::new(),
        };
        run(&mut planner);
    }
    fn feedback_action(rule: Value) -> ActionType {
        serde_json::from_value(json!({"parameters":{"subject":{"type":{"ref":"item"},"required":false},"payload":{"type":"string","required":false}},"rules":[rule]})).unwrap()
    }
    fn assert_parameter_field(err: Failure, field: &str) -> Refusal {
        let Failure::Refused(r) = err else {
            panic!("{err:?}");
        };
        assert_eq!(r.code, "invalid_parameter");
        assert_eq!(r.extra["field"], field);
        assert!(r.extra["rule"].is_string());
        r
    }
    #[test]
    fn primary_key_feedback_names_reference_native_key() {
        with_feedback_planner(
            BTreeMap::from([("spec".into(), json!({"native_key":42}))]),
            |planner| {
                let mut schema = planner.schema.clone();
                schema
                    .object_types
                    .get_mut("item")
                    .unwrap()
                    .primary_key
                    .from = Some("/native_key".into());
                let key_planner = Planner {
                    schema: &schema,
                    ..Planner {
                        action_name: planner.action_name.clone(),
                        principal: planner.principal,
                        schema: planner.schema,
                        set: planner.set,
                        snap: planner.snap.clone(),
                        params: planner.params,
                        actor: planner.actor,
                        actor_values: BTreeMap::new(),
                        action_id: planner.action_id.clone(),
                        now: planner.now,
                        basis: BTreeMap::new(),
                        edit_index: 0,
                        planned: Vec::new(),
                        overlay: BTreeMap::new(),
                    }
                };
                let err = key_planner
                    .create_key(
                        &serde_json::from_value(json!({"parameters":{"spec":{"type":{"ref":"item"},"required":true}},"rules":[{"create_object":"item"}]})).unwrap(),
                        "item",
                    )
                    .unwrap_err();
                assert_parameter_field(err, "/parameters/spec/native_key");
            },
        );
    }
    #[test]
    fn delete_target_feedback_uses_subject_not_item() {
        with_feedback_planner(
            BTreeMap::from([("subject".into(), json!("not-an-id"))]),
            |planner| {
                assert_parameter_field(
                    planner
                        .plan(&feedback_action(json!({"delete_object":"item"})))
                        .unwrap_err(),
                    "/parameters/subject",
                );
            },
        );
    }
    #[test]
    fn modify_target_feedback_uses_subject_not_item() {
        with_feedback_planner(
            BTreeMap::from([("subject".into(), json!("not-an-id"))]),
            |planner| {
                assert_parameter_field(
                    planner
                        .plan(&feedback_action(
                            json!({"modify_object":"item","set":{"title":"literal"}}),
                        ))
                        .unwrap_err(),
                    "/parameters/subject",
                );
            },
        );
    }
    #[test]
    fn reference_target_feedback_uses_subject_not_type_or_property() {
        with_feedback_planner(
            BTreeMap::from([("subject".into(), json!("not-an-id"))]),
            |planner| {
                assert_parameter_field(planner.plan(&feedback_action(json!({"set_reference":{"object_type":"item","property":"ref","value":"$subject"}}))).unwrap_err(), "/parameters/subject");
            },
        );
    }
    #[test]
    fn missing_reference_rule_value_feedback_points_at_parameters() {
        let id = Id {
            object_type: "item".into(),
            namespace: ont_core::Namespace {
                instance: "test".into(),
                account: "root".into(),
            },
            native_key: "target".into(),
        };
        with_feedback_planner(BTreeMap::from([("subject".into(), json!(id))]), |planner| {
            planner.overlay.insert(
                Snapshot::key(&id),
                (
                    BTreeMap::new(),
                    None,
                    false,
                    Scope::Domain {
                        namespace: id.namespace.clone(),
                        domain: "board".into(),
                        keys: BTreeMap::new(),
                    },
                ),
            );
            let r = assert_parameter_field(
                planner
                    .plan(&feedback_action(
                        json!({"set_reference":{"object_type":"item","property":"ref"}}),
                    ))
                    .unwrap_err(),
                "/parameters",
            );
            assert!(r.extra["rule"].as_str().unwrap().contains("schema rule"));
        });
    }
    #[test]
    fn planned_property_feedback_names_payload_not_title() {
        with_feedback_planner(BTreeMap::from([("payload".into(), json!(7))]), |planner| {
            planner
                .plan(&feedback_action(
                    json!({"create_object":"item","set":{"title":"$payload"}}),
                ))
                .unwrap();
            let r = assert_parameter_field(
                check_planned(planner.set, planner).unwrap_err(),
                "/parameters/payload",
            );
            assert!(r.extra["rule"].as_str().unwrap().contains("schema rule"));
        });
    }

    #[test]
    fn unresolved_optional_reference_value_skips_and_clear_needs_no_value() {
        // spec: specs/ont/action.md#R65
        // spec: specs/ont/action.md#R73
        let id = Id {
            object_type: "item".into(),
            namespace: ont_core::Namespace {
                instance: "test".into(),
                account: "root".into(),
            },
            native_key: "target".into(),
        };
        with_feedback_planner(BTreeMap::from([("subject".into(), json!(id))]), |planner| {
            planner.overlay.insert(
                Snapshot::key(&id),
                (
                    BTreeMap::new(),
                    None,
                    false,
                    Scope::Domain {
                        namespace: id.namespace.clone(),
                        domain: "board".into(),
                        keys: BTreeMap::new(),
                    },
                ),
            );
            assert!(planner.plan(&feedback_action(json!({"set_reference":{"object_type":"item","property":"ref","value":"$payload"}}))).unwrap().is_empty());
            assert!(planner.planned.is_empty());
            assert_eq!(
                planner
                    .plan(&feedback_action(
                        json!({"clear_reference":{"object_type":"item","property":"ref"}})
                    ))
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(planner.planned[0].fields["ref"], Knowledge::Missing);
        });
    }
    #[test]
    fn planned_literal_failure_has_no_invented_parameter() {
        with_feedback_planner(
            BTreeMap::from([("payload".into(), json!("unrelated"))]),
            |planner| {
                planner
                    .plan(&feedback_action(
                        json!({"create_object":"item","set":{"title":7}}),
                    ))
                    .unwrap();
                let r = assert_parameter_field(
                    check_planned(planner.set, planner).unwrap_err(),
                    "/parameters",
                );
                assert!(r.extra["rule"].as_str().unwrap().contains("schema rule"));
                assert!(!r.extra.contains_key("parameter"));
            },
        );
    }
    #[test]
    fn primary_key_feedback_uses_present_parent_or_aggregate_for_ambiguity() {
        for (params, expected) in [
            (
                BTreeMap::from([("spec".into(), json!({}))]),
                "/parameters/spec",
            ),
            (
                BTreeMap::from([
                    ("spec".into(), json!({"native_key":1})),
                    ("other".into(), json!({"native_key":2})),
                ]),
                "/parameters",
            ),
        ] {
            with_feedback_planner(params, |planner| {
                let mut schema = planner.schema.clone();
                schema
                    .object_types
                    .get_mut("item")
                    .unwrap()
                    .primary_key
                    .from = Some("/native_key".into());
                let key_planner = Planner {
                    action_name: planner.action_name.clone(),
                    schema: &schema,
                    principal: planner.principal,
                    set: planner.set,
                    snap: planner.snap.clone(),
                    params: planner.params,
                    actor: planner.actor,
                    actor_values: BTreeMap::new(),
                    action_id: planner.action_id.clone(),
                    now: planner.now,
                    basis: BTreeMap::new(),
                    edit_index: 0,
                    planned: Vec::new(),
                    overlay: BTreeMap::new(),
                };
                let err = key_planner
                    .create_key(
                        &serde_json::from_value(json!({"parameters": if expected == "/parameters" { json!({"spec":{"type":{"ref":"item"},"required":true},"other":{"type":{"ref":"item"},"required":true}}) } else { json!({"spec":{"type":{"ref":"item"},"required":true}}) },"rules":[{"create_object":"item"}]})).unwrap(),
                        "item",
                    )
                    .unwrap_err();
                let r = assert_parameter_field(err, expected);
                let request = json!({"parameters": planner.params});
                assert!(
                    request
                        .pointer(r.extra["field"].as_str().unwrap())
                        .is_some()
                );
            });
        }
    }

    #[test]
    fn action_options_fn_internal_error_is_undecided_not_fatal() {
        // spec: specs/ont/action-sql.md#R30
        struct StubFnSource {
            head: SchemaHead,
            store_failure: bool,
        }
        impl SnapshotSource for StubFnSource {
            fn fetch_access(&mut self, id: &Id) -> Result<Option<HeadAccess>, Failure> {
                Ok((id == &self.head.id).then(|| HeadAccess {
                    id: self.head.id.clone(),
                    scope: self.head.scope.clone(),
                    retracted: false,
                }))
            }
            fn fetch_head(&mut self, access: &HeadAccess) -> Result<Option<SchemaHead>, Failure> {
                Ok((access.id == self.head.id).then(|| self.head.clone()))
            }
            fn fetch_linked(
                &mut self,
                _: &str,
                _: &str,
                _: &Id,
                _: &[Scope],
                _: u64,
                _: usize,
                _: Option<&Id>,
            ) -> Result<Vec<HeadAccess>, Failure> {
                Ok(vec![])
            }
            fn fetch_scan(
                &mut self,
                _: &str,
                _: usize,
                _: Option<&Id>,
            ) -> Result<Vec<HeadAccess>, Failure> {
                Ok(vec![])
            }
        }
        impl ActionSource for StubFnSource {
            fn action_count(&mut self) -> Result<usize, Failure> {
                Ok(0)
            }
            fn runs_functions(&self) -> bool {
                true
            }
            fn run_function(
                &mut self,
                _: &Schema,
                _: &str,
                _: &FunctionDef,
                _: &BTreeMap<String, Value>,
                _: u64,
                _: &GrantView,
            ) -> Result<Value, Failure> {
                if self.store_failure {
                    Err(Failure::Internal(internal!("store_failure")))
                } else {
                    Err(Failure::Internal(internal!("function_boom")))
                }
            }
            fn last_applied_seq(&mut self, _: &str) -> Result<Option<u64>, Failure> {
                Ok(None)
            }
        }
        let wire = json!({
            "format": "ontology-schema/v1",
            "domain": "work",
            "version": 1,
            "namespace": {"instance": "vps://palantirkc", "account": "root"},
            "scope_keys": [],
            "object_types": {
                "item": {
                    "owner": "ontology",
                    "primary_key": {"from": "$action_id"},
                    "properties": {"label": {"type": "string", "required": true}}
                }
            },
            "functions": {
                "probe": {
                    "kind": "sql",
                    "parameters": {},
                    "returns": "integer",
                    "sql": "SELECT 1",
                    "answer_bytes": 64
                }
            },
            "action_types": {
                "fn_err": {
                    "parameters": {"item": {"type": {"ref": "item"}, "required": true}},
                    "submission_criteria": [
                        {"code": "probe_ok", "message": "Probe must be 1.", "all": [{"eq": [{"fn": "probe", "args": {}}, 1]}]}
                    ],
                    "rules": [{"modify_object": "item", "set": {"label": "ok"}}]
                },
                "plain_ready": {
                    "parameters": {"item": {"type": {"ref": "item"}, "required": true}},
                    "rules": [{"modify_object": "item", "set": {"label": "ok"}}]
                }
            },
            "grants": [{
                "principal": "agent",
                "scope": {},
                "read": ["item"],
                "derive": [],
                "actions": ["fn_err", "plain_ready"],
                "functions": ["probe"]
            }]
        });
        let checked =
            Schema::check_bytes(&serde_json::to_vec(&wire).unwrap(), &BTreeSet::new()).unwrap();
        let set = SchemaSet::new(vec![checked]).unwrap();
        let schema = set.schema("work").unwrap();
        let principal = Principal::bind(&set).unwrap();
        let id = Id {
            object_type: "item".into(),
            namespace: schema.namespace.clone(),
            native_key: "i1".into(),
        };
        let pin = ont_core::schema::SchemaPin {
            domain: "work".into(),
            version: schema.version,
            sha256: "0".repeat(64),
        };
        let head = SchemaHead {
            id: id.clone(),
            scope: Scope::domain(id.namespace.clone(), "work", BTreeMap::new()).unwrap(),
            head: SchemaObservation {
                observation: serde_json::from_value(json!({
                    "revision":"r0","source_revision":"s0","observed_at":1,"fresh_until":2000,
                    "change":"initial","coverage":"complete","fields":{"label":{"kind":"value","value":"demo"}},
                    "lineage":{"artifact_sha256":"a".repeat(64),"pointer":"/synthetic"}
                }))
                .unwrap(),
                ingested_at: 1,
                schema_pin: pin.clone(),
            },
            retracted: false,
            schema_pin: pin,
        };
        let ctx = Context::new(PathBuf::from("."), 1000);
        let identity = EngineIdentity {
            principal: "uid:1000".into(),
            host: "test".into(),
        };
        let roles = RoleResolver::new(Path::new("roles.json"), &identity.principal, None);
        let req = ActionOptionsRequest {
            op: None,
            id,
            action_type: None,
        };
        let mut non_store = StubFnSource {
            head: head.clone(),
            store_failure: false,
        };
        let Answer::Enveloped { result, .. } = action_options_bound(
            &ctx,
            &req,
            &identity,
            &set,
            schema,
            &principal,
            &roles,
            &mut non_store,
        )
        .unwrap() else {
            panic!("expected enveloped");
        };
        let ready = result["ready"].as_array().unwrap();
        let fn_err = ready.iter().find(|e| e["action_type"] == "fn_err").unwrap();
        assert_eq!(fn_err["undecided"], json!(["probe_ok"]));
        assert!(ready.iter().any(|e| e["action_type"] == "plain_ready"));

        let mut store_err = StubFnSource {
            head,
            store_failure: true,
        };
        let err = action_options_bound(
            &ctx,
            &req,
            &identity,
            &set,
            schema,
            &principal,
            &roles,
            &mut store_err,
        )
        .unwrap_err();
        match err {
            Failure::Internal(i) => assert_eq!(i.code, "store_failure"),
            other => panic!("expected store_failure, got {other:?}"),
        }
    }

    #[test]
    fn measure_action_options_finding_and_intent_on_work_schema() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::Instant;
        static SEQ: AtomicU64 = AtomicU64::new(0);
        struct WrapSource<'a> {
            inner: crate::sql::SqlActionRead<'a>,
            fetch_access: usize,
            fetch_head: usize,
            fetch_heads: usize,
            fetch_heads_items: usize,
            fetch_linked: usize,
            fetch_scan: usize,
            action_count: usize,
            run_function: usize,
        }
        impl<'a> WrapSource<'a> {
            fn new(inner: crate::sql::SqlActionRead<'a>) -> Self {
                Self {
                    inner,
                    fetch_access: 0,
                    fetch_head: 0,
                    fetch_heads: 0,
                    fetch_heads_items: 0,
                    fetch_linked: 0,
                    fetch_scan: 0,
                    action_count: 0,
                    run_function: 0,
                }
            }
            fn est_sql_queries(&self) -> usize {
                // file_access = 1 SELECT; file_head = 1 file_access + 1 head_after_access;
                // fetch_heads = 1 batch SELECT per type (upper bound if fallback runs);
                // fetch_linked = 1 candidate SELECT; fetch_scan = 1 scan SELECT;
                // action_count = 1 COUNT(*) SELECT per domain (work has 1 domain).
                self.fetch_access
                    + 2 * self.fetch_head
                    + self.fetch_heads
                    + self.fetch_linked
                    + self.fetch_scan
                    + self.action_count
                    + self.run_function
            }
        }
        impl SnapshotSource for WrapSource<'_> {
            fn fetch_access(&mut self, id: &Id) -> Result<Option<HeadAccess>, Failure> {
                self.fetch_access += 1;
                self.inner.fetch_access(id)
            }
            fn fetch_head(&mut self, access: &HeadAccess) -> Result<Option<SchemaHead>, Failure> {
                self.fetch_head += 1;
                self.inner.fetch_head(access)
            }
            fn fetch_heads(
                &mut self,
                accesses: &[HeadAccess],
            ) -> Vec<Result<Option<SchemaHead>, Failure>> {
                if !accesses.is_empty() {
                    self.fetch_heads += 1;
                    self.fetch_heads_items += accesses.len();
                }
                self.inner.fetch_heads(accesses)
            }
            fn fetch_linked(
                &mut self,
                ty: &str,
                via: &str,
                target: &Id,
                scopes: &[Scope],
                now: u64,
                limit: usize,
                after: Option<&Id>,
            ) -> Result<Vec<HeadAccess>, Failure> {
                self.fetch_linked += 1;
                self.inner
                    .fetch_linked(ty, via, target, scopes, now, limit, after)
            }
            fn fetch_scan(
                &mut self,
                ty: &str,
                limit: usize,
                after: Option<&Id>,
            ) -> Result<Vec<HeadAccess>, Failure> {
                self.fetch_scan += 1;
                self.inner.fetch_scan(ty, limit, after)
            }
        }
        impl ActionSource for WrapSource<'_> {
            fn action_count(&mut self) -> Result<usize, Failure> {
                self.action_count += 1;
                self.inner.action_count()
            }
            fn runs_functions(&self) -> bool {
                self.inner.runs_functions()
            }
            fn run_function(
                &mut self,
                schema: &Schema,
                name: &str,
                def: &FunctionDef,
                args: &BTreeMap<String, Value>,
                now: u64,
                grants: &GrantView,
            ) -> Result<Value, Failure> {
                self.run_function += 1;
                self.inner
                    .run_function(schema, name, def, args, now, grants)
            }
            fn last_applied_seq(&mut self, domain: &str) -> Result<Option<u64>, Failure> {
                self.inner.last_applied_seq(domain)
            }
        }

        let work_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../ontology/work.schema.json");
        let bytes = std::fs::read(&work_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", work_path.display()));
        let dir = std::env::temp_dir().join(format!(
            "ont-options-measure-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = ont_sql::Store::open(&dir).unwrap();
        store
            .install_schema(
                &bytes,
                &ont_sql::Install {
                    installed_at: 1,
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
        let schema = store.schema_set().schema("work").unwrap().clone();
        let ns = schema.namespace.clone();
        let scope = Scope::domain(ns.clone(), "work", BTreeMap::new()).unwrap();
        let uid = rustix::process::getuid().as_raw();
        std::fs::write(
            dir.join(crate::principal::ROLES_FILE),
            format!("{{\"principals\":{{\"uid:{uid}\":[\"lead\"]}}}}"),
        )
        .unwrap();
        let mk_obs = |fields: BTreeMap<String, Knowledge>| {
            serde_json::from_value::<ont_core::Observation>(json!({
                "revision":"r0","source_revision":"s0","observed_at":1,"fresh_until":2_000_000_000u64,
                "change":"initial","coverage":"complete","fields":fields,
                "lineage":{"artifact_sha256":"a".repeat(64),"pointer":"/synthetic"}
            }))
            .unwrap()
        };
        let req_ref = serde_json::to_value(Id {
            object_type: "request".into(),
            namespace: ns.clone(),
            native_key: "req0".into(),
        })
        .unwrap();
        store
            .write("work", |w| {
                for i in 0..1_000 {
                    w.append(&ont_sql::Edit {
                        object_type: "finding".into(),
                        key: format!("f{i:04}"),
                        scope: scope.clone(),
                        observation: mk_obs(BTreeMap::from([
                            ("kind".into(), Knowledge::Value(json!("note"))),
                            ("detector".into(), Knowledge::Value(json!("test"))),
                            ("summary".into(), Knowledge::Value(json!("demo"))),
                            ("severity".into(), Knowledge::Value(json!("info"))),
                            ("state".into(), Knowledge::Value(json!("open"))),
                            (
                                "first_seen_at".into(),
                                Knowledge::Value(json!("2026-01-01T00:00:00Z")),
                            ),
                            (
                                "last_seen_at".into(),
                                Knowledge::Value(json!("2026-01-01T00:00:00Z")),
                            ),
                        ])),
                        ingested_at: 10,
                    })?;
                    w.append(&ont_sql::Edit {
                        object_type: "intent".into(),
                        key: format!("i{i:04}"),
                        scope: scope.clone(),
                        observation: mk_obs(BTreeMap::from([
                            ("outcome".into(), Knowledge::Value(json!("demo"))),
                            ("first_user".into(), Knowledge::Value(json!("lead"))),
                            ("origin".into(), Knowledge::Value(req_ref.clone())),
                            ("status".into(), Knowledge::Value(json!("draft"))),
                            (
                                "amended_at".into(),
                                Knowledge::Value(json!("2026-01-01T00:00:00Z")),
                            ),
                        ])),
                        ingested_at: 10,
                    })?;
                    w.append(&ont_sql::Edit {
                        object_type: "unit".into(),
                        key: format!("u{i:04}"),
                        scope: scope.clone(),
                        observation: mk_obs(BTreeMap::from([
                            ("lane".into(), Knowledge::Value(json!("small"))),
                            ("class".into(), Knowledge::Value(json!("plain"))),
                            ("objective".into(), Knowledge::Value(json!("demo"))),
                            ("state".into(), Knowledge::Value(json!("draft"))),
                            (
                                "added_at".into(),
                                Knowledge::Value(json!("2026-01-01T00:00:00Z")),
                            ),
                            (
                                "amended_at".into(),
                                Knowledge::Value(json!("2026-01-01T00:00:00Z")),
                            ),
                            ("rounds".into(), Knowledge::Value(json!(0))),
                            ("writers".into(), Knowledge::Value(json!([]))),
                        ])),
                        ingested_at: 10,
                    })?;
                }
                Ok(())
            })
            .unwrap();
        drop(store);

        let now = 1_000_000u64;
        let mut ctx = Context::new(dir.clone(), now);
        ctx.role = Some("lead".into());
        let identity = ctx.identity().unwrap();
        let roles_path = dir.join(crate::principal::ROLES_FILE);
        let roles = RoleResolver::new(&roles_path, &identity.principal, ctx.role.as_deref());

        for (ty, key) in [("finding", "f0500"), ("intent", "i0500")] {
            let oid = Id {
                object_type: ty.into(),
                namespace: ns.clone(),
                native_key: key.into(),
            };
            let req = ActionOptionsRequest {
                op: None,
                id: oid,
                action_type: None,
            };
            let t0 = Instant::now();
            let ans = action_options_sql(&ctx, &req, &dir).unwrap();
            let e2e_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let Answer::Enveloped { result, .. } = ans else {
                panic!("expected enveloped");
            };

            let ro_store = crate::sql::open_read_only(&dir).unwrap();
            let set = ro_store.schema_set().clone();
            let obj_schema = set.schema_of(&req.id.object_type).unwrap().clone();
            let principal = crate::sql::read_principal(&ctx, &dir, &set, &[&obj_schema]).unwrap();
            let opened =
                crate::sql::check_readable_for_options(&ctx, &ro_store, &req.id, &principal)
                    .unwrap();
            let inner = match opened {
                Some((d, s)) => crate::sql::SqlActionRead::new_with_snapshot(&ro_store, d, s),
                None => crate::sql::SqlActionRead::new(&ro_store),
            };
            let mut wrapped = WrapSource::new(inner);
            let t1 = Instant::now();
            let _ = action_options_bound(
                &ctx,
                &req,
                &identity,
                &set,
                &obj_schema,
                &principal,
                &roles,
                &mut wrapped,
            )
            .unwrap();
            let bound_ms = t1.elapsed().as_secs_f64() * 1000.0;
            // check_readable_for_options runs 3 SELECTs (head_access + head + history).
            let total_est_queries = 3 + wrapped.est_sql_queries();
            eprintln!(
                "measure {ty} (3000 rows): e2e_ms={e2e_ms:.2} bound_ms={bound_ms:.2} \
                 ready={} blocked={} ambiguous={} \
                 access={} head={} heads={}({}) linked={} scan={} count={} fn={} \
                 est_sql_queries={total_est_queries} (3 precheck + {})",
                result["ready"].as_array().unwrap().len(),
                result["blocked"].as_array().unwrap().len(),
                result["ambiguous"].as_array().unwrap().len(),
                wrapped.fetch_access,
                wrapped.fetch_head,
                wrapped.fetch_heads,
                wrapped.fetch_heads_items,
                wrapped.fetch_linked,
                wrapped.fetch_scan,
                wrapped.action_count,
                wrapped.run_function,
                wrapped.est_sql_queries(),
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // spec: specs/ont/action-sql.md#R8
    #[test]
    fn apply_and_batch_report_schema_version_from_tx_and_skip_store_commit_unknown_refusal() {
        use ont_sql::{ActionLogQuery, DomainRead, Install, StoreBackend};
        assert!(!records_refusal("store_commit_unknown"));
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("ont-action-pin-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let _guard = TempDir(dir.clone());
        let schema_bytes = |version: u64| {
            let mut v: Value =
                serde_json::from_slice(include_bytes!("../tests/fixtures/action-work.json"))
                    .unwrap();
            v["version"] = json!(version);
            serde_json::to_vec(&v).unwrap()
        };
        let install = |version: u64| {
            ont_sql::Store::open(&dir)
                .unwrap()
                .install_schema(
                    &schema_bytes(version),
                    &Install {
                        installed_at: version,
                        ..Install::default()
                    },
                )
                .unwrap();
        };
        install(1);
        let mut store = crate::backend::Store::open(&dir).unwrap();
        assert_eq!(store.schema_set().pin("work").unwrap().version, 1);
        // Install v2 between open and store.write.
        install(2);
        let ctx = Context::new(dir.clone(), 1000);
        let identity = crate::principal::engine_identity().unwrap();
        let req = ApplyActionRequest {
            op: None,
            action_type: "create_tag".into(),
            domain: Some("work".into()),
            parameters: json!({"label": "v2"}),
            agent: None,
            session: None,
            expected: None,
            request_id: Some("pin-apply-1".into()),
        };
        let mut found = None;
        let mut calls = FunctionCalls::default();
        let ans = apply_found_sql(
            &ctx, &identity, &req, &dir, &mut store, &mut found, &mut calls,
        )
        .unwrap();
        match ans {
            Answer::Enveloped { pins, .. } => assert_eq!(pins["work"].version, 2),
            other => panic!("{other:?}"),
        }
        let query = ActionLogQuery {
            before_seq: None,
            inclusive: false,
            action_id: None,
            object: None,
            action_type: None,
            outcome: None,
            param_intent_key: None,
        };
        let logged = ont_sql::Store::open(&dir)
            .unwrap()
            .snapshot("work")
            .unwrap()
            .action_log_page(&query, 1)
            .unwrap();
        assert_eq!(logged[0].schema_version, 2);

        // Install v3 between open (now cached at v2) and batch store.write.
        install(3);
        let breq = ApplyBatchRequest {
            op: None,
            domain: Some("work".into()),
            request_id: "pin-batch-1".into(),
            agent: None,
            session: None,
            actions: vec![BatchItem {
                action_type: "create_tag".into(),
                parameters: json!({"label": "v3"}),
                expected: None,
                request_id: "i-1".into(),
            }],
        };
        let mut bfound = BatchFound::default();
        let bans = batch_found_sql(&ctx, &identity, &breq, &dir, &mut store, &mut bfound).unwrap();
        match bans {
            Answer::Enveloped { pins, .. } => assert_eq!(pins["work"].version, 3),
            other => panic!("{other:?}"),
        }
        let logged = ont_sql::Store::open(&dir)
            .unwrap()
            .snapshot("work")
            .unwrap()
            .action_log_page(&query, 1)
            .unwrap();
        assert_eq!(logged[0].schema_version, 3);
    }
}
