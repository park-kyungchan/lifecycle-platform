//! Bounded count/group reduction in one schema snapshot and native admission.
//! On the second store core the same reader also takes `ref` keys, date
//! buckets, sum, min, max and avg, and the null rule
//! (`specs/ont/read-sql.md` R13 to R16).
use crate::around::AroundSource;
use crate::get::OneObject;
use crate::principal::Principal;
use crate::refusal::st;
use crate::search::{self, Filter, Tri};
use crate::store_types::CandidateCondition;
use crate::{Answer, Context, Failure, Refusal, internal};
use ont_core::schema::{Owner, PropertyDef, PropertyType, ScalarType, Schema};
use ont_core::{Knowledge, Object, Query};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

/// Admitted candidate heads scanned per request: holds one page of 256 heads at a time; a scan of 8,873 heads took 0.8 to 1.0 s on 2026-12-25.
pub const SCAN_LIMIT: usize = 40_000;
pub const MAX_GROUP_KEYS: usize = 2;
pub const MAX_BUCKETS: usize = 1_000;
pub const MAX_METRICS: usize = 1;
/// Compact JSON bytes of one group value, checked before validation/copying.
pub const MAX_GROUP_VALUE_BYTES: usize = 1_024;
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AggregateRequest {
    #[serde(default)]
    pub op: Option<String>,
    pub object_type: String,
    #[serde(default, rename = "where")]
    pub filter: Option<Filter>,
    #[serde(default)]
    pub group_by: Vec<String>,
    pub metrics: Vec<Value>,
}
impl AggregateRequest {
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        let req: Self = crate::cli::parse_request(bytes)?;
        req.check()?;
        Ok(req)
    }
    pub(crate) fn check(&self) -> Result<(), Refusal> {
        if self.op.as_deref().is_some_and(|op| op != "aggregate") {
            return Err(Refusal::input(
                "invalid_request",
                "/op",
                "use aggregate for aggregate, search for search, around for search_around",
            ));
        }
        if self.group_by.len() > MAX_GROUP_KEYS {
            return Err(Refusal::input(
                "invalid_group_by",
                "/group_by",
                "0 to 2 distinct declared properties",
            ));
        }
        if self.metrics.len() != MAX_METRICS || self.metrics[0] != "count" {
            return Err(Refusal::input(
                "unsupported_metric",
                "/metrics",
                "only metrics:[\"count\"] is supported; exactly 1 metric",
            ));
        }
        Ok(())
    }
}
// A bounded writer avoids allocating an unbounded encoded group key. JSON
// serialization stops on the first write that would exceed the byte budget.
struct Budget(usize);
impl Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.0 {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        self.0 -= bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn bounded(value: &Value) -> Result<(), Failure> {
    serde_json::to_writer(Budget(MAX_GROUP_VALUE_BYTES), value).map_err(|_| {
        Refusal::input(
            "group_value_too_large",
            "/group_by",
            "one group value must use at most 1024 compact JSON bytes",
        )
        .into()
    })
}
// Worst-case compact JSON size; string escaping costs up to six bytes per
// input byte. Decimal/date grammars need no escaping. Arrays have no bound.
fn declared_bytes(schema: &Schema, ty: &PropertyType, max_bytes: Option<u64>) -> Option<u64> {
    match ty {
        PropertyType::Scalar(ScalarType::Boolean) => Some(5),
        PropertyType::Scalar(ScalarType::Integer | ScalarType::Timestamp) => Some(20),
        PropertyType::Scalar(ScalarType::Date) => Some(12),
        PropertyType::Scalar(ScalarType::Decimal) => max_bytes?.checked_add(2),
        PropertyType::Scalar(ScalarType::String) => max_bytes?.checked_mul(6)?.checked_add(2),
        PropertyType::ValueType(r) => {
            let def = &schema.value_types[&r.value_type];
            if let Some(values) = &def.enum_values {
                let mut largest = 0;
                for v in values {
                    let mut budget = Budget(MAX_GROUP_VALUE_BYTES);
                    serde_json::to_writer(&mut budget, v).ok()?;
                    largest = largest.max((MAX_GROUP_VALUE_BYTES - budget.0) as u64);
                }
                Some(largest)
            } else {
                declared_bytes(schema, &PropertyType::Scalar(def.base), max_bytes)
            }
        }
        PropertyType::Ref(_) => Some(4 * 512 * 6 + 128),
        PropertyType::Array(_) => None,
        PropertyType::Struct(fields) => {
            let mut bytes = 2;
            for (i, (name, ty)) in fields.struct_.iter().enumerate() {
                bytes += u64::from(i > 0) + json!(name).to_string().len() as u64 + 1;
                bytes = bytes.checked_add(declared_bytes(schema, ty, None)?)?;
            }
            Some(bytes)
        }
    }
}
fn key_code(key: &Value) -> String {
    fn ordered(v: &Value) -> Value {
        match v {
            Value::Object(m) => Value::Object(
                m.keys()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .map(|k| (k.clone(), ordered(&m[k])))
                    .collect(),
            ),
            Value::Array(a) => Value::Array(a.iter().map(ordered).collect()),
            _ => v.clone(),
        }
    }
    ordered(key).to_string()
}
#[cfg(test)]
thread_local! { static EXPANSIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
fn bucket(groups: &mut BTreeMap<String, Value>, key: Value, count: u64) -> Result<(), Failure> {
    let encoded = key_code(&key);
    if let Some(group) = groups.get_mut(&encoded) {
        group["count"] = json!(group["count"].as_u64().unwrap_or(0) + count);
    } else {
        if groups.len() == MAX_BUCKETS {
            return Err(Refusal::input(
                "result_too_large",
                "/group_by",
                "at most 1000 buckets, including enum zero buckets",
            )
            .with(
                "hint",
                json!("Use fewer group values or narrow the query so at most 1,000 buckets are formed."),
            )
            .into());
        }
        groups.insert(encoded, json!({"key":key,"count":count}));
    }
    Ok(())
}

pub fn aggregate(ctx: &Context, req: &AggregateRequest) -> Result<Answer, Failure> {
    crate::sql::aggregate_req(ctx, req, &ctx.store)
}
#[cfg(test)]
fn read_aggregate(
    ctx: &Context,
    req: &AggregateRequest,
    tx: &dyn AroundSource,
) -> Result<Answer, Failure> {
    read_aggregate_with_limit(ctx, req, tx, SCAN_LIMIT)
}
#[cfg(test)]
fn read_aggregate_with_limit(
    ctx: &Context,
    req: &AggregateRequest,
    tx: &dyn AroundSource,
    scan_limit: usize,
) -> Result<Answer, Failure> {
    req.check()?;
    let plan = Plan {
        object_type: &req.object_type,
        filter: req.filter.as_ref(),
        group_by: req
            .group_by
            .iter()
            .cloned()
            .map(GroupKey::Property)
            .collect(),
        metrics: vec![Metric::Count],
        sql: false,
    };
    read_plan_with_limit(
        ctx,
        &plan,
        tx,
        &Principal::bind(tx.schema_set())?,
        scan_limit,
    )
}

/// The calendar unit of a date bucket (`specs/ont/read-sql.md` R15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bucket {
    Day,
    Month,
}
impl Bucket {
    /// The leading bytes of `YYYY-MM-DD` the bucket keeps.
    fn bytes(self) -> usize {
        match self {
            Bucket::Day => 10,
            Bucket::Month => 7,
        }
    }
}

/// One group key of a plan: a property's value, or a date bucket of a
/// timestamp or date property, keyed under the property's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GroupKey {
    Property(String),
    Bucket { property: String, bucket: Bucket },
}
impl GroupKey {
    fn property(&self) -> &String {
        match self {
            GroupKey::Property(p) | GroupKey::Bucket { property: p, .. } => p,
        }
    }
}

/// One metric of a plan (`specs/ont/read-sql.md` R14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Metric {
    Count,
    Sum(String),
    Min(String),
    Max(String),
    Avg(String),
}
impl Metric {
    /// The member name and the property of a metric other than `count`.
    fn op(&self) -> Option<(&'static str, &String)> {
        match self {
            Metric::Count => None,
            Metric::Sum(p) => Some(("sum", p)),
            Metric::Min(p) => Some(("min", p)),
            Metric::Max(p) => Some(("max", p)),
            Metric::Avg(p) => Some(("avg", p)),
        }
    }
}

/// What one aggregation reads: the present core's request is the plan of
/// `Property` keys and `[Count]` with `sql` false; the second core's plan
/// may hold buckets, `ref` keys and metrics, and applies the null rule.
pub(crate) struct Plan<'a> {
    pub(crate) object_type: &'a str,
    pub(crate) filter: Option<&'a Filter>,
    pub(crate) group_by: Vec<GroupKey>,
    pub(crate) metrics: Vec<Metric>,
    pub(crate) sql: bool,
}

/// The scalar a declared type is, or the base of its value type.
fn scalar_base(schema: &Schema, ty: &PropertyType) -> Option<ScalarType> {
    match ty {
        PropertyType::Scalar(s) => Some(*s),
        PropertyType::ValueType(r) => schema.value_types.get(&r.value_type).map(|d| d.base),
        _ => None,
    }
}

/// Order of two stored metric values of one scalar: integers and
/// timestamps as numbers (as search compares them), dates as strings,
/// decimals by their value.
fn metric_order(base: ScalarType, a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    let wide = |v: &Value| {
        v.as_i64()
            .map(i128::from)
            .or_else(|| v.as_u64().map(i128::from))
    };
    match base {
        ScalarType::Integer | ScalarType::Timestamp => Some(wide(a)?.cmp(&wide(b)?)),
        ScalarType::Decimal => ont_core::schema::compare_decimal(a.as_str()?, b.as_str()?),
        _ => Some(a.as_str()?.cmp(b.as_str()?)),
    }
}

/// The key of a date bucket: the first bytes of the UTC string of a
/// timestamp from 0 to 253402300799, or of a date; `None` otherwise.
fn bucket_key(value: &Value, bucket: Bucket) -> Option<Value> {
    const LAST: u64 = 253_402_300_799;
    let text = match value {
        Value::Number(n) => {
            let t = n.as_u64().filter(|t| *t <= LAST)?;
            crate::action::utc_string(t)
        }
        Value::String(s) => s.clone(),
        _ => return None,
    };
    text.get(..bucket.bytes()).map(|s| json!(s))
}

/// The running value of one metric in one group.
#[derive(Debug, Clone, Default)]
struct Acc {
    /// Heads that held a value.
    n: u64,
    sum: i128,
    best: Option<Value>,
}

/// Whether `v` fits the whole declaration of a property today: a head written
/// under an earlier schema version may hold a value that does not.
pub(crate) fn fits(schema: &Schema, def: &PropertyDef, v: &Value) -> bool {
    schema.validate_value(&def.ty, v).is_ok()
        && def
            .max_bytes
            .is_none_or(|n| v.as_str().is_none_or(|s| s.len() as u64 <= n))
}

fn scan_limit_refusal(scan_limit: usize) -> Refusal {
    Refusal::new("result_too_large").with(
        "hint",
        json!(format!(
            "Narrow the query with a where filter or smaller scope so at most {} heads are scanned.",
            crate::refusal::thousands(scan_limit)
        )),
    )
}

/// Test seam for exercising the SQL aggregate path with an explicit scan bound.
#[doc(hidden)]
pub fn aggregate_sql_with_limit(
    ctx: &Context,
    request: &[u8],
    dir: &std::path::Path,
    scan_limit: usize,
) -> Result<Answer, Failure> {
    crate::sql::aggregate_with_limit(ctx, request, dir, scan_limit)
}

/// The aggregation over `tx`, admitted by `principal`: `Principal::bind` on
/// the present core, the read's binding on the second (`read-sql.md` R35).
pub(crate) fn read_plan(
    ctx: &Context,
    plan: &Plan<'_>,
    tx: &dyn AroundSource,
    principal: &Principal,
) -> Result<Answer, Failure> {
    read_plan_with_limit(ctx, plan, tx, principal, SCAN_LIMIT)
}

pub(crate) fn read_plan_with_limit(
    ctx: &Context,
    plan: &Plan<'_>,
    tx: &dyn AroundSource,
    principal: &Principal,
    scan_limit: usize,
) -> Result<Answer, Failure> {
    let set = tx.schema_set();
    let schema = set
        .schema_of(plan.object_type)
        .ok_or_else(|| Refusal::new("unavailable"))?;
    if !principal
        .view()
        .read_types(&schema.domain)
        .contains(plan.object_type)
    {
        return Err(Refusal::new("unavailable").into());
    }
    // Require a grant with both flags, just as native derive admission does.
    // This preflight has the same result on empty and populated stores.
    if !principal.view().entries.iter().any(|e| {
        e.domain == schema.domain
            && e.read.contains(plan.object_type)
            && e.derive.contains(plan.object_type)
    }) {
        return Err(Refusal::new(ont_core::Error::DeriveForbidden.code())
            .with(
                "rule",
                json!("aggregate requires a read and derive grant on the requested type"),
            )
            .into());
    }
    let properties = set
        .properties(plan.object_type)
        .ok_or_else(|| Refusal::new("unavailable"))?;
    let ty_def = schema.object_types.get(plan.object_type);
    let fits = |p: &String, v: &Value| properties.get(p).is_some_and(|def| fits(schema, def, v));
    let mut used = search::check_filter(set, plan.object_type, plan.filter)?;
    if let Some(f) = plan.filter {
        crate::around::unresolved_properties(f, &mut used);
    }
    let mut enums = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut combinations = 1usize;
    for (i, key) in plan.group_by.iter().enumerate() {
        let p = key.property();
        let def = properties
            .get(p)
            .filter(|_| seen.insert(p))
            .ok_or_else(|| {
                Refusal::input(
                    "invalid_group_by",
                    &format!("/group_by/{i}"),
                    "choose distinct properties of this readable type",
                )
                .with("available", json!(properties.keys().collect::<Vec<_>>()))
            })?;
        if let GroupKey::Bucket { .. } = key {
            if !matches!(
                scalar_base(schema, &def.ty),
                Some(ScalarType::Timestamp | ScalarType::Date)
            ) {
                return Err(Refusal::input(
                    "unsupported_group_property",
                    &format!("/group_by/{i}"),
                    "a day or month bucket takes a timestamp or date property",
                )
                .with("property", json!(p))
                .into());
            }
            continue;
        }
        // The second core keys a reference by its stored id (R15).
        if plan.sql && matches!(def.ty, PropertyType::Ref(_)) {
            continue;
        }
        if declared_bytes(schema, &def.ty, def.max_bytes)
            .is_none_or(|n| n > MAX_GROUP_VALUE_BYTES as u64)
        {
            return Err(Refusal::input("unsupported_group_property", &format!("/group_by/{i}"),
                "group values must fit 1024 JSON bytes: use a fitting enum, string max_bytes <=170 or decimal max_bytes <=1022; arrays and references lack a fitting declared bound")
                .with("property", json!(p)).into());
        }
        if let PropertyType::ValueType(r) = &def.ty
            && let Some(values) = schema
                .value_types
                .get(&r.value_type)
                .and_then(|v| v.enum_values.as_ref())
        {
            if values.len() > MAX_BUCKETS / combinations {
                return Err(Refusal::input(
                    "result_too_large",
                    "/group_by",
                    "at most 1000 buckets, including enum zero buckets",
                )
                .with(
                    "hint",
                    json!("Use fewer group values or narrow the query so at most 1,000 buckets are formed."),
                )
                .into());
            }
            combinations *= values.len();
            for v in values {
                bounded(v)?;
            }
            enums.insert(p, values);
        }
    }
    // The scalar of each metric's property (R14), checked after the keys.
    let mut bases: Vec<Option<ScalarType>> = Vec::with_capacity(plan.metrics.len());
    for (i, metric) in plan.metrics.iter().enumerate() {
        let Some((_, p)) = metric.op() else {
            bases.push(None);
            continue;
        };
        let base = properties
            .get(p)
            .and_then(|def| scalar_base(schema, &def.ty));
        let allowed = match metric {
            Metric::Sum(_) | Metric::Avg(_) => base == Some(ScalarType::Integer),
            _ => matches!(
                base,
                Some(
                    ScalarType::Integer
                        | ScalarType::Timestamp
                        | ScalarType::Date
                        | ScalarType::Decimal
                )
            ),
        };
        if !allowed {
            return Err(Refusal::input(
                "unsupported_metric",
                &format!("/metrics/{i}"),
                "sum and avg take an integer property; min and max an integer, timestamp, date or decimal property",
            )
            .with("property", json!(p))
            .into());
        }
        bases.push(base);
    }
    let measured = bases.iter().any(Option::is_some);
    let admission = principal
        .authority()
        .admit(principal.session())
        .map_err(|_| internal!("authority_failure"))?;
    let mut groups = BTreeMap::new();
    let mut accs: BTreeMap<String, Vec<Acc>> = BTreeMap::new();
    // Complete enum products exist even on an empty store. Mixed enum keys
    // expand for each observed combination of non-enum keys.
    let expand = |key: &Value, groups: &mut BTreeMap<String, Value>| -> Result<(), Failure> {
        #[cfg(test)]
        EXPANSIONS.set(EXPANSIONS.get() + 1);
        let mut keys = vec![key.clone()];
        for (p, values) in &enums {
            let mut next = Vec::new();
            for key in keys {
                for v in *values {
                    let mut k = key.clone();
                    k[*p] = v.clone();
                    next.push(k);
                }
            }
            keys = next;
        }
        for key in keys {
            bucket(groups, key, 0)?;
        }
        Ok(())
    };
    if enums.len() == plan.group_by.len() {
        expand(&json!({}), &mut groups)?;
    }
    let (mut scanned, mut excluded, mut stale, mut partial) = (0, 0, 0, 0);
    let mut oversized_excluded = 0;
    let mut oldest: Option<u64> = None;
    let mut stale_sources = BTreeSet::new();
    let condition = search::candidate_condition(plan.filter, &used, false)
        .map(|c| CandidateCondition { fit: true, ..c });
    let scopes = search::read_scopes(principal, plan.object_type);
    let mut after = None;
    let mut used_unresolved = false;
    loop {
        let page = st!(tx.candidate_access(
            plan.object_type,
            condition.as_ref(),
            ctx.now,
            256,
            after.as_ref(),
            &scopes
        ));
        if page.is_empty() {
            break;
        }
        after = page.last().map(|a| a.id.clone());
        // The page's accesses are admitted first, up to the first failure;
        // the admitted payloads are then loaded by one batched call
        // (`specs/ont/read-sql.md` R45), no more than the scan bound leaves
        // room for, and each access is answered in order as before.
        let (admitted, mut failed) = crate::around::admit_page(&page, |access| {
            let object = Object {
                id: access.id.clone(),
                scope: access.scope.clone(),
                head: String::new(),
                observations: vec![],
            };
            let snapshot = OneObject(Some(object));
            match admission.query(
                &snapshot,
                Query::Get {
                    id: access.id.clone(),
                },
                ctx.now,
            ) {
                Ok(_) => {}
                Err(ont_core::Error::Unavailable) => return Ok(false),
                _ => return Err(Failure::from(internal!("authority_failure"))),
            }
            // A readable object outside the derive scope refuses before loading.
            if let Err(e) = admission.query(
                &snapshot,
                Query::Decide {
                    root: access.id.clone(),
                    relation: "aggregate".into(),
                },
                ctx.now,
            ) {
                return Err(Refusal::new(e.code()).into());
            }
            Ok(true)
        });
        let wanted: Vec<usize> = (0..admitted.len())
            .filter(|&i| admitted[i])
            .take(scan_limit.saturating_sub(scanned))
            .collect();
        let mut fetched = crate::around::prefetch(&page, &wanted, |w| tx.heads_after_access(w));
        for (i, access) in page.into_iter().enumerate() {
            let Some(&admit) = admitted.get(i) else {
                if let Some(e) = failed.take() {
                    return Err(e);
                }
                break;
            };
            // A retracted or unavailable access is skipped as before.
            if !admit {
                continue;
            }
            if scanned == scan_limit {
                return Err(scan_limit_refusal(scan_limit).into());
            }
            let fetched = fetched.get_mut(i).and_then(Option::take);
            let head = match fetched.unwrap_or_else(|| tx.head_after_access(&access)) {
                Ok(Some(head)) => head,
                Ok(None) => continue,
                Err(e) if e.code == ont_core::Error::ObservationTooLarge.code() => {
                    scanned += 1;
                    oversized_excluded += 1;
                    continue;
                }
                Err(e) => return Err(crate::refusal::store_err(e)),
            };
            scanned += 1;
            let obs = &head.head.observation;
            oldest = Some(oldest.map_or(obs.observed_at, |v| v.min(obs.observed_at)));
            if ctx.now > obs.fresh_until {
                stale += 1;
                if let Some(Owner::Source(s)) = ty_def.map(|t| &t.owner) {
                    stale_sources.insert(format!("{s}: ont index --source {s}"));
                }
            }
            if obs.coverage == ont_core::Coverage::Partial {
                partial += 1;
            }
            // The null rule of the second core (R16); none on the present one.
            let nulls = if plan.sql {
                search::null_properties(ty_def, &obs.fields)
            } else {
                BTreeSet::new()
            };
            let mut valid = true;
            for p in &used {
                if let Some(Knowledge::Value(v)) = obs.fields.get(p) {
                    valid &= fits(p, v);
                } else if !nulls.contains(p) {
                    used_unresolved = true;
                }
            }
            if !valid {
                excluded += 1;
                continue;
            }
            match plan.filter.map_or(Tri::True, |f| {
                search::eval_with_key(f, &obs.fields, &nulls, Some(&head.id.native_key))
            }) {
                Tri::False => continue,
                Tri::Unknown => {
                    excluded += 1;
                    continue;
                }
                Tri::True => {}
            }
            let mut key = json!({});
            for k in &plan.group_by {
                let p = k.property();
                let component = match (obs.fields.get(p), k) {
                    (Some(Knowledge::Value(v)), GroupKey::Property(_)) => {
                        (bounded(v).is_ok() && fits(p, v)).then(|| v.clone())
                    }
                    (Some(Knowledge::Value(v)), GroupKey::Bucket { bucket, .. }) => {
                        if fits(p, v) {
                            bucket_key(v, *bucket)
                        } else {
                            None
                        }
                    }
                    _ if nulls.contains(p) => Some(Value::Null),
                    _ => None,
                };
                match component {
                    Some(c) => key[p] = c,
                    None => {
                        valid = false;
                        break;
                    }
                }
            }
            if !valid {
                excluded += 1;
                continue;
            }
            let mut values: Vec<Option<&Value>> = Vec::with_capacity(plan.metrics.len());
            for metric in &plan.metrics {
                let Some((_, p)) = metric.op() else {
                    values.push(None);
                    continue;
                };
                match obs.fields.get(p) {
                    Some(Knowledge::Value(v)) if fits(p, v) => values.push(Some(v)),
                    None if nulls.contains(p) => values.push(None),
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
            if !valid {
                excluded += 1;
                continue;
            }
            let code = key_code(&key);
            // Existing zero buckets mark combinations already expanded.
            if !groups.contains_key(&code) {
                let mut base = key.clone();
                for p in enums.keys() {
                    base.as_object_mut().map(|m| m.remove(*p));
                }
                expand(&base, &mut groups)?;
            }
            bucket(&mut groups, key, 1)?;
            if measured {
                let group = accs
                    .entry(code)
                    .or_insert_with(|| vec![Acc::default(); plan.metrics.len()]);
                for (((acc, value), metric), base) in
                    group.iter_mut().zip(&values).zip(&plan.metrics).zip(&bases)
                {
                    let (Some(v), Some(base)) = (value, base) else {
                        continue;
                    };
                    acc.n += 1;
                    match metric {
                        Metric::Count => {}
                        Metric::Sum(_) | Metric::Avg(_) => {
                            acc.sum += v
                                .as_i64()
                                .map(i128::from)
                                .or_else(|| v.as_u64().map(i128::from))
                                .unwrap_or(0);
                        }
                        Metric::Min(_) | Metric::Max(_) => {
                            let wanted = if matches!(metric, Metric::Min(_)) {
                                std::cmp::Ordering::Less
                            } else {
                                std::cmp::Ordering::Greater
                            };
                            let better = acc
                                .best
                                .as_ref()
                                .is_none_or(|best| metric_order(*base, v, best) == Some(wanted));
                            if better {
                                acc.best = Some((*v).clone());
                            }
                        }
                    }
                }
            }
        }
    }
    // Enum ranks; a null component sorts after every declared value.
    let ranks: BTreeMap<_, (BTreeMap<_, _>, usize)> = enums
        .iter()
        .map(|(p, vs)| {
            (
                *p,
                (
                    vs.iter()
                        .enumerate()
                        .rev()
                        .map(|(i, v)| (key_code(v), i))
                        .collect(),
                    vs.len(),
                ),
            )
        })
        .collect();
    let mut groups: Vec<_> = groups.into_values().collect();
    groups.sort_by_cached_key(|g| {
        plan.group_by
            .iter()
            .map(|k| {
                let p = k.property();
                let code = key_code(&g["key"][p]);
                ranks.get(p).map_or_else(
                    || code.clone(),
                    |(r, len)| format!("{:04}", r.get(&code).copied().unwrap_or(*len)),
                )
            })
            .collect::<Vec<_>>()
    });
    if measured {
        for g in &mut groups {
            let found = accs.get(&key_code(&g["key"]));
            let mut members = serde_json::Map::new();
            for (i, metric) in plan.metrics.iter().enumerate() {
                let Some((op, p)) = metric.op() else {
                    continue;
                };
                let acc = found.and_then(|a| a.get(i)).filter(|a| a.n > 0);
                let value = match (metric, acc) {
                    (_, None) => Value::Null,
                    (Metric::Sum(_), Some(a)) => json!(i64::try_from(a.sum).map_err(|_| {
                        Refusal::input(
                            "value_out_of_range",
                            &format!("/metrics/{i}"),
                            "a sum must fit a signed 64-bit integer",
                        )
                    })?),
                    (Metric::Avg(_), Some(a)) => json!(a.sum as f64 / a.n as f64),
                    (_, Some(a)) => a.best.clone().unwrap_or(Value::Null),
                };
                if let Value::Object(m) = members
                    .entry(op)
                    .or_insert_with(|| Value::Object(serde_json::Map::new()))
                {
                    m.insert(p.clone(), value);
                }
            }
            if let Value::Object(group) = g {
                group.extend(members);
            }
        }
    }
    Ok(Answer::Enveloped {
        pins: set
            .pin(&schema.domain)
            .map(|p| (schema.domain.clone(), p.clone()))
            .into_iter()
            .collect(),
        revision: principal.revision()?,
        result: json!({"kind":"aggregation","groups":groups,"basis":{
            "scanned":scanned,"unresolved_excluded":excluded,"oversized_excluded":oversized_excluded,"stale":stale,"partial":partial,"oldest_observed_at":oldest,
            "qualified":excluded == 0 && stale == 0 && partial == 0 && !used_unresolved && oversized_excluded == 0,"stale_sources":stale_sources}}),
    })
}

#[cfg(test)]
#[path = "aggregate_tests.rs"]
mod tests;
