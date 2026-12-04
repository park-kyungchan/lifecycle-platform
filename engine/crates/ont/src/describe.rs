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
use crate::principal::Principal;
use crate::refusal::{open_store, st};
use crate::{Answer, Context, Failure, Refusal};
use ont_core::schema::{ActionType, Owner, SchemaSet};
use ont_store::schema_mode::InstallProvenance;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DescribeRequest {
    #[serde(default)]
    pub op: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub object_type: Option<String>,
}
impl DescribeRequest {
    /// Parse the strict request (at most `MAX_REQUEST` bytes; an `op`, when
    /// present, must be `describe`).
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        let req: Self = crate::cli::parse_request(bytes)?;
        if req.op.as_deref().is_some_and(|op| op != "describe") {
            return Err(Refusal::input(
                "invalid_request",
                "/op",
                "must be describe when non-null",
            ));
        }
        Ok(req)
    }
}

pub fn describe(ctx: &Context, req: &DescribeRequest) -> Result<Answer, Failure> {
    let mut store = open_store(&ctx.store, false)?;
    let provenance = st!(store.schema_provenance());
    let set = st!(store.schema_set()).clone();
    read_describe(req, &set, &provenance, None, false, &Principal::bind(&set)?)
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

/// The describe answer over `set`: `about` and `names` are the second
/// core's (`specs/ont/read-sql.md` R27, R28); with `(None, false)` the
/// present core's answer.
pub(crate) fn read_describe(
    req: &DescribeRequest,
    set: &SchemaSet,
    provenance: &BTreeMap<String, InstallProvenance>,
    about: Option<&str>,
    names: bool,
    principal: &Principal,
) -> Result<Answer, Failure> {
    // `about` filters the types, interfaces, links and views as
    // `object_type` does.
    let filter = req.object_type.as_deref().or(about);
    let view = principal.view();
    let listed = view.domains();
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
    for domain in &domains {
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
            if filter.is_some_and(|w| w != name) {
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
                    json!({
                        "name":pname,
                        "description":p.description,
                        "type":serde_json::to_value(&p.ty).unwrap_or(Value::Null),
                        "required":p.required,
                        "from":p.from,
                        "template":p.template,
                        "transform":p.transform,
                        "max_bytes":p.max_bytes
                    })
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
            if by.is_empty() || about.is_some() || filter.is_some_and(|w| w != name) {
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
            if unreadable_about || filter.is_some_and(|w| w != lt.from && w != lt.to) {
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
            {
                views.push(json!({"domain":domain,"name":name,
                    "args":definition.args,"object_type":definition.object_type}));
            }
        }
        for (name, def) in &schema.functions {
            if about.is_some() {
                break;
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
    if names {
        for list in [
            &mut object_types,
            &mut interfaces,
            &mut link_types,
            &mut action_types,
            &mut functions,
            &mut sources,
            &mut views,
        ] {
            for entry in list.iter_mut() {
                *entry = name_only(entry);
            }
        }
    }
    let pins: BTreeMap<_, _> = domains
        .iter()
        .filter_map(|d| set.pin(d).map(|p| (d.clone(), p.clone())))
        .collect();
    let mut result = json!({
        "domains":domains.iter().map(|d| {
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
        }).collect::<Vec<_>>(),
        "object_types":object_types,
        "link_types":link_types,
        "action_types":action_types,
        "functions":functions,
        "sources":sources,
        "views":views
    });
    if !interfaces.is_empty() {
        result["interfaces"] = json!(interfaces);
    }
    Ok(Answer::Enveloped {
        revision: principal.revision()?,
        result,
        pins,
    })
}
