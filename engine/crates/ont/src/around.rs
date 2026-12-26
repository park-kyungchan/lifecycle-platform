//! Object-set reads over declared reference links, in one snapshot/admission.
use crate::get::OneObject;
use crate::principal::Principal;
use crate::refusal::st;
use crate::search::{self, DEFAULT_LIMIT, Filter, SCAN_LIMIT, Tri};
use crate::store_types::{CandidateCondition, HeadAccess, SchemaHead, StoreRefusal};
use crate::{Answer, Context, Failure, Refusal, internal};
use ont_core::schema::{LinkType, Owner, SchemaSet};
use ont_core::{Admission, Id, Knowledge, Object, Query, Response, Scope};
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub const MAX_HOPS: usize = 3;
/// Reference entries charged across all hops, including repeated/missing IDs.
pub const MAX_REFERENCE_ENTRIES: usize = 10_000;
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FromSet {
    pub object_type: String,
    #[serde(default, rename = "where")]
    pub filter: Option<Filter>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AroundRequest {
    #[serde(default)]
    pub op: Option<String>,
    pub from: FromSet,
    pub path: Vec<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}
impl AroundRequest {
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        let req: Self = crate::cli::parse_request(bytes)?;
        if req.op.as_deref().is_some_and(|op| op != "search_around") {
            return Err(Refusal::input(
                "invalid_request",
                "/op",
                "around accepts search_around; use search for search, aggregate for aggregate",
            ));
        }
        Ok(req)
    }
}
struct Hop {
    link: LinkType,
    reverse: bool,
}
/// Whether the principal reads the type `name`, or one type that implements
/// the interface `name`.
fn endpoint_readable(set: &SchemaSet, readable: &BTreeSet<String>, name: &str) -> bool {
    readable.contains(name) || set.implementers(name).iter().any(|t| readable.contains(*t))
}
/// Whether a reference to `target` (an object type or an interface) admits
/// an id of the type `object_type`.
fn admits(set: &SchemaSet, target: &str, object_type: &str) -> bool {
    match set.schema_of_interface(target) {
        Some(schema) => schema.implements(object_type, target),
        None => target == object_type,
    }
}
fn plan(
    set: &SchemaSet,
    readable: &BTreeSet<String>,
    ty: &str,
    path: &[String],
) -> Result<Vec<Hop>, Failure> {
    if path.is_empty() || path.len() > MAX_HOPS {
        return Err(Refusal::input(
            "invalid_path",
            "/path",
            "1 to 3 forward or reverse link names",
        )
        .into());
    }
    let mut reached = ty.to_string();
    let mut hops = Vec::new();
    for (i, name) in path.iter().enumerate() {
        let mut available = BTreeMap::new();
        for domain in set.pins().keys() {
            if let Some(schema) = set.schema(domain) {
                for link in schema.link_types.values() {
                    // Match describe: a usable link has two readable endpoints;
                    // an interface end is readable through one implementing
                    // type the principal reads (read.md R106).
                    if !readable.contains(&link.from) || !endpoint_readable(set, readable, &link.to)
                    {
                        continue;
                    }
                    // The reverse name of a link into an interface the type
                    // reached implements.
                    let into_implemented = schema.implements(&reached, &link.to);
                    if link.from == reached {
                        available.insert(
                            link.names.forward.clone(),
                            Hop {
                                link: link.clone(),
                                reverse: false,
                            },
                        );
                    }
                    if link.to == reached || into_implemented {
                        available.insert(
                            link.names.reverse.clone(),
                            Hop {
                                link: link.clone(),
                                reverse: true,
                            },
                        );
                    }
                }
            }
        }
        let Some(hop) = available.remove(name) else {
            return Err(Refusal::input(
                "invalid_link",
                &format!("/path/{i}"),
                "choose a forward or reverse link name available from the reached type",
            )
            .with("available", json!(available.keys().collect::<Vec<_>>()))
            .into());
        };
        reached = if hop.reverse {
            &hop.link.from
        } else {
            &hop.link.to
        }
        .clone();
        hops.push(hop);
    }
    Ok(hops)
}

#[derive(Default)]
struct Basis {
    scanned: usize,
    oversized_excluded: usize,
    dangling: usize,
    stale: usize,
    partial: usize,
    unresolved_excluded: usize,
    used_unresolved: bool,
    stale_sources: BTreeSet<String>,
}
/// Projected candidate metadata returned by [`AroundSource::candidate_projected`],
/// carrying only the filter's referenced properties so `search` can skip loading
/// full observation payloads for `Tri::False` rows while keeping exact basis counts.
pub(crate) struct ProjectedCandidate {
    pub(crate) access: HeadAccess,
    pub(crate) fields: BTreeMap<String, Knowledge>,
    pub(crate) coverage: ont_core::Coverage,
    pub(crate) fresh_until: u64,
}

pub(crate) trait AroundSource {
    fn schema_set(&self) -> &SchemaSet;
    fn head_access(&self, id: &Id) -> Result<Option<HeadAccess>, StoreRefusal>;
    fn candidate_access(
        &self,
        ty: &str,
        condition: Option<&CandidateCondition>,
        now: u64,
        limit: usize,
        after: Option<&Id>,
        scopes: &[Scope],
    ) -> Result<Vec<HeadAccess>, StoreRefusal>;
    /// Optional projected candidate scan carrying only `used` properties.
    /// Returns `Ok(None)` when the source has no projected fast path.
    #[allow(clippy::too_many_arguments)]
    fn candidate_projected(
        &self,
        _ty: &str,
        _condition: Option<&CandidateCondition>,
        _used: &BTreeSet<String>,
        _now: u64,
        _limit: usize,
        _after: Option<&Id>,
        _scopes: &[Scope],
    ) -> Result<Option<Vec<ProjectedCandidate>>, StoreRefusal> {
        Ok(None)
    }
    fn head_after_access(&self, access: &HeadAccess) -> Result<Option<SchemaHead>, StoreRefusal>;
    /// One answer per access, in order, each equal to [`head_after_access`]
    /// of that access: a page of admitted accesses loaded at once
    /// (`specs/ont/read-sql.md` R45). The second store core reads it in one
    /// `heads_by_keys` call per `HEADS_BY_KEYS_MAX` accesses.
    ///
    /// [`head_after_access`]: AroundSource::head_after_access
    fn heads_after_access(
        &self,
        accesses: &[HeadAccess],
    ) -> Vec<Result<Option<SchemaHead>, StoreRefusal>> {
        accesses.iter().map(|a| self.head_after_access(a)).collect()
    }
    /// Whether a search reads an absent optional property of an
    /// Ontology-owned type as null (`specs/ont/read-sql.md` R11): only the
    /// second store core's search turns it on.
    fn null_rule(&self) -> bool {
        false
    }
}
struct Reader<'a, 'b> {
    tx: &'a dyn AroundSource,
    admission: &'a Admission<'b>,
    now: u64,
    loaded: BTreeMap<Id, Arc<SchemaHead>>,
    counts: BTreeMap<String, usize>,
    oversized: BTreeSet<Id>,
    basis: Basis,
}
impl Reader<'_, '_> {
    fn allowed(&self, id: &Id, scope: &Scope) -> Result<bool, Failure> {
        let object = Object {
            id: id.clone(),
            scope: scope.clone(),
            head: String::new(),
            observations: vec![],
        };
        match self.admission.query(
            &OneObject(Some(object)),
            Query::Get { id: id.clone() },
            self.now,
        ) {
            Ok(Response::Ok { .. }) => Ok(true),
            Ok(Response::Refused { .. }) | Err(ont_core::Error::Unavailable) => Ok(false),
            _ => Err(internal!("authority_failure").into()),
        }
    }
    fn load(&mut self, access: HeadAccess) -> Result<Option<Arc<SchemaHead>>, Failure> {
        if access.retracted {
            return Ok(None);
        }
        let allowed = self.allowed(&access.id, &access.scope)?;
        self.load_admitted(access, allowed, None)
    }
    /// The rest of [`Reader::load`] once the access, not retracted, has
    /// been admitted (`allowed`), its payload `fetched` beforehand by a
    /// page's batched load or read here when absent.
    fn load_admitted(
        &mut self,
        access: HeadAccess,
        allowed: bool,
        fetched: Option<Result<Option<SchemaHead>, StoreRefusal>>,
    ) -> Result<Option<Arc<SchemaHead>>, Failure> {
        if !allowed {
            return Ok(None);
        }
        if self.oversized.contains(&access.id) {
            return Ok(None);
        }
        if let Some(head) = self.loaded.get(&access.id) {
            return Ok(Some(head.clone()));
        }
        let count = self
            .counts
            .entry(access.id.object_type.clone())
            .or_default();
        if *count == SCAN_LIMIT {
            return Err(Refusal::new("result_too_large").into());
        }
        let fetched = match fetched {
            Some(fetched) => fetched,
            None => self.tx.head_after_access(&access),
        };
        let head = match fetched {
            Ok(Some(head)) => head,
            Ok(None) => return Ok(None),
            Err(e) if e.code == ont_core::Error::ObservationTooLarge.code() => {
                *count += 1;
                self.basis.scanned += 1;
                self.basis.oversized_excluded += 1;
                self.oversized.insert(access.id);
                return Ok(None);
            }
            Err(e) => return Err(crate::refusal::store_err(e)),
        };
        *count += 1;
        self.basis.scanned += 1;
        let obs = &head.head.observation;
        if self.now > obs.fresh_until {
            self.basis.stale += 1;
            if let Some(schema) = self.tx.schema_set().schema_of(&head.id.object_type)
                && let Owner::Source(source) = &schema.object_types[&head.id.object_type].owner
            {
                self.basis
                    .stale_sources
                    .insert(format!("{source}: ont index --source {source}"));
            }
        }
        if obs.coverage == ont_core::Coverage::Partial {
            self.basis.partial += 1;
        }
        // Share loaded heads: copying a head here would clone its reference
        // arrays before the traversal has checked their entry budget.
        let head = Arc::new(head);
        self.loaded.insert(head.id.clone(), head.clone());
        Ok(Some(head))
    }
    fn named(&mut self, id: &Id) -> Result<Option<Arc<SchemaHead>>, Failure> {
        if let Some(head) = self.loaded.get(id) {
            return Ok(Some(head.clone()));
        }
        match st!(self.tx.head_access(id)) {
            Some(access) => self.load(access),
            None => Ok(None),
        }
    }
    fn scan(
        &mut self,
        ty: &str,
        condition: Option<&CandidateCondition>,
        scopes: &[Scope],
    ) -> Result<Vec<Arc<SchemaHead>>, Failure> {
        let mut after = None;
        let mut heads = Vec::new();
        loop {
            let page =
                st!(self
                    .tx
                    .candidate_access(ty, condition, self.now, 256, after.as_ref(), scopes));
            if page.is_empty() {
                break;
            }
            after = page.last().map(|a| a.id.clone());
            // Admission first, for every access up to the first failure;
            // then the admitted payloads of the page in one batched load
            // (`specs/ont/read-sql.md` R45); then each access in order as
            // `load` answers it.
            let (admitted, failed) = admit_page(&page, |a| self.allowed(&a.id, &a.scope));
            let wanted: Vec<usize> = (0..admitted.len())
                .filter(|&i| {
                    admitted[i]
                        && !self.oversized.contains(&page[i].id)
                        && !self.loaded.contains_key(&page[i].id)
                })
                .collect();
            let mut fetched = prefetch(&page, &wanted, |w| self.tx.heads_after_access(w));
            let mut failed = failed;
            for (i, access) in page.into_iter().enumerate() {
                let Some(&allowed) = admitted.get(i) else {
                    if let Some(e) = failed.take() {
                        return Err(e);
                    }
                    break;
                };
                let fetched = fetched.get_mut(i).and_then(Option::take);
                if let Some(head) = self.load_admitted(access, allowed, fetched)? {
                    heads.push(head);
                }
            }
        }
        Ok(heads)
    }
}
/// Pass one of a batched page (`specs/ont/read-sql.md` R45): the metadata
/// admission of each access of `page` in order, a retracted access counted
/// refused without asking, up to the first failure, which is answered with
/// it. An access at or after the failure is neither admitted nor loaded.
pub(crate) fn admit_page<E>(
    page: &[HeadAccess],
    mut admit: impl FnMut(&HeadAccess) -> Result<bool, E>,
) -> (Vec<bool>, Option<E>) {
    let mut admitted = Vec::with_capacity(page.len());
    for access in page {
        if access.retracted {
            admitted.push(false);
            continue;
        }
        match admit(access) {
            Ok(ok) => admitted.push(ok),
            Err(e) => return (admitted, Some(e)),
        }
    }
    (admitted, None)
}
/// The payloads of the accesses of `page` at `wanted`, read by one call of
/// `load` and set at their indexes; every other index holds none, and its
/// payload, if needed, is read singly. An answer of the wrong length sets
/// none.
pub(crate) fn prefetch<T>(
    page: &[HeadAccess],
    wanted: &[usize],
    load: impl FnOnce(&[HeadAccess]) -> Vec<T>,
) -> Vec<Option<T>> {
    let mut out: Vec<Option<T>> = (0..page.len()).map(|_| None).collect();
    if wanted.is_empty() {
        return out;
    }
    let accesses: Vec<HeadAccess> = wanted.iter().map(|&i| page[i].clone()).collect();
    let answers = load(&accesses);
    if answers.len() == wanted.len() {
        for (&i, answer) in wanted.iter().zip(answers) {
            out[i] = Some(answer);
        }
    }
    out
}
fn refs<'a>(
    head: &'a SchemaHead,
    via: &str,
    examined: &mut usize,
) -> Result<Option<impl Iterator<Item = Id> + 'a>, Failure> {
    let Some(Knowledge::Value(value)) = head.head.observation.fields.get(via) else {
        return Ok(None);
    };
    let values = value
        .as_array()
        .map_or(std::slice::from_ref(value), Vec::as_slice);
    // Reserve the complete array before iteration/deserialization or lookups,
    // including reverse scans that may find a match before its final entry.
    if values.len() > MAX_REFERENCE_ENTRIES - *examined {
        return Err(Refusal::input(
            "result_too_large",
            "/path",
            "at most 10000 reference entries across all hops",
        )
        .with("max_reference_entries", json!(MAX_REFERENCE_ENTRIES))
        .with(
            "hint",
            json!("Narrow the starting set or shorten the path so at most 10,000 reference entries are examined."),
        )
        .into());
    }
    *examined += values.len();
    Ok(Some(
        values
            .iter()
            .filter_map(|value| Id::deserialize(value).ok()),
    ))
}

// Qualification requires value states even for an explicit unresolved predicate.
pub(crate) fn unresolved_properties(filter: &Filter, used: &mut BTreeSet<String>) {
    match filter {
        Filter::Unresolved(p) => {
            used.insert(p.clone());
        }
        Filter::All(fs) | Filter::Any(fs) | Filter::NoneOf(fs) => {
            for f in fs {
                unresolved_properties(f, used);
            }
        }
        _ => {}
    }
}

pub fn around(ctx: &Context, req: &AroundRequest) -> Result<Answer, Failure> {
    crate::sql::around_req(ctx, req, &ctx.store)
}

/// The traversal over `tx`, admitted by `principal`: `Principal::bind` on
/// the present core, the read's binding on the second (`read-sql.md` R35).
pub(crate) fn read_around(
    ctx: &Context,
    req: &AroundRequest,
    tx: &dyn AroundSource,
    principal: &Principal,
) -> Result<Answer, Failure> {
    let set = tx.schema_set();
    // The starting set: the heads of one object type, or of the implementing
    // types of an interface the principal reads (read.md R106).
    let (schema, from_types) = match set.schema_of(&req.from.object_type) {
        Some(schema) => {
            if !principal
                .view()
                .read_types(&schema.domain)
                .contains(&req.from.object_type)
            {
                return Err(Refusal::new("unavailable").into());
            }
            (schema, vec![req.from.object_type.clone()])
        }
        None => {
            let schema = set
                .schema_of_interface(&req.from.object_type)
                .ok_or_else(|| Refusal::new("unavailable"))?;
            let types = search::readable_implementers(set, principal, &req.from.object_type);
            if types.is_empty() {
                return Err(Refusal::new("unavailable").into());
            }
            (schema, types)
        }
    };
    let hops = plan(
        set,
        &principal.view().all_read_types(),
        &req.from.object_type,
        &req.path,
    )?;
    let mut used = search::check_filter(set, &req.from.object_type, req.from.filter.as_ref())
        .map_err(|mut e| {
            if let Failure::Refused(r) = &mut e
                && let Some(field) = r.extra.get("field").and_then(serde_json::Value::as_str)
            {
                r.extra
                    .insert("field".into(), json!(format!("/from{field}")));
            }
            e
        })?;
    if let Some(f) = &req.from.filter {
        unresolved_properties(f, &mut used);
    }
    let revision = principal.revision()?;
    let admission = principal
        .authority()
        .admit(principal.session())
        .map_err(|_| internal!("authority_failure"))?;
    let mut reader = Reader {
        tx,
        admission: &admission,
        now: ctx.now,
        loaded: BTreeMap::new(),
        counts: BTreeMap::new(),
        oversized: BTreeSet::new(),
        basis: Basis::default(),
    };
    let mut current = BTreeMap::new();
    let condition = search::candidate_condition(req.from.filter.as_ref(), &used, false);
    let mut start = Vec::new();
    for ty in &from_types {
        let scopes = search::read_scopes(principal, ty);
        start.extend(reader.scan(ty, condition.as_ref(), &scopes)?);
    }
    for head in start {
        let fields = &head.head.observation.fields;
        if used
            .iter()
            .any(|p| !matches!(fields.get(p), Some(Knowledge::Value(_))))
        {
            reader.basis.used_unresolved = true;
        }
        match req.from.filter.as_ref().map_or(Tri::True, |f| {
            search::eval_with_key(f, fields, &BTreeSet::new(), Some(&head.id.native_key))
        }) {
            Tri::True => {
                current.insert(head.id.clone(), head);
            }
            Tri::Unknown => reader.basis.unresolved_excluded += 1,
            Tri::False => {}
        }
    }
    let mut domains = BTreeSet::from([schema.domain.clone()]);
    let mut examined = 0;
    for hop in &hops {
        let target_type = if hop.reverse {
            &hop.link.from
        } else {
            &hop.link.to
        };
        if let Some(s) = set
            .schema_of(target_type)
            .or_else(|| set.schema_of_interface(target_type))
        {
            domains.insert(s.domain.clone());
        }
        let mut next = BTreeMap::new();
        if hop.reverse {
            if !current.is_empty() {
                for head in reader.scan(
                    target_type,
                    None,
                    &search::read_scopes(principal, target_type),
                )? {
                    match refs(&head, &hop.link.via, &mut examined)? {
                        Some(ids) => {
                            let mut linked = false;
                            for id in ids {
                                if !admits(set, &hop.link.to, &id.object_type) {
                                    reader.basis.unresolved_excluded += 1;
                                } else {
                                    linked |= current.contains_key(&id);
                                }
                            }
                            if linked {
                                next.insert(head.id.clone(), head.clone());
                            }
                        }
                        None => reader.basis.used_unresolved = true,
                    }
                }
            }
        } else {
            for head in current.values() {
                match refs(head, &hop.link.via, &mut examined)? {
                    None => reader.basis.used_unresolved = true,
                    Some(ids) => {
                        for id in ids {
                            // Old schema pins may have allowed a different target.
                            if !admits(set, &hop.link.to, &id.object_type) {
                                reader.basis.unresolved_excluded += 1;
                                continue;
                            }
                            match reader.named(&id)? {
                                Some(target) => {
                                    next.insert(id, target);
                                }
                                None => reader.basis.dangling += 1,
                            }
                        }
                    }
                }
            }
        }
        current = next;
    }
    let matched = current.len();
    let objects: Vec<_> = current
        .values()
        .take(req.limit.unwrap_or(DEFAULT_LIMIT) as usize)
        .map(|head| {
            let ty = set
                .schema_of(&head.id.object_type)
                .and_then(|s| s.object_types.get(&head.id.object_type));
            let observed = ont_core::Observed {
                observation: head.head.observation.clone(),
                stale: ctx.now > head.head.observation.fresh_until,
            };
            search::object_json(head, ty, &observed)
        })
        .collect();
    let b = reader.basis;
    let qualified = b.stale == 0
        && b.partial == 0
        && b.unresolved_excluded == 0
        && !b.used_unresolved
        && b.dangling == 0
        && b.oversized_excluded == 0;
    let pins = domains
        .into_iter()
        .filter_map(|d| set.pin(&d).map(|p| (d, p.clone())))
        .collect();
    Ok(Answer::Enveloped {
        pins,
        revision,
        result: json!({"kind":"object_set","objects":objects,"continuation":null,
            "basis":{"hops":hops.len(),"scanned":b.scanned,"matched":matched,"dangling":b.dangling,"stale":b.stale,"partial":b.partial,
                "unresolved_excluded":b.unresolved_excluded,"oversized_excluded":b.oversized_excluded,"qualified":qualified,"stale_sources":b.stale_sources}}),
    })
}

#[cfg(test)]
#[path = "around_tests.rs"]
mod tests;
