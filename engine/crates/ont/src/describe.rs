//! `describe`: the installed domains, types, links, actions, functions and
//! sources that the principal's grants admit.
//!
//! Rules: a domain is listed only when the grant view admits at least one
//! of its object types (`read`) or action types (`actions`); an object type
//! when `read` admits it, with its declared properties (a `ref` property
//! keeps its declared target type name, which may name a type that is not
//! admitted: that is a stated limit of the claim); a link type only when
//! both of its ends are admitted; an action type when `actions` admits it; a
//! source only when an admitted object type names it as owner; the
//! functions of a listed domain with their signatures, not their programs
//! (no function grant exists yet).
//!
//! Bounds (`specs/ont/read-sql.md` R40 to R43): a request with no scope
//! answers an index of every entry; any other answers whole entries in
//! pages, each answer line at most [`MAX_ANSWER_BYTES`].
use crate::principal::Principal;
use crate::store_types::InstallProvenance;
use crate::{Answer, Context, Failure, Refusal};
use ont_core::schema::{ActionType, Owner, SchemaPin, SchemaSet};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The largest describe answer line, its newline included
/// (`specs/ont/read-sql.md` R41).
pub const MAX_ANSWER_BYTES: usize = 131_072;
/// The largest one-line description of an index entry (R40).
pub const LINE_BYTES: usize = 160;

/// The entry lists of an answer, in page order (R41).
const KINDS: [&str; 7] = [
    "object_types",
    "interfaces",
    "link_types",
    "action_types",
    "functions",
    "sources",
    "views",
];
const INTERFACES: usize = 1;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DescribeRequest {
    #[serde(default)]
    pub op: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub object_type: Option<String>,
    #[serde(default)]
    pub about: Option<String>,
    #[serde(default)]
    pub names: Option<bool>,
    #[serde(default)]
    pub action_type: Option<String>,
    #[serde(default)]
    pub function: Option<String>,
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default)]
    pub continuation: Option<String>,
}
impl DescribeRequest {
    /// Parse the strict request (at most `MAX_REQUEST` bytes) and check it
    /// as [`DescribeRequest::check`] does.
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        let req: Self = crate::cli::parse_request(bytes)?;
        req.check()?;
        Ok(req)
    }
    /// The checks made before the open (`specs/ont/read-sql.md` R26, R43):
    /// an `op`, when present, is `describe`; at most one scope is non-null,
    /// else `invalid_request` at the later one; a continuation has the form
    /// the engine issues.
    pub fn check(&self) -> Result<(), Refusal> {
        if self.op.as_deref().is_some_and(|op| op != "describe") {
            return Err(Refusal::input(
                "invalid_request",
                "/op",
                "must be describe when non-null",
            ));
        }
        let mut given = [
            ("/object_type", &self.object_type),
            ("/about", &self.about),
            ("/action_type", &self.action_type),
            ("/function", &self.function),
            ("/view", &self.view),
        ]
        .into_iter()
        .filter(|(_, v)| v.is_some());
        if given.next().is_some()
            && let Some((field, _)) = given.next()
        {
            let rule = if field == "/about" {
                "object_type or about, not both"
            } else {
                "at most one of object_type, about, action_type, function and view"
            };
            return Err(Refusal::input("invalid_request", field, rule));
        }
        if self
            .continuation
            .as_deref()
            .is_some_and(|c| token(c).is_none())
        {
            return Err(invalid_continuation());
        }
        Ok(())
    }
    fn scope(&self) -> Scope<'_> {
        match (
            self.object_type.as_deref(),
            self.about.as_deref(),
            self.action_type.as_deref(),
            self.function.as_deref(),
            self.view.as_deref(),
        ) {
            (Some(t), ..) => Scope::ObjectType(t),
            (_, Some(t), ..) => Scope::About(t),
            (_, _, Some(a), ..) => Scope::Only(3, a),
            (_, _, _, Some(f), _) => Scope::Only(4, f),
            (_, _, _, _, Some(v)) => Scope::Only(6, v),
            _ => Scope::All,
        }
    }
    /// The index form (R40): no domain, no scope and no `names: true`.
    fn is_index(&self) -> bool {
        self.domain.is_none() && matches!(self.scope(), Scope::All) && self.names != Some(true)
    }
}

/// What one request keeps.
#[derive(Clone, Copy)]
enum Scope<'a> {
    All,
    ObjectType(&'a str),
    About(&'a str),
    /// One entry of `KINDS[kind]` by name: an action type, a function or a
    /// view (R43).
    Only(usize, &'a str),
}

fn invalid_continuation() -> Refusal {
    Refusal::input(
        "invalid_continuation",
        "/continuation",
        "the continuation of a previous describe answer with the same other members",
    )
}

/// `d1:<position>:<16 hex>`: the position of the next entry and the mark of
/// the request it was issued for.
fn token(c: &str) -> Option<(usize, &str)> {
    let rest = c.strip_prefix("d1:")?;
    let (pos, mark) = rest.split_once(':')?;
    if pos.is_empty()
        || pos.len() > 10
        || !pos.bytes().all(|b| b.is_ascii_digit())
        || (pos.len() > 1 && pos.starts_with('0'))
        || mark.len() != 16
        || !mark.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    Some((pos.parse().ok()?, mark))
}

pub fn describe(ctx: &Context, req: &DescribeRequest) -> Result<Answer, Failure> {
    crate::sql::describe_req(ctx, req, &ctx.store)
}

/// Whether an action type has a rule that edits `ty`: a rule that creates,
/// modifies or deletes it, or sets or clears a reference of it.
fn has_rule_on(at: &ActionType, ty: &str) -> bool {
    at.rules.iter().any(|r| {
        [
            &r.create_object,
            &r.modify_object,
            &r.create_or_modify_object,
            &r.delete_object,
        ]
        .into_iter()
        .any(|t| t.as_deref() == Some(ty))
            || [&r.set_reference, &r.clear_reference]
                .into_iter()
                .any(|reference| reference.as_ref().is_some_and(|x| x.object_type == ty))
    })
}

/// An entry reduced to its `domain` and `name` (`specs/ont/read-sql.md` R28).
fn name_only(entry: &Value) -> Value {
    json!({"domain":entry["domain"],"name":entry["name"]})
}

/// The first line of a description, at most [`LINE_BYTES`] bytes cut at a
/// character boundary; null when there is none (R40).
fn one_line(description: &Value) -> Value {
    let Some(text) = description.as_str() else {
        return Value::Null;
    };
    let line = text.split('\n').next().unwrap_or_default();
    let mut end = line.len().min(LINE_BYTES);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    json!(line[..end])
}

/// An entry of `KINDS[kind]` in its index form (R40).
fn index_form(kind: usize, entry: &Value) -> Value {
    let mut short = json!({"domain":entry["domain"],"name":entry["name"]});
    match KINDS[kind] {
        "link_types" => {
            short["from"] = entry["from"].clone();
            short["to"] = entry["to"].clone();
        }
        "views" => short["object_type"] = entry["object_type"].clone(),
        "sources" => {}
        _ => short["description"] = one_line(&entry["description"]),
    }
    short
}

/// The bytes of `value` as an answer prints it.
fn bytes_of(value: &Value) -> usize {
    value.to_string().len()
}

/// The entries of `domains` that `scope` keeps, by kind in `KINDS` order and
/// within a kind in domain order, as today's answer lists them.
fn entries(
    set: &SchemaSet,
    domains: &[String],
    scope: Scope<'_>,
    principal: &Principal,
) -> [Vec<Value>; 7] {
    // `about` filters the types, interfaces, links and views as
    // `object_type` does.
    let (filter, about, only) = match scope {
        Scope::All => (None, None, None),
        Scope::ObjectType(t) => (Some(t), None, None),
        Scope::About(t) => (Some(t), Some(t), None),
        Scope::Only(kind, name) => (None, None, Some((kind, name))),
    };
    // Whether an entry of `kind` named `name` is out of a by-name scope.
    let out = |kind: usize, name: &str| only.is_some_and(|(k, n)| k != kind || n != name);
    let view = principal.view();
    let all_read = view.all_read_types();
    // An `about` that names no readable object type lists nothing.
    let unreadable_about = about.is_some_and(|t| !all_read.contains(t));
    let mut object_types = Vec::new();
    let mut link_types = Vec::new();
    let mut action_types = Vec::new();
    let mut functions = Vec::new();
    let mut sources = Vec::new();
    let mut views = Vec::new();
    let mut interfaces = Vec::new();
    for domain in domains {
        let Some(schema) = set.schema(domain) else {
            continue;
        };
        let readable = view.read_types(domain);
        let actions = view.action_types(domain);
        let mut owning_sources: BTreeSet<&String> = BTreeSet::new();
        // With `about`, only the source of the type it names, when listed.
        let mut about_sources: BTreeSet<&String> = BTreeSet::new();
        for (name, ty) in &schema.object_types {
            if !readable.contains(name) {
                continue;
            }
            if let Owner::Source(s) = &ty.owner {
                owning_sources.insert(s);
            }
            if filter.is_some_and(|w| w != name) || out(0, name) {
                continue;
            }
            if let Owner::Source(s) = &ty.owner {
                about_sources.insert(s);
            }
            let mut listed = json!({
                "domain":domain,
                "name":name,
                "description":ty.description,
                "title":ty.title,
                "primary_key":serde_json::to_value(&ty.primary_key).unwrap_or(Value::Null),
                "owner":serde_json::to_value(&ty.owner).unwrap_or(Value::Null),
                "properties":ty.properties.iter().map(|(pname,p)| {
                    let mut prop = json!({
                        "name":pname,
                        "description":p.description,
                        "type":serde_json::to_value(&p.ty).unwrap_or(Value::Null),
                        "required":p.required,
                        "from":p.from,
                        "template":p.template,
                        "transform":p.transform,
                        "max_bytes":p.max_bytes
                    });
                    // `schema-language.md` R36: present only when marked.
                    if p.restricted {
                        prop["restricted"] = json!(true);
                    }
                    prop
                }).collect::<Vec<_>>()
            });
            if !ty.implements.is_empty() {
                listed["implements"] = json!(ty.implements);
            }
            object_types.push(listed);
        }
        // An interface is listed with the implementing types the principal
        // reads, and only when there is one (schema-language.md R35).
        let implemented_by = |interface: &str| -> Vec<&String> {
            schema
                .implementers(interface)
                .into_iter()
                .filter(|t| readable.contains(*t))
                .collect()
        };
        for (name, def) in &schema.interfaces {
            let by = implemented_by(name);
            if by.is_empty()
                || about.is_some()
                || filter.is_some_and(|w| w != name)
                || out(INTERFACES, name)
            {
                continue;
            }
            interfaces.push(json!({
                "domain":domain,
                "name":name,
                "description":def.description,
                "properties":def.properties.iter().map(|(pname,p)| {
                    json!({
                        "name":pname,
                        "description":p.description,
                        "type":serde_json::to_value(&p.ty).unwrap_or(Value::Null),
                        "required":p.required
                    })
                }).collect::<Vec<_>>(),
                "implemented_by":by
            }));
        }
        for (name, lt) in &schema.link_types {
            // A link into an interface is usable when one implementing type
            // is readable.
            let to_readable = if schema.interfaces.contains_key(&lt.to) {
                !implemented_by(&lt.to).is_empty()
            } else {
                all_read.contains(&lt.to)
            };
            if !all_read.contains(&lt.from) || !to_readable {
                continue;
            }
            if unreadable_about
                || filter.is_some_and(|w| w != lt.from && w != lt.to)
                || out(2, name)
            {
                continue;
            }
            link_types.push(json!({
                "domain":domain,
                "name":name,
                "from":lt.from,
                "via":lt.via,
                "to":lt.to,
                "cardinality":serde_json::to_value(lt.cardinality).unwrap_or(Value::Null),
                "names":{"forward":lt.names.forward,"reverse":lt.names.reverse}
            }));
        }
        for (name, at) in &schema.action_types {
            if !actions.contains(name)
                || unreadable_about
                || about.is_some_and(|t| !has_rule_on(at, t))
                || out(3, name)
            {
                continue;
            }
            action_types.push(json!({
                "domain":domain,
                "name":name,
                "description":at.description,
                "parameters":at.parameters.iter().map(|(pname,p)| {
                    json!({
                        "name":pname,
                        "description":p.description,
                        "type":serde_json::to_value(&p.ty).unwrap_or(Value::Null),
                        "required":p.required,
                        "max_bytes":p.max_bytes
                    })
                }).collect::<Vec<_>>(),
                "criteria":at.submission_criteria,
                "criterion_codes":at.submission_criteria.iter().map(|c| c.code.clone()).collect::<Vec<_>>()
            }));
        }
        for (name, definition) in &schema.views {
            if readable.contains(&definition.object_type)
                && filter.is_none_or(|t| t == definition.object_type)
                && !out(6, name)
            {
                views.push(json!({"domain":domain,"name":name,
                    "args":definition.args,"object_type":definition.object_type}));
            }
        }
        for (name, def) in &schema.functions {
            if about.is_some() {
                break;
            }
            if out(4, name) {
                continue;
            }
            let parameters = def
                .parameters
                .iter()
                .map(|(pname, p)| {
                    json!({
                        "name":pname,
                        "description":p.description,
                        "type":serde_json::to_value(&p.ty).unwrap_or(Value::Null),
                        "required":p.required
                    })
                })
                .collect::<Vec<_>>();
            // A function of kind sql lists its kind and returned type
            // (`specs/ont/fn.md` R26); a program's entry is unchanged.
            if def.kind == ont_core::schema::FunctionKind::Sql {
                functions.push(json!({
                    "domain":domain,
                    "name":name,
                    "description":def.description,
                    "parameters":parameters,
                    "kind":"sql",
                    "returns":def.returns.as_ref().and_then(|t| serde_json::to_value(t).ok()),
                    "answer_bytes":def.answer_bytes
                }));
                continue;
            }
            functions.push(json!({
                "domain":domain,
                "name":name,
                "description":def.description,
                "parameters":parameters,
                "answer_bytes":def.answer_bytes,
                "timeout_ms":def.timeout_ms
            }));
        }
        for (name, src) in &schema.sources {
            if only.is_some() {
                break;
            }
            let owned = if about.is_some() {
                &about_sources
            } else {
                &owning_sources
            };
            if owned.contains(name) {
                sources.push(json!({
                    "domain":domain,
                    "name":name,
                    "kind":src.kind,
                    "options":src.options,
                    "exclude_rule":src.options.get("exclude").map(|_| {
                        "an exclude pattern that matches a directory excludes everything under it"
                    })
                }));
            }
        }
    }
    [
        object_types,
        interfaces,
        link_types,
        action_types,
        functions,
        sources,
        views,
    ]
}

/// The `domains` member: each listed domain with its pin and provenance.
fn domain_entries(
    domains: &[String],
    set: &SchemaSet,
    provenance: &BTreeMap<String, InstallProvenance>,
) -> Vec<Value> {
    domains.iter().map(|d| {
        let p = set.pin(d);
        let mut domain = json!({"domain":d,"version":p.map(|p| p.version),"sha256":p.map(|p| p.sha256.clone())});
        if let Some(prov) = provenance.get(d) {
            if let Some(repository) = &prov.repository {
                domain["repository"] = json!(repository);
            }
            if let Some(commit) = &prov.commit {
                domain["commit"] = json!(commit);
            }
            if let Some(path) = &prov.path {
                domain["path"] = json!(path);
            }
        }
        domain
    }).collect()
}

/// A result of `domains` and the lists: every list present, `interfaces`
/// only when it holds an entry, as the unbounded answer had them.
fn result_of(domains: Vec<Value>, lists: [Vec<Value>; 7]) -> Value {
    let mut result = json!({"domains":domains});
    for (kind, list) in KINDS.iter().zip(lists) {
        if *kind != "interfaces" || !list.is_empty() {
            result[*kind] = json!(list);
        }
    }
    result
}

fn pins_of(set: &SchemaSet, domains: &[String]) -> BTreeMap<String, SchemaPin> {
    domains
        .iter()
        .filter_map(|d| set.pin(d).map(|p| (d.clone(), p.clone())))
        .collect()
}

/// The mark of a continuation (R41): the request's members other than
/// `continuation` and `op`, the pins of its domains and the kind, domain and
/// name of every entry of the whole answer, so a token is refused on any
/// other request or once the entries it counted moved.
fn mark(
    req: &DescribeRequest,
    pins: &BTreeMap<String, SchemaPin>,
    lists: &[Vec<Value>; 7],
) -> String {
    let order: Vec<Value> = lists
        .iter()
        .enumerate()
        .flat_map(|(k, l)| l.iter().map(move |e| json!([k, e["domain"], e["name"]])))
        .collect();
    let pins: Vec<Value> = pins
        .iter()
        .map(|(d, p)| json!([d, p.version, p.sha256]))
        .collect();
    let members = json!([
        req.domain,
        req.object_type,
        req.about,
        req.names == Some(true),
        req.action_type,
        req.function,
        req.view,
        pins,
        order
    ]);
    crate::sha256_hex(members.to_string().as_bytes())[..16].to_string()
}

/// The describe answer over `set` (`specs/ont/read-sql.md` R26 to R28, R40
/// to R43): the index without a scope, else one page of whole entries.
pub(crate) fn read_describe(
    req: &DescribeRequest,
    set: &SchemaSet,
    provenance: &BTreeMap<String, InstallProvenance>,
    principal: &Principal,
    now: u64,
) -> Result<Answer, Failure> {
    let listed = principal.view().domains();
    if let Some(domain) = &req.domain
        && !listed.contains(domain)
    {
        // A domain that is not installed and one that is not admitted look
        // the same.
        return Err(Refusal::input(
            "unknown_domain",
            "/domain",
            "a readable domain listed by describe",
        )
        .into());
    }
    let domains: Vec<String> = match &req.domain {
        Some(d) => vec![d.clone()],
        None => listed.iter().cloned().collect(),
    };
    let revision = principal.revision()?;
    let pins = pins_of(set, &domains);
    let mut lists = entries(set, &domains, req.scope(), principal);
    if req.names == Some(true) {
        for list in &mut lists {
            for entry in list.iter_mut() {
                *entry = name_only(entry);
            }
        }
    }
    let mut domain_list = domain_entries(&domains, set, provenance);
    let mark = mark(req, &pins, &lists);
    let mut head = json!({});
    if req.is_index() {
        // The unbounded answers of `{}` and of each `{"domain": d}`: the
        // entries of d are those of `{}` in d (each domain is read alone).
        let line = |pins: &BTreeMap<String, SchemaPin>, domains: Vec<Value>, lists| {
            crate::cli::enveloped_bytes(pins, revision, result_of(domains, lists), now)
        };
        head["whole_bytes"] = json!(line(&pins, domain_list.clone(), lists.clone()));
        for (d, entry) in domains.iter().zip(domain_list.iter_mut()) {
            let of_d = lists
                .clone()
                .map(|l| l.into_iter().filter(|e| e["domain"] == *d).collect());
            entry["whole_bytes"] = json!(line(
                &pins_of(set, std::slice::from_ref(d)),
                vec![entry.clone()],
                of_d
            ));
        }
        for (kind, list) in lists.iter_mut().enumerate() {
            for entry in list.iter_mut() {
                *entry = index_form(kind, entry);
            }
        }
        head["form"] = json!("index");
    } else {
        head["form"] = json!("entries");
    }
    let total: usize = lists.iter().map(Vec::len).sum();
    let start = match req.continuation.as_deref().and_then(token) {
        None if req.continuation.is_none() => 0,
        Some((pos, m)) if m == mark && pos > 0 && pos < total => pos,
        _ => return Err(invalid_continuation().into()),
    };
    // The page: the envelope and `domains` whole, the entries from `start`
    // while the line stays within the bound, its newline included. Each
    // entry is counted with a comma, and the base with every list, an
    // `interfaces` too, and the longest token, so the count is never short.
    let mut base = head.clone();
    base["domains"] = json!(domain_list);
    for kind in KINDS {
        base[kind] = json!([]);
    }
    base["continuation"] = json!(format!("d1:{total}:{mark}"));
    let base_bytes = crate::cli::enveloped_bytes(&pins, revision, base, now);
    let mut page: [Vec<Value>; 7] = Default::default();
    let mut used = base_bytes;
    let mut next = None;
    let flat = lists
        .into_iter()
        .enumerate()
        .flat_map(|(k, l)| l.into_iter().map(move |e| (k, e)))
        .enumerate()
        .skip(start);
    for (i, (kind, entry)) in flat {
        let mut size = bytes_of(&entry) + 1;
        let entry = if base_bytes + size > MAX_ANSWER_BYTES {
            // An entry that alone passes the bound: its index form and its
            // own size (R42).
            let mut short = index_form(kind, &entry);
            short["whole_bytes"] = json!(size - 1);
            size = bytes_of(&short) + 1;
            short
        } else {
            entry
        };
        // A page holds at least one entry.
        if used + size > MAX_ANSWER_BYTES && used > base_bytes {
            next = Some(i);
            break;
        }
        used += size;
        page[kind].push(entry);
    }
    let mut result = head;
    result["continuation"] = match next {
        Some(i) => json!(format!("d1:{i}:{mark}")),
        None => Value::Null,
    };
    let lists = result_of(domain_list, page);
    for (k, v) in lists.as_object().into_iter().flatten() {
        result[k.as_str()] = v.clone();
    }
    Ok(Answer::Enveloped {
        revision,
        result,
        pins,
    })
}
