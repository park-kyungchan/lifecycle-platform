//! `search`: the current heads of one object type that match a filter.
//!
//! Request: `{"op":"search","object_type":T,"where":F,"limit":N,
//! "continuation":C}` with `F` one of `{"eq":[p,v]}`, `ne`, `lt`, `le`, `gt`,
//! `ge`, `{"in":[p,[v,..]]}`, `{"prefix":[p,"text"]}`, `{"unresolved":p}`,
//! or `{"all":[F,..]}`, `{"any":[F,..]}`, `{"none":[F,..]}`.
//!
//! Admission is the one of `get` (the `Authority` admits each object); a
//! type the principal may not read answers exactly as a type that does not
//! exist (`unavailable`), and hidden objects are not counted. A comparison
//! on a property that is not in `value` state is unknown (three-valued
//! logic): such an object is excluded and counted in `unresolved_excluded`.
//! At most 10,000 admitted candidate heads are scanned per request, else `result_too_large`;
//! retracted heads are never scanned.
use crate::around::AroundSource;
use crate::get::OneObject;
use crate::principal::Principal;
use crate::refusal::st;
use crate::store_types::{CandidateCondition, SchemaHead};
use crate::{Answer, Context, Failure, Refusal, internal};
use ont_core::schema::{InterfaceDef, PropertyType, ScalarType, Schema};
use ont_core::{Id, Knowledge, Object, Output, Query, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// Admitted candidate heads scanned per request.
pub const SCAN_LIMIT: usize = 10_000;
pub const DEFAULT_LIMIT: u64 = 100;
pub const MAX_LIMIT: u64 = 1_000;
/// Most leaf conditions in one filter, and the deepest nesting.
const MAX_LEAVES: usize = 64;
const MAX_DEPTH: usize = 8;
const MAX_IN_VALUES: usize = 100;
const CONTINUATION_PREFIX: &str = "c1:";
/// The continuation of a search over an interface: the interface, the type
/// and the key of the last row (read.md R105).
const INTERFACE_CONTINUATION_PREFIX: &str = "i1:";

/// One filter node.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Filter {
    Eq(String, Value),
    Ne(String, Value),
    In(String, Vec<Value>),
    Lt(String, Value),
    Le(String, Value),
    Gt(String, Value),
    Ge(String, Value),
    Prefix(String, Value),
    Unresolved(String),
    All(Vec<Filter>),
    Any(Vec<Filter>),
    #[serde(rename = "none")]
    NoneOf(Vec<Filter>),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchRequest {
    #[serde(default)]
    pub op: Option<String>,
    pub object_type: String,
    #[serde(rename = "where", default)]
    pub filter: Option<Filter>,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub continuation: Option<String>,
}
impl SearchRequest {
    /// Parse the strict request (at most `MAX_REQUEST` bytes; an `op`, when
    /// present, must be `search`).
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        let value: Value = crate::cli::parse_request(bytes)?;
        if value
            .get("op")
            .and_then(Value::as_str)
            .is_some_and(|op| op != "search")
        {
            return Err(Refusal::input(
                "invalid_request",
                "/op",
                "use search for op search, around for search_around, aggregate for aggregate",
            ));
        }
        let req: Self = crate::cli::parse_request(bytes)?;
        Ok(req)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tri {
    True,
    False,
    Unknown,
}
impl Tri {
    fn from(b: bool) -> Self {
        if b { Self::True } else { Self::False }
    }
    fn not(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            Self::Unknown => Self::Unknown,
        }
    }
}

/// The sorted declared property names of `object_type` (or `interface`, when
/// an interface is searched).
pub(crate) fn declared_properties(
    set: &ont_core::schema::SchemaSet,
    object_type: &str,
    interface: Option<&InterfaceDef>,
) -> Vec<String> {
    match interface {
        Some(interface) => interface.properties.keys().cloned().collect(),
        None => set
            .properties(object_type)
            .map(|props| props.keys().cloned().collect())
            .unwrap_or_default(),
    }
}

/// Hint naming the declared properties of a type or interface for
/// `undeclared_property` refusals.
pub(crate) fn declared_properties_hint(props: &[String]) -> String {
    if props.is_empty() {
        "This type declares no properties; check ont describe.".to_string()
    } else {
        format!("Declared properties: {}", props.join(", "))
    }
}

fn refuse_property(code: &'static str, _property: &str) -> Failure {
    Refusal::input(
        code,
        "/where",
        match code {
            "undeclared_property" => {
                "filter property must be declared on the requested object type"
            }
            "invalid_filter_operator" => {
                "ordering requires string, integer, timestamp or date; prefix requires string"
            }
            "wrong_value_type" => {
                "filter value must satisfy the declared property type; prefix requires a string"
            }
            _ => "a valid declared property filter",
        },
    )
    .into()
}

/// The scalar a property type reduces to (through value types), if any.
fn base_of(schema: &Schema, ty: &PropertyType) -> Option<ScalarType> {
    match ty {
        PropertyType::Scalar(s) => Some(*s),
        PropertyType::ValueType(r) => schema.value_types.get(&r.value_type).map(|d| d.base),
        _ => None,
    }
}

/// Check every leaf against the declared properties of the type; collect the
/// properties that comparisons use.
struct Checker<'a> {
    set: &'a ont_core::schema::SchemaSet,
    schema: &'a Schema,
    /// The type whose declarations judge a value: the requested type, or for
    /// an interface one type that implements it (each declares every
    /// property of the interface with its type).
    object_type: &'a str,
    /// The interface requested, whose properties alone a filter may name.
    interface: Option<&'a InterfaceDef>,
    leaves: usize,
    used: BTreeSet<String>,
}
impl Checker<'_> {
    fn walk(&mut self, f: &Filter, depth: usize) -> Result<(), Failure> {
        if depth > MAX_DEPTH {
            return Err(Refusal::input(
                "filter_too_large",
                "/where",
                "filter depth at most 8 (root depth 0)",
            )
            .into());
        }
        match f {
            Filter::All(v) | Filter::Any(v) | Filter::NoneOf(v) => {
                for child in v {
                    self.walk(child, depth + 1)?;
                }
                Ok(())
            }
            Filter::Unresolved(p) => {
                self.leaf()?;
                self.declared(p).map(|_| ())
            }
            Filter::Eq(p, v) | Filter::Ne(p, v) => {
                self.leaf()?;
                self.comparison(p, std::slice::from_ref(v), Op::Equality)
            }
            Filter::In(p, vs) => {
                self.leaf()?;
                if vs.len() > MAX_IN_VALUES {
                    return Err(Refusal::input(
                        "filter_too_large",
                        "/where",
                        "at most 100 values in an in filter",
                    )
                    .into());
                }
                self.comparison(p, vs, Op::Equality)
            }
            Filter::Lt(p, v) | Filter::Le(p, v) | Filter::Gt(p, v) | Filter::Ge(p, v) => {
                self.leaf()?;
                self.comparison(p, std::slice::from_ref(v), Op::Ordering)
            }
            Filter::Prefix(p, v) => {
                self.leaf()?;
                self.comparison(p, std::slice::from_ref(v), Op::Prefix)
            }
        }
    }
    fn leaf(&mut self) -> Result<(), Failure> {
        self.leaves += 1;
        if self.leaves > MAX_LEAVES {
            return Err(
                Refusal::input("filter_too_large", "/where", "at most 64 leaf conditions").into(),
            );
        }
        Ok(())
    }
    fn declared(&self, property: &str) -> Result<&PropertyType, Failure> {
        let ty = match self.interface {
            Some(interface) => interface.properties.get(property).map(|p| &p.ty),
            None => self
                .set
                .properties(self.object_type)
                .and_then(|props| props.get(property))
                .map(|p| &p.ty),
        };
        ty.ok_or_else(|| {
            let props = declared_properties(self.set, self.object_type, self.interface);
            Refusal::input(
                "undeclared_property",
                "/where",
                "filter property must be declared on the requested object type",
            )
            .with("hint", json!(declared_properties_hint(&props)))
            .into()
        })
    }
    fn comparison(&mut self, property: &str, values: &[Value], op: Op) -> Result<(), Failure> {
        if property == "$key" {
            for value in values {
                if !value.is_string() {
                    return Err(refuse_property("wrong_value_type", property));
                }
            }
            return Ok(());
        }
        let def_ty = self.declared(property)?;
        let base = base_of(self.schema, def_ty);
        let allowed = match op {
            Op::Equality => true,
            Op::Ordering => matches!(
                base,
                Some(
                    ScalarType::String
                        | ScalarType::Integer
                        | ScalarType::Timestamp
                        | ScalarType::Date
                )
            ),
            Op::Prefix => base == Some(ScalarType::String),
        };
        if !allowed {
            return Err(refuse_property("invalid_filter_operator", property));
        }
        for value in values {
            if op == Op::Prefix && !value.is_string() {
                return Err(refuse_property("wrong_value_type", property));
            }
            // The ingest rule decides the type: every other property is
            // `missing`, so only this value is checked.
            let mut fields: BTreeMap<String, Knowledge> = self
                .set
                .properties(self.object_type)
                .map(|p| p.keys().map(|k| (k.clone(), Knowledge::Missing)).collect())
                .unwrap_or_default();
            fields.insert(property.to_string(), Knowledge::Value(value.clone()));
            if let Err(v) = self.set.validate_fields(self.object_type, &fields)
                && v.code == ont_core::schema::codes::WRONG_VALUE_TYPE
            {
                if matches!(def_ty, PropertyType::Ref(_)) && value.is_string() {
                    return Err(Refusal::input("wrong_value_type", "/where",
                        "filter value must satisfy the declared property type; prefix requires a string")
                        .with("hint", json!("A reference filter takes the full Id object with object_type, namespace and native_key; search on the referenced type returns it."))
                        .into());
                }
                return Err(refuse_property("wrong_value_type", property));
            }
        }
        self.used.insert(property.to_string());
        Ok(())
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Equality,
    Ordering,
    Prefix,
}

fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let wide = |n: &serde_json::Number| {
                n.as_i64()
                    .map(i128::from)
                    .or_else(|| n.as_u64().map(i128::from))
            };
            Some(wide(x)?.cmp(&wide(y)?))
        }
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) fn eval(f: &Filter, fields: &BTreeMap<String, Knowledge>) -> Tri {
    eval_with_key(f, fields, &BTreeSet::new(), None)
}

/// Evaluate `f` with the properties in `nulls` known to hold no value
/// (`specs/ont/read-sql.md` R11: a comparison of one is false, `ne` and
/// `unresolved` are true) and the object's native key bound to the virtual
/// property `"$key"` (`specs/ont/read-sql.md` R47).
pub(crate) fn eval_with_key(
    f: &Filter,
    fields: &BTreeMap<String, Knowledge>,
    nulls: &BTreeSet<String>,
    key: Option<&str>,
) -> Tri {
    if let Some(p) = leaf_property(f)
        && nulls.contains(p)
    {
        return Tri::from(matches!(f, Filter::Ne(..) | Filter::Unresolved(_)));
    }
    let key_val = key.map(|k| Value::String(k.to_string()));
    let value_of = |p: &str| -> Option<&Value> {
        if p == "$key" {
            return key_val.as_ref();
        }
        match fields.get(p) {
            Some(Knowledge::Value(v)) => Some(v),
            _ => None,
        }
    };
    let order = |p: &String, v: &Value, ok: fn(Ordering) -> bool| match value_of(p) {
        None => Tri::Unknown,
        Some(have) => Tri::from(compare(have, v).is_some_and(ok)),
    };
    match f {
        Filter::Eq(p, v) => value_of(p).map_or(Tri::Unknown, |have| Tri::from(have == v)),
        Filter::Ne(p, v) => value_of(p).map_or(Tri::Unknown, |have| Tri::from(have != v)),
        Filter::In(p, vs) => value_of(p).map_or(Tri::Unknown, |have| Tri::from(vs.contains(have))),
        Filter::Lt(p, v) => order(p, v, |o| o == Ordering::Less),
        Filter::Le(p, v) => order(p, v, |o| o != Ordering::Greater),
        Filter::Gt(p, v) => order(p, v, |o| o == Ordering::Greater),
        Filter::Ge(p, v) => order(p, v, |o| o != Ordering::Less),
        Filter::Prefix(p, v) => match (value_of(p), v.as_str()) {
            (None, _) => Tri::Unknown,
            (Some(have), Some(prefix)) => {
                Tri::from(have.as_str().is_some_and(|s| s.starts_with(prefix)))
            }
            (Some(_), None) => Tri::False,
        },
        Filter::Unresolved(p) => Tri::from(value_of(p).is_none()),
        Filter::All(v) => {
            let mut out = Tri::True;
            for child in v {
                match eval_with_key(child, fields, nulls, key) {
                    Tri::False => return Tri::False,
                    Tri::Unknown => out = Tri::Unknown,
                    Tri::True => {}
                }
            }
            out
        }
        Filter::Any(v) => {
            let mut out = Tri::False;
            for child in v {
                match eval_with_key(child, fields, nulls, key) {
                    Tri::True => return Tri::True,
                    Tri::Unknown => out = Tri::Unknown,
                    Tri::False => {}
                }
            }
            out
        }
        Filter::NoneOf(v) => eval_with_key(&Filter::Any(v.clone()), fields, nulls, key).not(),
    }
}

/// Whether `f` contains any `Filter::Unresolved` leaf anywhere in its tree.
pub(crate) fn filter_has_unresolved(f: &Filter) -> bool {
    match f {
        Filter::Unresolved(_) => true,
        Filter::All(v) | Filter::Any(v) | Filter::NoneOf(v) => v.iter().any(filter_has_unresolved),
        _ => false,
    }
}

/// Collect every declared property referenced by any leaf of `f` (including
/// `Filter::Unresolved`, excluding virtual `"$key"`), keeping comparison-only
/// `Checker::used` unchanged.
fn collect_filter_props(f: &Filter, out: &mut BTreeSet<String>) {
    match f {
        Filter::All(v) | Filter::Any(v) | Filter::NoneOf(v) => {
            for child in v {
                collect_filter_props(child, out);
            }
        }
        Filter::Eq(p, _)
        | Filter::Ne(p, _)
        | Filter::In(p, _)
        | Filter::Lt(p, _)
        | Filter::Le(p, _)
        | Filter::Gt(p, _)
        | Filter::Ge(p, _)
        | Filter::Prefix(p, _)
        | Filter::Unresolved(p) => {
            if p != "$key" {
                out.insert(p.clone());
            }
        }
    }
}

/// The property a leaf filter reads; `None` for `all`, `any` and `none`.
fn leaf_property(f: &Filter) -> Option<&String> {
    match f {
        Filter::Eq(p, _)
        | Filter::Ne(p, _)
        | Filter::In(p, _)
        | Filter::Lt(p, _)
        | Filter::Le(p, _)
        | Filter::Gt(p, _)
        | Filter::Ge(p, _)
        | Filter::Prefix(p, _)
        | Filter::Unresolved(p) => Some(p),
        Filter::All(_) | Filter::Any(_) | Filter::NoneOf(_) => None,
    }
}

/// The properties of a head that are null under R11 of
/// `specs/ont/read-sql.md`: the properties its own Ontology-owned type
/// declares optional that are not members of its fields.
pub(crate) fn null_properties(
    ty: Option<&ont_core::schema::ObjectType>,
    fields: &BTreeMap<String, Knowledge>,
) -> BTreeSet<String> {
    match ty {
        Some(t) if t.owner == ont_core::schema::Owner::Ontology => t
            .properties
            .iter()
            .filter(|(name, def)| !def.required && !fields.contains_key(*name))
            .map(|(name, _)| name.clone())
            .collect(),
        _ => BTreeSet::new(),
    }
}

/// Refuse a `select` name the type (or interface) does not declare
/// (`specs/ont/read-sql.md` R9), at the first such index.
pub(crate) fn check_select(select: Option<&[String]>, declared: &[String]) -> Result<(), Failure> {
    let Some(names) = select else {
        return Ok(());
    };
    match names.iter().position(|n| !declared.iter().any(|d| d == n)) {
        Some(i) => Err(Refusal::input(
            "undeclared_property",
            &format!("/select/{i}"),
            "select names properties the requested object type or interface declares",
        )
        .with("hint", json!(declared_properties_hint(declared)))
        .into()),
        None => Ok(()),
    }
}

/// Keep in each row's `head.fields` only the members `select` names.
fn apply_select(objects: &mut [Value], select: Option<&[String]>) {
    let Some(names) = select else {
        return;
    };
    for row in objects {
        if let Some(Value::Object(fields)) = row.get_mut("head").and_then(|h| h.get_mut("fields")) {
            fields.retain(|name, _| names.iter().any(|n| n == name));
        }
    }
}

fn encode_continuation(key: &str) -> String {
    let hex: String = key.bytes().map(|b| format!("{b:02x}")).collect();
    format!("{CONTINUATION_PREFIX}{hex}")
}
fn decode_continuation(token: &str) -> Option<String> {
    let hex = token.strip_prefix(CONTINUATION_PREFIX)?;
    if hex.is_empty() || hex.len() % 2 != 0 || !hex.is_ascii() {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect();
    String::from_utf8(bytes?).ok()
}

pub(crate) fn check_filter(
    set: &ont_core::schema::SchemaSet,
    object_type: &str,
    filter: Option<&Filter>,
) -> Result<BTreeSet<String>, Failure> {
    let mut checker = checker_for(set, object_type).ok_or_else(unavailable)?;
    if let Some(f) = filter {
        checker.walk(f, 0)?;
    }
    Ok(checker.used)
}

/// The filter checker of an object type or of an interface that one type
/// implements; `None` for any other name.
fn checker_for<'a>(set: &'a ont_core::schema::SchemaSet, name: &'a str) -> Option<Checker<'a>> {
    if let Some(schema) = set.schema_of(name) {
        return Some(Checker {
            set,
            schema,
            object_type: name,
            interface: None,
            leaves: 0,
            used: BTreeSet::new(),
        });
    }
    let schema = set.schema_of_interface(name)?;
    let judge = schema.implementers(name).into_iter().next()?;
    Some(Checker {
        set,
        schema,
        object_type: judge,
        interface: schema.interfaces.get(name),
        leaves: 0,
        used: BTreeSet::new(),
    })
}

/// The implementing types of the interface `name` the principal reads, in
/// byte order; empty for a name that is no interface.
pub(crate) fn readable_implementers(
    set: &ont_core::schema::SchemaSet,
    principal: &Principal,
    name: &str,
) -> Vec<String> {
    let Some(schema) = set.schema_of_interface(name) else {
        return Vec::new();
    };
    let readable = principal.view().read_types(&schema.domain);
    schema
        .implementers(name)
        .into_iter()
        .filter(|t| readable.contains(*t))
        .cloned()
        .collect()
}

/// Select a necessary equality leaf (preferring `"$key"` for O(1) lookup,
/// otherwise the first equality leaf); disjunction/negation cannot supply one.
/// Tracks whether the root filter contains any `unresolved` clause.
pub(crate) fn candidate_condition(
    filter: Option<&Filter>,
    used: &BTreeSet<String>,
) -> Option<CandidateCondition> {
    let root = filter?;
    let has_unresolved = filter_has_unresolved(root);
    fn find_key_leaf(f: &Filter) -> Option<(String, Vec<Value>)> {
        match f {
            Filter::Eq(p, v) if p == "$key" => Some((p.clone(), vec![v.clone()])),
            Filter::In(p, vs) if p == "$key" => Some((p.clone(), vs.clone())),
            Filter::All(fs) => fs.iter().find_map(find_key_leaf),
            _ => None,
        }
    }
    fn collect_necessary(f: &Filter, out: &mut Vec<(String, Vec<Value>)>) {
        match f {
            Filter::Eq(p, v) if p != "$key" => out.push((p.clone(), vec![v.clone()])),
            Filter::In(p, vs) if p != "$key" => out.push((p.clone(), vs.clone())),
            Filter::All(fs) => {
                for child in fs {
                    collect_necessary(child, out);
                }
            }
            _ => {}
        }
    }
    let mut necessary = Vec::new();
    collect_necessary(root, &mut necessary);
    let (property, values) = find_key_leaf(root).or_else(|| necessary.first().cloned())?;
    Some(CandidateCondition {
        property,
        values,
        used: used.clone(),
        absent: true,
        has_unresolved,
        fit: false,
        narrow: false,
        necessary,
    })
}

/// The `lt`, `le`, `gt` and `ge` leaves reachable through `all` nodes (`read-sql.md` R32).
pub(crate) fn range_leaves(filter: Option<&Filter>) -> Vec<&Filter> {
    match filter {
        Some(f @ (Filter::Lt(..) | Filter::Le(..) | Filter::Gt(..) | Filter::Ge(..))) => vec![f],
        Some(Filter::All(fs)) => fs.iter().flat_map(|f| range_leaves(Some(f))).collect(),
        _ => Vec::new(),
    }
}

fn unavailable() -> Failure {
    Refusal::new(ont_core::Error::Unavailable.code()).into()
}

pub(crate) fn read_scopes(principal: &Principal, ty: &str) -> Vec<ont_core::Scope> {
    principal
        .view()
        .entries
        .iter()
        .filter(|e| e.read.contains(ty))
        .map(|e| e.scope.clone())
        .collect()
}

pub fn search(ctx: &Context, req: &SearchRequest) -> Result<Answer, Failure> {
    crate::sql::search_req(ctx, req, &ctx.store)
}

pub(crate) fn read_search(
    ctx: &Context,
    req: &SearchRequest,
    limit: usize,
    scan_limit: usize,
    tx: &dyn AroundSource,
    principal: &Principal,
) -> Result<Answer, Failure> {
    read_search_selected_inner(ctx, req, None, limit, scan_limit, tx, principal, false)
}

/// `read_search` with the `select` of the second store core
/// (`specs/ont/read-sql.md` R9) and `narrow` candidate filtering (R6): its
/// names are checked after the type is admitted and the filter checked, before
/// the continuation is decoded.
pub(crate) fn read_search_selected(
    ctx: &Context,
    req: &SearchRequest,
    select: Option<&[String]>,
    limit: usize,
    scan_limit: usize,
    tx: &dyn AroundSource,
    principal: &Principal,
) -> Result<Answer, Failure> {
    read_search_selected_inner(ctx, req, select, limit, scan_limit, tx, principal, true)
}

#[allow(clippy::too_many_arguments)]
fn read_search_selected_inner(
    ctx: &Context,
    req: &SearchRequest,
    select: Option<&[String]>,
    limit: usize,
    scan_limit: usize,
    tx: &dyn AroundSource,
    principal: &Principal,
    narrow: bool,
) -> Result<Answer, Failure> {
    let set = tx.schema_set();
    let revision = principal.revision()?;
    if set.schema_of(&req.object_type).is_none()
        && let Some(schema) = set.schema_of_interface(&req.object_type)
    {
        return read_interface_search(
            ctx, req, select, limit, scan_limit, tx, principal, schema, narrow,
        );
    }
    // A type that does not exist and one the principal may not read look the
    // same, before anything else about the request is judged.
    let Some(schema) = set.schema_of(&req.object_type) else {
        return Err(unavailable());
    };
    if !principal
        .view()
        .read_types(&schema.domain)
        .contains(&req.object_type)
    {
        return Err(unavailable());
    }
    let mut checker = Checker {
        set,
        schema,
        object_type: &req.object_type,
        interface: None,
        leaves: 0,
        used: BTreeSet::new(),
    };
    if let Some(f) = &req.filter {
        checker.walk(f, 0)?;
    }
    let used = checker.used;
    let declared = declared_properties(set, &req.object_type, None);
    check_select(select, &declared)?;
    let after = match &req.continuation {
        None => None,
        Some(token) => {
            let key = decode_continuation(token)
                .ok_or_else(|| Failure::from(Refusal::input("invalid_continuation", "/continuation", "c1: followed by nonempty ASCII pairs of hexadecimal digits (a pair may start with '+'), decoding to UTF-8; use the previous result continuation")))?;
            Some(Id {
                object_type: req.object_type.clone(),
                namespace: schema.namespace.clone(),
                native_key: key,
            })
        }
    };
    let condition = candidate_condition(req.filter.as_ref(), &used).map(|c| {
        if narrow && c.property != "$key" {
            CandidateCondition { narrow: true, ..c }
        } else {
            c
        }
    });
    let admission = principal
        .authority()
        .admit(principal.session())
        .map_err(|_| Failure::Internal(internal!("authority_failure")))?;
    let mut page = Page {
        ctx,
        tx,
        admission: &admission,
        revision,
        filter: req.filter.as_ref(),
        condition: condition.as_ref(),
        used: &used,
        limit,
        scan_limit,
        basis: Basis::default(),
        objects: Vec::new(),
    };
    let more = page.scan(
        &req.object_type,
        after,
        &read_scopes(principal, &req.object_type),
    )?;
    let continuation = more
        .then(|| {
            page.objects
                .last()
                .and_then(|o| o["id"]["native_key"].as_str())
                .map(encode_continuation)
        })
        .flatten();
    let Page {
        basis, mut objects, ..
    } = page;
    apply_select(&mut objects, select);
    Ok(answer(set, schema, revision, objects, basis, continuation))
}

fn answer(
    set: &ont_core::schema::SchemaSet,
    schema: &Schema,
    revision: u64,
    objects: Vec<Value>,
    basis: Basis,
    continuation: Option<String>,
) -> Answer {
    let qualified = basis.stale == 0
        && basis.partial == 0
        && basis.unresolved_excluded == 0
        && !basis.used_unresolved
        && basis.oversized_excluded == 0;
    let pins: BTreeMap<_, _> = set
        .pin(&schema.domain)
        .map(|p| (schema.domain.clone(), p.clone()))
        .into_iter()
        .collect();
    Answer::Enveloped {
        pins,
        revision,
        result: json!({
            "kind":"object_set",
            "objects":objects,
            "basis":{
                "scanned":basis.scanned,
                "matched":basis.matched,
                "unresolved_excluded":basis.unresolved_excluded,
                "oversized_excluded":basis.oversized_excluded,
                "stale":basis.stale,
                "partial":basis.partial,
                "qualified":qualified,
                "stale_sources":basis.stale_sources.into_iter().collect::<Vec<_>>()
            },
            "continuation":continuation
        }),
    }
}

/// The rows of one search, over one object type or the implementing types
/// of an interface: the row limit, the scan budget and the basis count across
/// every type scanned.
struct Page<'a, 'c> {
    ctx: &'a Context,
    tx: &'a dyn AroundSource,
    admission: &'a ont_core::Admission<'c>,
    revision: u64,
    filter: Option<&'a Filter>,
    condition: Option<&'a CandidateCondition>,
    used: &'a BTreeSet<String>,
    limit: usize,
    scan_limit: usize,
    basis: Basis,
    objects: Vec<Value>,
}
impl Page<'_, '_> {
    /// Scan the heads of `object_type` after `after`; `true` when the row
    /// limit is reached and another admitted candidate exists.
    fn scan(
        &mut self,
        object_type: &str,
        after: Option<Id>,
        scopes: &[ont_core::Scope],
    ) -> Result<bool, Failure> {
        let (ctx, tx, admission) = (self.ctx, self.tx, self.admission);
        let ty = tx
            .schema_set()
            .schema_of(object_type)
            .and_then(|s| s.object_types.get(object_type));
        let source = ty.and_then(|t| match &t.owner {
            ont_core::schema::Owner::Source(s) => Some(s.clone()),
            ont_core::schema::Owner::Ontology => None,
        });
        let null_rule = tx.null_rule();
        let basis = &mut self.basis;
        let objects = &mut self.objects;
        let mut cursor = after;
        loop {
            let page_limit = if self.filter.is_none() {
                self.limit
                    .saturating_sub(objects.len())
                    .saturating_add(1)
                    .clamp(1, 256)
            } else {
                256
            };
            if let Some(filter) = self.filter
                && self.condition.is_none_or(|c| c.property != "$key")
                && let Some(projected_props) = {
                    let mut props = self.used.clone();
                    collect_filter_props(filter, &mut props);
                    if let Some(c) = self.condition {
                        if c.property != "$key" {
                            props.insert(c.property.clone());
                        }
                        props.extend(c.used.iter().filter(|p| p.as_str() != "$key").cloned());
                    }
                    (!props.is_empty()).then_some(props)
                }
                && let Some(projected) = st!(tx.candidate_projected(
                    object_type,
                    self.condition,
                    &projected_props,
                    ctx.now,
                    page_limit,
                    cursor.as_ref(),
                    scopes
                ))
            {
                if projected.is_empty() {
                    break;
                }
                let accesses: Vec<_> = projected.iter().map(|p| p.access.clone()).collect();
                let (admitted, mut failed) = crate::around::admit_page(&accesses, |access| {
                    let metadata = Object {
                        id: access.id.clone(),
                        scope: access.scope.clone(),
                        head: String::new(),
                        observations: vec![],
                    };
                    match admission.query(
                        &OneObject(Some(metadata)),
                        Query::Get {
                            id: access.id.clone(),
                        },
                        ctx.now,
                    ) {
                        Ok(Response::Ok {
                            authorization_revision,
                            ..
                        }) => {
                            if authorization_revision != self.revision {
                                Err(Failure::Internal(internal!("authority_generation_changed")))
                            } else {
                                Ok(true)
                            }
                        }
                        Ok(Response::Refused { .. }) | Err(ont_core::Error::Unavailable) => {
                            Ok(false)
                        }
                        _ => Err(Failure::Internal(internal!("authority_failure"))),
                    }
                });
                let room = usize::try_from((self.scan_limit as u64).saturating_sub(basis.scanned))
                    .unwrap_or(usize::MAX);
                let mut skip_false = vec![false; projected.len()];
                let mut wanted = Vec::new();
                let mut accounted = 0usize;
                for (i, item) in projected.iter().enumerate() {
                    if !admitted.get(i).copied().unwrap_or(false) {
                        continue;
                    }
                    if accounted >= room {
                        break;
                    }
                    let nulls = if null_rule {
                        null_properties(ty, &item.fields)
                    } else {
                        BTreeSet::new()
                    };
                    if eval_with_key(
                        filter,
                        &item.fields,
                        &nulls,
                        Some(&item.access.id.native_key),
                    ) == Tri::False
                    {
                        skip_false[i] = true;
                    } else {
                        wanted.push(i);
                    }
                    accounted += 1;
                }
                let mut fetched = if wanted.is_empty() {
                    vec![None; accesses.len()]
                } else {
                    crate::around::prefetch(&accesses, &wanted, |w| tx.heads_after_access(w))
                };
                for (i, item) in projected.into_iter().enumerate() {
                    cursor = Some(item.access.id.clone());
                    let Some(&admit) = admitted.get(i) else {
                        if let Some(e) = failed.take() {
                            return Err(e);
                        }
                        break;
                    };
                    if !admit {
                        continue;
                    }
                    if objects.len() == self.limit {
                        return Ok(true);
                    }
                    if basis.scanned == self.scan_limit as u64 {
                        return Err(Refusal::new("result_too_large").into());
                    }
                    if skip_false[i] {
                        basis.scanned += 1;
                        if ctx.now > item.fresh_until {
                            basis.stale += 1;
                            if let Some(s) = &source {
                                basis
                                    .stale_sources
                                    .insert(format!("{s}: ont index --source {s}"));
                            }
                        }
                        if item.coverage == ont_core::Coverage::Partial {
                            basis.partial += 1;
                        }
                        continue;
                    }
                    let fetched = fetched.get_mut(i).and_then(Option::take);
                    let head = match fetched.unwrap_or_else(|| tx.head_after_access(&item.access)) {
                        Ok(Some(head)) => head,
                        Ok(None) => continue,
                        Err(e) if e.code == ont_core::Error::ObservationTooLarge.code() => {
                            basis.scanned += 1;
                            basis.oversized_excluded += 1;
                            continue;
                        }
                        Err(e) => return Err(crate::refusal::store_err(e)),
                    };
                    let obs = &head.head.observation;
                    let object = Object {
                        id: head.id.clone(),
                        scope: head.scope.clone(),
                        head: obs.revision.clone(),
                        observations: vec![obs.clone()],
                    };
                    let response = admission.query(
                        &OneObject(Some(object)),
                        Query::Get {
                            id: head.id.clone(),
                        },
                        ctx.now,
                    );
                    let view = match response {
                        Ok(Response::Ok {
                            authorization_revision,
                            result: Output::Objects { mut objects },
                        }) if objects.len() == 1 => {
                            if authorization_revision != self.revision {
                                return Err(Failure::Internal(internal!(
                                    "authority_generation_changed"
                                )));
                            }
                            objects.remove(0)
                        }
                        Ok(Response::Refused { .. }) | Err(ont_core::Error::Unavailable) => {
                            continue;
                        }
                        _ => return Err(Failure::Internal(internal!("authority_failure"))),
                    };
                    let Some(observed) = view.observations.into_iter().next() else {
                        return Err(Failure::Internal(internal!("authority_failure")));
                    };
                    basis.scanned += 1;
                    let stale = observed.stale;
                    let partial = obs.coverage == ont_core::Coverage::Partial;
                    if stale {
                        basis.stale += 1;
                        if let Some(s) = &source {
                            basis
                                .stale_sources
                                .insert(format!("{s}: ont index --source {s}"));
                        }
                    }
                    if partial {
                        basis.partial += 1;
                    }
                    let nulls = if null_rule {
                        null_properties(ty, &obs.fields)
                    } else {
                        BTreeSet::new()
                    };
                    let verdict =
                        eval_with_key(filter, &obs.fields, &nulls, Some(&head.id.native_key));
                    if verdict != Tri::False {
                        let used_resolved = self.used.iter().all(|p| {
                            matches!(obs.fields.get(p), Some(Knowledge::Value(_)))
                                || nulls.contains(p)
                        });
                        if !used_resolved {
                            basis.used_unresolved = true;
                        }
                    }
                    match verdict {
                        Tri::False => {}
                        Tri::Unknown => basis.unresolved_excluded += 1,
                        Tri::True => {
                            basis.matched += 1;
                            objects.push(object_json(&head, ty, &observed));
                        }
                    }
                }
                continue;
            }
            let page = st!(tx.candidate_access(
                object_type,
                self.condition,
                ctx.now,
                page_limit,
                cursor.as_ref(),
                scopes
            ));
            if page.is_empty() {
                break;
            }
            // Admit metadata before fetching any observation payload, including
            // the lookahead used to decide continuation or scan overflow: the
            // page's accesses are admitted first, up to the first failure, and
            // the admitted payloads are loaded by one batched call
            // (`specs/ont/read-sql.md` R45), no more of them than the scan
            // bound leaves room for.
            let (admitted, mut failed) = crate::around::admit_page(&page, |access| {
                let metadata = Object {
                    id: access.id.clone(),
                    scope: access.scope.clone(),
                    head: String::new(),
                    observations: vec![],
                };
                match admission.query(
                    &OneObject(Some(metadata)),
                    Query::Get {
                        id: access.id.clone(),
                    },
                    ctx.now,
                ) {
                    Ok(Response::Ok { .. }) => Ok(true),
                    Ok(Response::Refused { .. }) | Err(ont_core::Error::Unavailable) => Ok(false),
                    _ => Err(Failure::Internal(internal!("authority_failure"))),
                }
            });
            let room = usize::try_from((self.scan_limit as u64).saturating_sub(basis.scanned))
                .unwrap_or(usize::MAX);
            let prefetch_limit = if self.filter.is_none() {
                room.min(self.limit.saturating_sub(objects.len()))
            } else {
                room
            };
            let wanted: Vec<usize> = (0..admitted.len())
                .filter(|&i| admitted[i])
                .take(prefetch_limit)
                .collect();
            let mut fetched = crate::around::prefetch(&page, &wanted, |w| tx.heads_after_access(w));
            for (i, access) in page.into_iter().enumerate() {
                cursor = Some(access.id.clone());
                let Some(&admit) = admitted.get(i) else {
                    if let Some(e) = failed.take() {
                        return Err(e);
                    }
                    break;
                };
                // A retracted or refused access is skipped as before.
                if !admit {
                    continue;
                }
                if objects.len() == self.limit {
                    return Ok(true);
                }
                if basis.scanned == self.scan_limit as u64 {
                    return Err(Refusal::new("result_too_large").into());
                }
                let fetched = fetched.get_mut(i).and_then(Option::take);
                let head = match fetched.unwrap_or_else(|| tx.head_after_access(&access)) {
                    Ok(Some(head)) => head,
                    Ok(None) => continue,
                    Err(e) if e.code == ont_core::Error::ObservationTooLarge.code() => {
                        basis.scanned += 1;
                        basis.oversized_excluded += 1;
                        continue;
                    }
                    Err(e) => return Err(crate::refusal::store_err(e)),
                };
                let obs = &head.head.observation;
                let object = Object {
                    id: head.id.clone(),
                    scope: head.scope.clone(),
                    head: obs.revision.clone(),
                    observations: vec![obs.clone()],
                };
                let response = admission.query(
                    &OneObject(Some(object)),
                    Query::Get {
                        id: head.id.clone(),
                    },
                    ctx.now,
                );
                let view = match response {
                    Ok(Response::Ok {
                        authorization_revision,
                        result: Output::Objects { mut objects },
                    }) if objects.len() == 1 => {
                        // The same check as `get`: the answer's generation is the
                        // one the principal was bound under.
                        if authorization_revision != self.revision {
                            return Err(Failure::Internal(internal!(
                                "authority_generation_changed"
                            )));
                        }
                        objects.remove(0)
                    }
                    Ok(Response::Refused { .. }) | Err(ont_core::Error::Unavailable) => continue,
                    _ => return Err(Failure::Internal(internal!("authority_failure"))),
                };
                let Some(observed) = view.observations.into_iter().next() else {
                    return Err(Failure::Internal(internal!("authority_failure")));
                };
                basis.scanned += 1;
                let stale = observed.stale;
                let partial = obs.coverage == ont_core::Coverage::Partial;
                if stale {
                    basis.stale += 1;
                    if let Some(s) = &source {
                        basis
                            .stale_sources
                            .insert(format!("{s}: ont index --source {s}"));
                    }
                }
                if partial {
                    basis.partial += 1;
                }
                let nulls = if null_rule {
                    null_properties(ty, &obs.fields)
                } else {
                    BTreeSet::new()
                };
                let verdict = match self.filter {
                    None => Tri::True,
                    Some(f) => eval_with_key(f, &obs.fields, &nulls, Some(&head.id.native_key)),
                };
                if verdict != Tri::False {
                    let used_resolved = self.used.iter().all(|p| {
                        matches!(obs.fields.get(p), Some(Knowledge::Value(_))) || nulls.contains(p)
                    });
                    if !used_resolved {
                        basis.used_unresolved = true;
                    }
                }
                match verdict {
                    Tri::False => {}
                    Tri::Unknown => basis.unresolved_excluded += 1,
                    Tri::True => {
                        basis.matched += 1;
                        objects.push(object_json(&head, ty, &observed));
                    }
                }
            }
        }
        Ok(false)
    }
}

fn hex(text: &str) -> String {
    text.bytes().map(|b| format!("{b:02x}")).collect()
}
fn unhex(hex: &str) -> Option<String> {
    if hex.is_empty() || !hex.len().is_multiple_of(2) || !hex.is_ascii() {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect();
    String::from_utf8(bytes?).ok()
}
/// `i1:<interface>:<type>:<key>`, each part in hexadecimal.
fn encode_interface_continuation(interface: &str, object_type: &str, key: &str) -> String {
    format!(
        "{INTERFACE_CONTINUATION_PREFIX}{}:{}:{}",
        hex(interface),
        hex(object_type),
        hex(key)
    )
}
fn decode_interface_continuation(token: &str) -> Option<(String, String, String)> {
    let mut parts = token
        .strip_prefix(INTERFACE_CONTINUATION_PREFIX)?
        .split(':');
    let (interface, object_type, key) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    Some((unhex(interface)?, unhex(object_type)?, unhex(key)?))
}

/// A search whose `object_type` names an interface (read.md R105): the heads
/// of the implementing types the principal reads, type after type in byte
/// order, under one row limit, one scan budget and one basis.
#[allow(clippy::too_many_arguments)]
fn read_interface_search(
    ctx: &Context,
    req: &SearchRequest,
    select: Option<&[String]>,
    limit: usize,
    scan_limit: usize,
    tx: &dyn AroundSource,
    principal: &Principal,
    schema: &Schema,
    narrow: bool,
) -> Result<Answer, Failure> {
    let set = tx.schema_set();
    let revision = principal.revision()?;
    // An interface none of whose implementing types the principal reads looks
    // like a type that does not exist.
    let types = readable_implementers(set, principal, &req.object_type);
    if types.is_empty() {
        return Err(unavailable());
    }
    let mut checker = checker_for(set, &req.object_type).ok_or_else(unavailable)?;
    if let Some(f) = &req.filter {
        checker.walk(f, 0)?;
    }
    let used = checker.used;
    let declared = declared_properties(
        set,
        &req.object_type,
        schema.interfaces.get(&req.object_type),
    );
    check_select(select, &declared)?;
    let resume = match &req.continuation {
        None => None,
        Some(token) => Some(
            decode_interface_continuation(token)
                .filter(|(interface, object_type, _)| {
                    interface == &req.object_type
                        && schema.implements(object_type, &req.object_type)
                })
                .map(|(_, object_type, key)| (object_type, key))
                .ok_or_else(|| {
                    Failure::from(Refusal::input(
                        "invalid_continuation",
                        "/continuation",
                        "the continuation of the previous result of this interface's search",
                    ))
                })?,
        ),
    };
    let condition = candidate_condition(req.filter.as_ref(), &used).map(|c| {
        if narrow && c.property != "$key" {
            CandidateCondition { narrow: true, ..c }
        } else {
            c
        }
    });
    let admission = principal
        .authority()
        .admit(principal.session())
        .map_err(|_| Failure::Internal(internal!("authority_failure")))?;
    let mut page = Page {
        ctx,
        tx,
        admission: &admission,
        revision,
        filter: req.filter.as_ref(),
        condition: condition.as_ref(),
        used: &used,
        limit,
        scan_limit,
        basis: Basis::default(),
        objects: Vec::new(),
    };
    let mut more = false;
    for object_type in &types {
        let after = match &resume {
            Some((t, _)) if object_type < t => continue,
            Some((t, key)) if object_type == t => Some(Id {
                object_type: object_type.clone(),
                namespace: schema.namespace.clone(),
                native_key: key.clone(),
            }),
            _ => None,
        };
        if page.scan(object_type, after, &read_scopes(principal, object_type))? {
            more = true;
            break;
        }
    }
    let continuation = more
        .then(|| {
            page.objects.last().and_then(|o| {
                Some(encode_interface_continuation(
                    &req.object_type,
                    o["id"]["object_type"].as_str()?,
                    o["id"]["native_key"].as_str()?,
                ))
            })
        })
        .flatten();
    let Page {
        basis, mut objects, ..
    } = page;
    apply_select(&mut objects, select);
    Ok(answer(set, schema, revision, objects, basis, continuation))
}

#[derive(Default)]
struct Basis {
    scanned: u64,
    matched: u64,
    oversized_excluded: u64,
    unresolved_excluded: u64,
    stale: u64,
    partial: u64,
    used_unresolved: bool,
    stale_sources: BTreeSet<String>,
}

pub(crate) fn object_json(
    head: &SchemaHead,
    ty: Option<&ont_core::schema::ObjectType>,
    observed: &ont_core::Observed,
) -> Value {
    let obs = &head.head.observation;
    let title = ty
        .and_then(|t| t.title.as_ref())
        .and_then(|p| obs.fields.get(p))
        .and_then(|k| match k {
            Knowledge::Value(Value::String(s)) => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_else(|| head.id.native_key.clone());
    json!({
        "id": head.id,
        "title": title,
        "head": observed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ont_core::Scope;

    #[test]
    fn continuation_round_trips_and_refuses_garbage() {
        let token = encode_continuation("task-é/1");
        assert_eq!(decode_continuation(&token).as_deref(), Some("task-é/1"));
        for bad in ["", "c1:", "c1:zz", "c1:abc", "x1:6161", "c1:ff"] {
            assert_eq!(decode_continuation(bad), None, "{bad}");
        }
    }

    #[test]
    fn three_valued_combinators() {
        let mut fields = BTreeMap::new();
        fields.insert("a".to_string(), Knowledge::Value(json!(5)));
        fields.insert("b".to_string(), Knowledge::Missing);
        let eq_a = Filter::Eq("a".into(), json!(5));
        let eq_b = Filter::Eq("b".into(), json!(1));
        assert!(eval(&eq_a, &fields) == Tri::True);
        assert!(eval(&eq_b, &fields) == Tri::Unknown);
        assert!(eval(&Filter::All(vec![eq_a.clone(), eq_b.clone()]), &fields) == Tri::Unknown);
        assert!(eval(&Filter::Any(vec![eq_a.clone(), eq_b.clone()]), &fields) == Tri::True);
        assert!(eval(&Filter::NoneOf(vec![eq_b.clone()]), &fields) == Tri::Unknown);
        assert!(eval(&Filter::NoneOf(vec![eq_a]), &fields) == Tri::False);
        assert!(eval(&Filter::Unresolved("b".into()), &fields) == Tri::True);
        assert!(eval(&Filter::Unresolved("a".into()), &fields) == Tri::False);
    }

    struct ProjectedProbe {
        set: ont_core::schema::SchemaSet,
        heads: Vec<(Id, Scope, BTreeMap<String, Knowledge>)>,
        project: bool,
        requested_props: std::cell::RefCell<Vec<BTreeSet<String>>>,
    }

    impl ProjectedProbe {
        fn new(heads: Vec<(Id, Scope, BTreeMap<String, Knowledge>)>, project: bool) -> Self {
            let schema = json!({
                "format": "ontology-schema/v1",
                "domain": "test",
                "version": 1,
                "namespace": {"instance": "test", "account": "root"},
                "scope_keys": ["tenant"],
                "object_types": {
                    "item": {
                        "owner": "ontology",
                        "primary_key": {"from": "$action_id"},
                        "properties": {
                            "status": {"type": "string", "required": true},
                            "owner": {"type": "string", "required": false},
                            "priority": {"type": "integer", "required": false}
                        }
                    }
                },
                "grants": [{
                    "principal": "agent",
                    "scope": {"tenant": "public"},
                    "read": ["item"],
                    "derive": [],
                    "actions": []
                }]
            });
            let checked = ont_core::schema::Schema::check_bytes(
                &serde_json::to_vec(&schema).unwrap(),
                &BTreeSet::new(),
            )
            .unwrap();
            let set = ont_core::schema::SchemaSet::new(vec![checked]).unwrap();
            Self {
                set,
                heads,
                project,
                requested_props: std::cell::RefCell::new(Vec::new()),
            }
        }

        fn schema_head(&self, id: &Id) -> Option<crate::store_types::SchemaHead> {
            let (_, scope, fields) = self.heads.iter().find(|(h, _, _)| h == id)?;
            let obs = ont_core::Observation {
                revision: "r0".into(),
                source_revision: "s0".into(),
                observed_at: 1,
                fresh_until: 1000,
                change: ont_core::Change::Initial,
                supersedes: None,
                coverage: ont_core::Coverage::Complete,
                fields: fields.clone(),
                lineage: ont_core::Lineage {
                    artifact_sha256: "a".repeat(64),
                    pointer: "/probe".into(),
                },
            };
            let pin = self.set.pin("test").unwrap().clone();
            Some(crate::store_types::SchemaHead {
                id: id.clone(),
                scope: scope.clone(),
                head: crate::store_types::SchemaObservation {
                    observation: obs,
                    ingested_at: 1,
                    schema_pin: pin.clone(),
                },
                retracted: false,
                schema_pin: pin,
            })
        }
    }

    impl AroundSource for ProjectedProbe {
        fn schema_set(&self) -> &ont_core::schema::SchemaSet {
            &self.set
        }
        fn head_access(
            &self,
            id: &Id,
        ) -> Result<Option<crate::store_types::HeadAccess>, crate::store_types::StoreRefusal>
        {
            Ok(self
                .heads
                .iter()
                .find(|(h, _, _)| h == id)
                .map(|(h, s, _)| crate::store_types::HeadAccess {
                    id: h.clone(),
                    scope: s.clone(),
                    retracted: false,
                }))
        }
        fn candidate_access(
            &self,
            _ty: &str,
            _condition: Option<&CandidateCondition>,
            _now: u64,
            limit: usize,
            after: Option<&Id>,
            _scopes: &[ont_core::Scope],
        ) -> Result<Vec<crate::store_types::HeadAccess>, crate::store_types::StoreRefusal> {
            Ok(self
                .heads
                .iter()
                .filter(|(h, _, _)| after.is_none_or(|a| h.native_key > a.native_key))
                .take(limit)
                .map(|(h, s, _)| crate::store_types::HeadAccess {
                    id: h.clone(),
                    scope: s.clone(),
                    retracted: false,
                })
                .collect())
        }
        fn candidate_projected(
            &self,
            _ty: &str,
            _condition: Option<&CandidateCondition>,
            used: &BTreeSet<String>,
            _now: u64,
            limit: usize,
            after: Option<&Id>,
            _scopes: &[ont_core::Scope],
        ) -> Result<Option<Vec<crate::around::ProjectedCandidate>>, crate::store_types::StoreRefusal>
        {
            if !self.project {
                return Ok(None);
            }
            self.requested_props.borrow_mut().push(used.clone());
            Ok(Some(
                self.heads
                    .iter()
                    .filter(|(h, _, _)| after.is_none_or(|a| h.native_key > a.native_key))
                    .take(limit)
                    .map(|(h, s, fields)| {
                        let projected = fields
                            .iter()
                            .filter(|(k, _)| used.contains(*k))
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        crate::around::ProjectedCandidate {
                            access: crate::store_types::HeadAccess {
                                id: h.clone(),
                                scope: s.clone(),
                                retracted: false,
                            },
                            fields: projected,
                            coverage: ont_core::Coverage::Complete,
                            fresh_until: 1000,
                        }
                    })
                    .collect(),
            ))
        }
        fn head_after_access(
            &self,
            access: &crate::store_types::HeadAccess,
        ) -> Result<Option<crate::store_types::SchemaHead>, crate::store_types::StoreRefusal>
        {
            Ok(self.schema_head(&access.id))
        }
        fn null_rule(&self) -> bool {
            true
        }
    }

    fn probe_item(
        key: &str,
        fields: BTreeMap<String, Knowledge>,
    ) -> (Id, Scope, BTreeMap<String, Knowledge>) {
        let ns = ont_core::Namespace {
            instance: "test".into(),
            account: "root".into(),
        };
        let id = Id {
            object_type: "item".into(),
            namespace: ns.clone(),
            native_key: key.into(),
        };
        let scope = Scope::domain(
            ns,
            "test",
            BTreeMap::from([("tenant".into(), "public".into())]),
        )
        .unwrap();
        (id, scope, fields)
    }

    fn probe_ctx() -> Context {
        Context::new(std::path::PathBuf::new(), 10)
    }

    #[test]
    fn projected_search_matches_full_scan_with_unresolved_filters() {
        // Counterexample A: {"all": [{"eq": ["status", "open"]}, {"none": [{"unresolved": "owner"}]}]}
        // with one matching row (owner="alice") and one non-matching row (owner absent).
        let rows_a = vec![
            probe_item(
                "i1",
                BTreeMap::from([
                    ("status".into(), Knowledge::Value(json!("open"))),
                    ("owner".into(), Knowledge::Value(json!("alice"))),
                ]),
            ),
            probe_item(
                "i2",
                BTreeMap::from([("status".into(), Knowledge::Value(json!("open")))]),
            ),
        ];
        let filter_a = Filter::All(vec![
            Filter::Eq("status".into(), json!("open")),
            Filter::NoneOf(vec![Filter::Unresolved("owner".into())]),
        ]);
        let req_a = SearchRequest {
            op: None,
            object_type: "item".into(),
            filter: Some(filter_a),
            limit: Some(10),
            continuation: None,
        };
        let full_a = ProjectedProbe::new(rows_a.clone(), false);
        let proj_a = ProjectedProbe::new(rows_a, true);
        let p_full = Principal::bind(full_a.schema_set()).unwrap();
        let p_proj = Principal::bind(proj_a.schema_set()).unwrap();
        let ans_full = read_search(&probe_ctx(), &req_a, 10, 100, &full_a, &p_full).unwrap();
        let ans_proj = read_search(&probe_ctx(), &req_a, 10, 100, &proj_a, &p_proj).unwrap();
        assert!(proj_a.requested_props.borrow()[0].contains("owner"));
        let (Answer::Enveloped { result: rf, .. }, Answer::Enveloped { result: rp, .. }) =
            (ans_full, ans_proj)
        else {
            panic!("expected enveloped answers");
        };
        assert_eq!(rp, rf);
        assert_eq!(rp["basis"]["matched"], json!(1));
        assert_eq!(rp["objects"][0]["id"]["native_key"], json!("i1"));

        // Counterexample B: unresolved_excluded count must stay 1, not 0.
        let rows_b = vec![probe_item(
            "i3",
            BTreeMap::from([
                ("status".into(), Knowledge::Value(json!("open"))),
                ("owner".into(), Knowledge::Value(json!("alice"))),
                ("priority".into(), Knowledge::Missing),
            ]),
        )];
        let filter_b = Filter::All(vec![
            Filter::Eq("status".into(), json!("open")),
            Filter::NoneOf(vec![Filter::Any(vec![
                Filter::Unresolved("owner".into()),
                Filter::Eq("priority".into(), json!(1)),
            ])]),
        ]);
        let req_b = SearchRequest {
            op: None,
            object_type: "item".into(),
            filter: Some(filter_b),
            limit: Some(10),
            continuation: None,
        };
        let full_b = ProjectedProbe::new(rows_b.clone(), false);
        let proj_b = ProjectedProbe::new(rows_b, true);
        let p_full_b = Principal::bind(full_b.schema_set()).unwrap();
        let p_proj_b = Principal::bind(proj_b.schema_set()).unwrap();
        let ans_full_b = read_search(&probe_ctx(), &req_b, 10, 100, &full_b, &p_full_b).unwrap();
        let ans_proj_b = read_search(&probe_ctx(), &req_b, 10, 100, &proj_b, &p_proj_b).unwrap();
        let (Answer::Enveloped { result: rfb, .. }, Answer::Enveloped { result: rpb, .. }) =
            (ans_full_b, ans_proj_b)
        else {
            panic!("expected enveloped answers");
        };
        assert_eq!(rpb, rfb);
        assert_eq!(rpb["basis"]["unresolved_excluded"], json!(1));
        assert_eq!(rpb["basis"]["matched"], json!(0));
        assert_eq!(rpb["basis"]["qualified"], json!(false));
    }

    #[test]
    fn projected_search_enforces_authority_generation_changed_on_skip_false() {
        let rows = vec![probe_item(
            "i1",
            BTreeMap::from([("status".into(), Knowledge::Value(json!("closed")))]),
        )];
        let probe = ProjectedProbe::new(rows, true);
        let principal = Principal::bind(probe.schema_set()).unwrap();
        let admission = principal.authority().admit(principal.session()).unwrap();
        let filter = Filter::Eq("status".into(), json!("open"));
        let used = BTreeSet::from(["status".to_string()]);
        let condition = candidate_condition(Some(&filter), &used);
        let ctx = probe_ctx();
        let mut page = Page {
            ctx: &ctx,
            tx: &probe,
            admission: &admission,
            revision: principal.revision().unwrap() + 1,
            filter: Some(&filter),
            condition: condition.as_ref(),
            used: &used,
            limit: 10,
            scan_limit: 100,
            basis: Basis::default(),
            objects: Vec::new(),
        };
        let err = page
            .scan("item", None, &read_scopes(&principal, "item"))
            .unwrap_err();
        match err {
            Failure::Internal(msg) => {
                assert!(
                    msg.code == "authority_generation_changed",
                    "unexpected code: {}",
                    msg.code
                );
            }
            other => panic!("expected Internal(authority_generation_changed), got {other:?}"),
        }
    }
}
