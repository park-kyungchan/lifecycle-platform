//! The plan of a candidate schema against its domain's latest install
//! (`specs/ont/schema-plan.md` R3 to R7) and the install it gates (R8, R9):
//! each change additive or breaking, the stored heads a breaking change
//! touches, the migration that covers it, and a digest of the plan's JSON.
use crate::install::{Install, install_in};
use crate::read::{Snapshot, decode, read_head, read_head_row};
use crate::write::{Edit, sha256_hex, write_edit};
use crate::{
    Refusal, Store, db, esc, open_reader, other_types, refresh, to_i64, to_u64, verify_copy,
};
use ont_core::schema::{CheckedSchema, Migration, RetireWith, Schema, SchemaPin, SchemaSet};
use ont_core::{Change, Knowledge, Lineage, Observation};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The most keys one change lists (R5); `heads` counts them all.
pub const MAX_PLAN_KEYS: usize = 100;

/// A version and its sha256: the plan's `from` and `to`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanPin {
    pub version: u64,
    pub sha256: String,
}

/// Whose stored heads a change touches (R5).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Touch {
    None,
    /// Every head of the type.
    Type(String),
    /// The heads of the type whose fields hold the property.
    Holding(String, String),
    /// The heads of the type whose fields lack the property.
    Without(String, String),
    /// The heads of the type whose property is a value the candidate refuses.
    Refused(String, String),
    /// Every head of the file.
    File,
}

/// One change of a plan (R4 to R6).
#[derive(Debug, Clone, PartialEq)]
pub struct PlanChange {
    pub kind: &'static str,
    /// A JSON pointer into the candidate, into the installed bytes for a removal.
    pub pointer: String,
    pub breaking: bool,
    /// The non-retracted heads the change touches; 0 for an additive change.
    pub heads: u64,
    /// The first [`MAX_PLAN_KEYS`] keys of those heads, in byte order.
    pub keys: Vec<String>,
    /// The index in the candidate's `migrations` of the first that covers it.
    pub migration: Option<usize>,
    touch: Touch,
    /// Every touched head as `(type, key)`, in key order.
    touched: Vec<(String, String)>,
}

/// The plan of a candidate schema against its domain's latest install.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub domain: String,
    /// The latest install, none when the domain has no file.
    pub from: Option<PlanPin>,
    pub to: PlanPin,
    pub breaking: bool,
    pub changes: Vec<PlanChange>,
    /// The pointers of breaking changes with heads and no migration.
    pub uncovered: Vec<String>,
}

/// What [`Store::install_planned`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct Planned {
    pub pin: SchemaPin,
    /// False for bytes equal to the latest install's (a no-op).
    pub changed: bool,
    pub plan: Plan,
    /// The history rows the migrations added.
    pub migrated: u64,
    /// Whether the copy was made at the target and verified.
    pub backed_up: bool,
}

impl Plan {
    fn unchanged(domain: &str, from: Option<PlanPin>, to: &SchemaPin) -> Plan {
        Plan {
            domain: domain.to_string(),
            from,
            to: PlanPin {
                version: to.version,
                sha256: to.sha256.clone(),
            },
            breaking: false,
            changes: Vec::new(),
            uncovered: Vec::new(),
        }
    }

    /// `{"domain","from","to","breaking","changes","uncovered"}` (R3).
    pub fn to_value(&self) -> Value {
        let pin = |p: &PlanPin| json!({"version": p.version, "sha256": p.sha256});
        let changes: Vec<Value> = self
            .changes
            .iter()
            .map(|c| {
                json!({
                    "kind": c.kind,
                    "pointer": c.pointer,
                    "breaking": c.breaking,
                    "heads": c.heads,
                    "keys": c.keys,
                    "migration": c.migration,
                })
            })
            .collect();
        json!({
            "domain": self.domain,
            "from": self.from.as_ref().map(pin),
            "to": pin(&self.to),
            "breaking": self.breaking,
            "changes": changes,
            "uncovered": self.uncovered,
        })
    }

    /// The lowercase sha256 of the compact JSON of [`Plan::to_value`] with
    /// object keys in byte order (R7).
    pub fn sha256(&self) -> String {
        let mut text = String::new();
        canonical(&self.to_value(), &mut text);
        sha256_hex(text.as_bytes())
    }
}

/// Compact JSON with every object's keys in byte order.
fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
            out.push('{');
            for (i, (key, item)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                canonical(item, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// The maps of a schema whose members are compared by name (R4).
const MEMBERS: [&str; 8] = [
    "object_types",
    "link_types",
    "action_types",
    "functions",
    "interfaces",
    "value_types",
    "views",
    "sources",
];

/// One change before its heads are read.
struct Raw {
    kind: &'static str,
    pointer: String,
    breaking: bool,
    touch: Touch,
}

fn raw(kind: &'static str, pointer: String, breaking: bool, touch: Touch) -> Raw {
    Raw {
        kind,
        pointer,
        breaking,
        touch,
    }
}

fn object<'a>(value: &'a Value, member: &str) -> Option<&'a Map<String, Value>> {
    value.get(member).and_then(Value::as_object)
}

fn names<'a>(
    a: Option<&'a Map<String, Value>>,
    b: Option<&'a Map<String, Value>>,
) -> BTreeSet<&'a String> {
    a.into_iter().chain(b).flat_map(Map::keys).collect()
}

fn member<'a>(map: Option<&'a Map<String, Value>>, name: &str) -> Option<&'a Value> {
    map.and_then(|m| m.get(name))
}

fn is_deprecated(value: &Value) -> bool {
    value.get("status").and_then(Value::as_str) == Some("deprecated")
}

fn is_restricted(value: &Value) -> bool {
    value.get("restricted").and_then(Value::as_bool) == Some(true)
}

fn is_required(value: &Value) -> bool {
    value.get("required").and_then(Value::as_bool) == Some(true)
}

/// The value without the named members.
fn without(value: &Value, removed: &[&str]) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(k, _)| !removed.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The marker a resolved value type takes in a compared type.
const RESOLVED: &str = "#value_type";

/// A property type with each `{"value_type"}` at any depth replaced by its
/// definition in its own schema.
fn resolve(ty: &Value, value_types: Option<&Map<String, Value>>) -> Value {
    let Value::Object(map) = ty else {
        return ty.clone();
    };
    if let Some(inner) = map.get("array") {
        return json!({"array": resolve(inner, value_types)});
    }
    if let Some(Value::Object(fields)) = map.get("struct") {
        let resolved: Map<String, Value> = fields
            .iter()
            .map(|(k, v)| (k.clone(), resolve(v, value_types)))
            .collect();
        return json!({"struct": resolved});
    }
    if let Some(def) = map
        .get("value_type")
        .and_then(Value::as_str)
        .and_then(|name| member(value_types, name))
    {
        return json!({RESOLVED: def});
    }
    ty.clone()
}

/// Whether a value of the resolved type `a` may be refused by `b`: any
/// difference but a value type's `enum` whose values in `b` include `a`'s
/// (or that `b` drops).
fn narrows(a: &Value, b: &Value) -> bool {
    if a == b {
        return false;
    }
    match (a.get(RESOLVED), b.get(RESOLVED)) {
        (Some(x), Some(y)) => definition_narrows(x, y),
        (None, None) => match (a, b) {
            (Value::Object(ma), Value::Object(mb)) => {
                ma.len() != mb.len()
                    || ma
                        .iter()
                        .any(|(k, x)| mb.get(k).is_none_or(|y| narrows(x, y)))
            }
            _ => true,
        },
        _ => true,
    }
}

fn definition_narrows(a: &Value, b: &Value) -> bool {
    let (Some(ma), Some(mb)) = (a.as_object(), b.as_object()) else {
        return a != b;
    };
    names(Some(ma), Some(mb)).into_iter().any(|k| {
        if k == "enum" {
            match (ma.get(k), mb.get(k)) {
                (Some(Value::Array(x)), Some(Value::Array(y))) => !x.iter().all(|v| y.contains(v)),
                (_, None) => false,
                _ => true,
            }
        } else {
            ma.get(k) != mb.get(k)
        }
    })
}

/// A property's `type` or `max_bytes` narrowed, or a reference of its type
/// admitting fewer object types in B (R4): `max_bytes` raised or removed in
/// B does not narrow.
fn narrowed(a: &Value, b: &Value, x: &Value, y: &Value) -> bool {
    let null = Value::Null;
    let ta = resolve(x.get("type").unwrap_or(&null), object(a, "value_types"));
    let tb = resolve(y.get("type").unwrap_or(&null), object(b, "value_types"));
    let bytes = |v: &Value| v.get("max_bytes").and_then(Value::as_u64);
    let max_narrowed = match (bytes(x), bytes(y)) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(old), Some(new)) => new < old,
    };
    narrows(&ta, &tb) || max_narrowed || references_narrowed(a, b, y)
}

/// The target of every `{"ref": t}` in the JSON of a property type, at any
/// depth: the type itself, an array's item, each field of a struct.
fn ref_targets<'a>(ty: &'a Value, out: &mut BTreeSet<&'a str>) {
    let Value::Object(map) = ty else {
        return;
    };
    if let Some(target) = map.get("ref").and_then(Value::as_str) {
        out.insert(target);
    }
    if let Some(inner) = map.get("array") {
        ref_targets(inner, out);
    }
    if let Some(Value::Object(fields)) = map.get("struct") {
        for field in fields.values() {
            ref_targets(field, out);
        }
    }
}

/// The object types a reference `{"ref": target}` of the parsed schema
/// admits: those that implement `target` when the schema declares the
/// interface `target` (possibly none), else `target` alone, as
/// `Schema::reference_admits` reads them.
fn admitted<'a>(schema: &'a Value, target: &'a str) -> BTreeSet<&'a str> {
    if member(object(schema, "interfaces"), target).is_none() {
        return BTreeSet::from([target]);
    }
    object(schema, "object_types")
        .into_iter()
        .flatten()
        .filter(|(_, def)| {
            def.get("implements")
                .and_then(Value::as_array)
                .is_some_and(|list| list.iter().any(|i| i.as_str() == Some(target)))
        })
        .map(|(name, _)| name.as_str())
        .collect()
}

/// Whether a reference in B's property type `y` admits fewer object types
/// in B than in A (R4). B's type is read: when A's differs, `narrows`
/// answers already.
fn references_narrowed(a: &Value, b: &Value, y: &Value) -> bool {
    let mut targets = BTreeSet::new();
    if let Some(ty) = y.get("type") {
        ref_targets(ty, &mut targets);
    }
    targets
        .into_iter()
        .any(|t| !admitted(a, t).is_subset(&admitted(b, t)))
}

/// The `deprecated` or `undeprecated` change of a member in both.
fn status(x: &Value, y: &Value, pointer: &str, touch: Touch, out: &mut Vec<Raw>) {
    match (is_deprecated(x), is_deprecated(y)) {
        (false, true) => out.push(raw("deprecated", pointer.to_string(), true, touch)),
        (true, false) => out.push(raw("undeprecated", pointer.to_string(), false, Touch::None)),
        _ => {}
    }
}

/// The changes of an object type in both A and B.
fn object_type(a: &Value, b: &Value, ty: &str, pointer: &str, x: &Value, y: &Value) -> Vec<Raw> {
    let mut out = Vec::new();
    status(x, y, pointer, Touch::Type(ty.to_string()), &mut out);
    let (px, py) = (object(x, "properties"), object(y, "properties"));
    for p in names(px, py) {
        let at = format!("{pointer}/properties/{}", esc(p));
        let (t, p) = (ty.to_string(), p.clone());
        match (member(px, &p), member(py, &p)) {
            (None, Some(dy)) if is_required(dy) => {
                out.push(raw("required", at, true, Touch::Without(t, p)));
            }
            (None, Some(_)) => out.push(raw("added", at, false, Touch::None)),
            (Some(_), None) => out.push(raw("removed", at, true, Touch::Holding(t, p))),
            (Some(dx), Some(dy)) => {
                status(dx, dy, &at, Touch::Holding(t.clone(), p.clone()), &mut out);
                if is_required(dy) && !is_required(dx) {
                    let touch = Touch::Without(t.clone(), p.clone());
                    out.push(raw("required", at.clone(), true, touch));
                }
                if narrowed(a, b, dx, dy) {
                    out.push(raw("narrowed", at.clone(), true, Touch::Refused(t, p)));
                }
                // `schema-plan.md` R17: stripping the mark is breaking, adding
                // it is not; neither touches a head.
                match (is_restricted(dx), is_restricted(dy)) {
                    (true, false) => {
                        out.push(raw("restricted_removed", at.clone(), true, Touch::None));
                    }
                    (false, true) => {
                        out.push(raw("restricted_added", at.clone(), false, Touch::None));
                    }
                    _ => {}
                }
                let compared = ["type", "max_bytes", "required", "status", "restricted"];
                if without(dx, &compared) != without(dy, &compared) {
                    out.push(raw("changed", at, false, Touch::None));
                }
            }
            (None, None) => {}
        }
    }
    let compared = ["properties", "status", "description"];
    if without(x, &compared) != without(y, &compared) {
        let breaking =
            x.get("owner") != y.get("owner") || x.get("primary_key") != y.get("primary_key");
        out.push(raw("changed", pointer.to_string(), breaking, Touch::None));
    }
    out
}

/// Every change of B against A, by pointer, then kind (R4). Both are the
/// JSON of the parsed schemas, so an absent member and its default compare
/// equal.
fn diff(a: &Value, b: &Value) -> Vec<Raw> {
    let mut out = Vec::new();
    for name in MEMBERS {
        let (am, bm) = (object(a, name), object(b, name));
        for key in names(am, bm) {
            let pointer = format!("/{name}/{}", esc(key));
            match (member(am, key), member(bm, key)) {
                (None, Some(_)) => out.push(raw("added", pointer, false, Touch::None)),
                (Some(_), None) => {
                    let touch = if name == "object_types" {
                        Touch::Type(key.clone())
                    } else {
                        Touch::None
                    };
                    out.push(raw("removed", pointer, true, touch));
                }
                (Some(x), Some(y)) if name == "object_types" => {
                    out.extend(object_type(a, b, key, &pointer, x, y));
                }
                (Some(x), Some(y)) if x != y => {
                    out.push(raw("changed", pointer, false, Touch::None));
                }
                _ => {}
            }
        }
    }
    for (name, breaking) in [("namespace", true), ("scope_keys", true), ("grants", false)] {
        if a.get(name) != b.get(name) {
            let touch = if breaking { Touch::File } else { Touch::None };
            out.push(raw("changed", format!("/{name}"), breaking, touch));
        }
    }
    out.sort_by(|x, y| (x.pointer.as_str(), x.kind).cmp(&(y.pointer.as_str(), y.kind)));
    out
}

/// The index of the first migration that covers a change (R6).
fn covering(kind: &str, touch: &Touch, migrations: &[Migration]) -> Option<usize> {
    migrations.iter().position(|m| match (kind, touch, m) {
        (
            "removed",
            Touch::Type(t),
            Migration::Drop {
                object_type,
                property: None,
            },
        )
        | (
            "removed",
            Touch::Type(t),
            Migration::Retire {
                object_type,
                property: None,
                with: RetireWith::Archive,
            },
        )
        | (
            "deprecated",
            Touch::Type(t),
            Migration::Retire {
                object_type,
                property: None,
                with: RetireWith::Deprecate,
            },
        ) => object_type == t,
        (
            "removed",
            Touch::Holding(t, p),
            Migration::Drop {
                object_type,
                property: Some(q),
            },
        )
        | (
            "deprecated",
            Touch::Holding(t, p),
            Migration::Retire {
                object_type,
                property: Some(q),
                with: RetireWith::Deprecate,
            },
        )
        | (
            "required",
            Touch::Without(t, p),
            Migration::Backfill {
                object_type,
                property: q,
                ..
            },
        )
        | (
            "narrowed",
            Touch::Refused(t, p),
            Migration::Narrow {
                object_type,
                property: q,
                ..
            },
        ) => object_type == t && q == p,
        _ => false,
    })
}

type Fields = BTreeMap<String, Knowledge>;

/// The non-retracted heads of one file, read once a type.
struct Heads<'a> {
    connection: &'a Connection,
    types: BTreeMap<String, Vec<(String, Fields)>>,
}
impl Heads<'_> {
    fn of_type(&mut self, ty: &str) -> Result<&[(String, Fields)], Refusal> {
        if !self.types.contains_key(ty) {
            let mut stmt = db(self
                .connection
                .prepare("SELECT key,fields FROM heads WHERE type=?1 AND retracted=0"))?;
            let rows = db(stmt.query_map(params![ty], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            }))?;
            let mut heads = Vec::new();
            for row in rows {
                let (key, fields) = db(row)?;
                heads.push((key, decode::<Fields>(&fields)?));
            }
            heads.sort_by(|a, b| a.0.cmp(&b.0));
            self.types.insert(ty.to_string(), heads);
        }
        Ok(self.types.get(ty).map(Vec::as_slice).unwrap_or_default())
    }

    /// The heads a breaking change touches, `(type, key)` in key order (R5).
    fn touched(&mut self, touch: &Touch, b: &Schema) -> Result<Vec<(String, String)>, Refusal> {
        let pick = |ty: &str, heads: &[(String, Fields)], keep: &dyn Fn(&Fields) -> bool| {
            heads
                .iter()
                .filter(|(_, f)| keep(f))
                .map(|(k, _)| (ty.to_string(), k.clone()))
                .collect::<Vec<_>>()
        };
        Ok(match touch {
            Touch::None => Vec::new(),
            Touch::Type(t) => pick(t, self.of_type(t)?, &|_| true),
            Touch::Holding(t, p) => pick(t, self.of_type(t)?, &|f| f.contains_key(p)),
            Touch::Without(t, p) => pick(t, self.of_type(t)?, &|f| !f.contains_key(p)),
            Touch::Refused(t, p) => {
                let def = b.object_types.get(t).and_then(|d| d.properties.get(p));
                let refused = |f: &Fields| match (f.get(p), def) {
                    (Some(Knowledge::Value(v)), Some(def)) => {
                        b.validate_value(&def.ty, v).is_err()
                            || matches!((def.max_bytes, v), (Some(limit), Value::String(s)) if s.len() as u64 > limit)
                    }
                    _ => false,
                };
                pick(t, self.of_type(t)?, &refused)
            }
            Touch::File => {
                let mut stmt = db(self
                    .connection
                    .prepare("SELECT type,key FROM heads WHERE retracted=0"))?;
                let rows =
                    db(stmt
                        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))))?;
                let mut all = Vec::new();
                for row in rows {
                    all.push(db(row)?);
                }
                all.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
                all
            }
        })
    }
}

/// The latest `schema_installs` row of a file.
struct Latest {
    version: i64,
    sha256: String,
    bytes: Vec<u8>,
    source_path: Option<String>,
}

fn latest_row(connection: &Connection) -> Result<Latest, Refusal> {
    db(connection
        .query_row(
            "SELECT version,sha256,bytes,source_path FROM schema_installs ORDER BY version DESC LIMIT 1",
            [],
            |r| {
                Ok(Latest {
                    version: r.get(0)?,
                    sha256: r.get(1)?,
                    bytes: r.get(2)?,
                    source_path: r.get(3)?,
                })
            },
        )
        .optional())?
    .ok_or_else(Refusal::store_failure)
}

/// The JSON of a parsed schema: an absent member is its default.
fn schema_json(schema: &Schema) -> Result<Value, Refusal> {
    serde_json::to_value(schema).map_err(|_| Refusal::store_failure())
}

/// Compute a schema plan when no change is breaking (no head scan required).
/// Breaking changes fail closed with `store_failure` on backends without head scanning (e.g. PG17).
pub fn plan_non_breaking(
    domain: &str,
    from_version: u64,
    from_sha256: &str,
    installed_bytes: &[u8],
    checked: &CheckedSchema,
) -> Result<Plan, Refusal> {
    let pin = checked.pin();
    let from = PlanPin {
        version: from_version,
        sha256: from_sha256.to_string(),
    };
    if from_sha256 == pin.sha256 {
        return Ok(Plan::unchanged(domain, Some(from), pin));
    }
    if pin.version <= from_version {
        return Err(Refusal::new("schema_version_conflict"));
    }
    let installed = Schema::parse(installed_bytes).map_err(|_| Refusal::store_failure())?;
    let b = checked.schema();
    let raws = diff(&schema_json(&installed)?, &schema_json(b)?);
    if raws.iter().any(|r| r.breaking) {
        return Err(Refusal::store_failure());
    }
    let changes = raws
        .into_iter()
        .map(
            |Raw {
                 kind,
                 pointer,
                 touch,
                 ..
             }| PlanChange {
                kind,
                pointer,
                breaking: false,
                heads: 0,
                keys: Vec::new(),
                migration: covering(kind, &touch, &b.migrations),
                touch,
                touched: Vec::new(),
            },
        )
        .collect();
    Ok(Plan {
        domain: domain.to_string(),
        from: Some(from),
        to: PlanPin {
            version: pin.version,
            sha256: pin.sha256.clone(),
        },
        breaking: false,
        changes,
        uncovered: Vec::new(),
    })
}

/// The plan of `checked` over the rows `connection` reads, whose latest
/// install is `latest` (R3 to R6): equal bytes no change, a version not
/// above `schema_version_conflict`.
fn plan_between(
    connection: &Connection,
    domain: &str,
    latest: &Latest,
    checked: &CheckedSchema,
) -> Result<Plan, Refusal> {
    let pin = checked.pin();
    let from = PlanPin {
        version: to_u64(latest.version)?,
        sha256: latest.sha256.clone(),
    };
    if latest.sha256 == pin.sha256 {
        return Ok(Plan::unchanged(domain, Some(from), pin));
    }
    if to_i64(pin.version)? <= latest.version {
        return Err(Refusal::new("schema_version_conflict"));
    }
    let installed = Schema::parse(&latest.bytes).map_err(|_| Refusal::store_failure())?;
    let b = checked.schema();
    let raws = diff(&schema_json(&installed)?, &schema_json(b)?);
    let mut heads = Heads {
        connection,
        types: BTreeMap::new(),
    };
    let mut changes = Vec::new();
    for Raw {
        kind,
        pointer,
        breaking,
        touch,
    } in raws
    {
        let touched = if breaking {
            heads.touched(&touch, b)?
        } else {
            Vec::new()
        };
        let mut keys: Vec<String> = touched.iter().map(|(_, k)| k.clone()).collect();
        keys.sort();
        keys.truncate(MAX_PLAN_KEYS);
        changes.push(PlanChange {
            kind,
            pointer,
            breaking,
            heads: u64::try_from(touched.len()).map_err(|_| Refusal::store_failure())?,
            keys,
            migration: covering(kind, &touch, &b.migrations),
            touch,
            touched,
        });
    }
    let mut uncovered: Vec<String> = Vec::new();
    for c in &changes {
        if c.breaking && c.heads > 0 && c.migration.is_none() && !uncovered.contains(&c.pointer) {
            uncovered.push(c.pointer.clone());
        }
    }
    Ok(Plan {
        domain: domain.to_string(),
        from: Some(from),
        to: PlanPin {
            version: pin.version,
            sha256: pin.sha256.clone(),
        },
        breaking: changes.iter().any(|c| c.breaking),
        changes,
        uncovered,
    })
}

/// The gate of a planned install (R8): `None` for the latest install's bytes
/// (a no-op), else the plan, after the version, the commit form (R14),
/// `migration_missing` and `plan_not_accepted`.
fn gate(
    connection: &Connection,
    domain: &str,
    checked: &CheckedSchema,
    install: &Install,
) -> Result<(Plan, bool), Refusal> {
    let latest = latest_row(connection)?;
    let pin = checked.pin();
    if latest.sha256 == pin.sha256 {
        return Ok((plan_between(connection, domain, &latest, checked)?, false));
    }
    if to_i64(pin.version)? <= latest.version {
        return Err(Refusal::new("schema_version_conflict"));
    }
    if latest.source_path.is_some() && install.source_path.is_none() {
        return Err(Refusal::new("install_requires_commit"));
    }
    let plan = plan_between(connection, domain, &latest, checked)?;
    if !plan.uncovered.is_empty() {
        return Err(Refusal::new("migration_missing"));
    }
    if plan.breaking && install.request.is_none() {
        return Err(Refusal::new("plan_not_accepted"));
    }
    Ok((plan, true))
}

/// The migrations of an accepted plan inside the install transaction (R9):
/// each head a covered change touches, once, in change order and then key
/// order, gets its fields with every covering migration in index order; a
/// head left equal gets no row, another one row under B's version. The
/// answer is the number of rows.
fn migrate(
    tx: &Connection,
    domain: &str,
    plan: &Plan,
    checked: &CheckedSchema,
    next: &SchemaSet,
    ingested_at: u64,
) -> Result<u64, Refusal> {
    let b = checked.schema();
    let digest = plan.sha256();
    let mut order: Vec<(&str, &str)> = Vec::new();
    let mut by_head: BTreeMap<(&str, &str), BTreeSet<usize>> = BTreeMap::new();
    for change in &plan.changes {
        let Some(i) = change.migration else {
            continue;
        };
        for (t, k) in &change.touched {
            let indexes = by_head.entry((t.as_str(), k.as_str())).or_default();
            if indexes.is_empty() {
                order.push((t, k));
            }
            indexes.insert(i);
        }
    }
    let mut migrated = 0;
    for (t, k) in order {
        let Some(head) = read_head(tx, domain, t, k)?.filter(|h| !h.retracted) else {
            return Err(Refusal::store_failure());
        };
        let mut fields = head.fields.clone();
        let mut retract = false;
        let mut first = None;
        for i in by_head.get(&(t, k)).into_iter().flatten() {
            let before = (retract, fields.clone());
            match b.migrations.get(*i) {
                Some(Migration::Drop { property: None, .. }) => retract = true,
                Some(Migration::Drop {
                    property: Some(p), ..
                }) => {
                    fields.remove(p);
                }
                Some(Migration::Backfill {
                    property, value, ..
                }) => {
                    fields.insert(property.clone(), Knowledge::Value(value.clone()));
                }
                Some(Migration::Narrow {
                    property, value, ..
                }) => {
                    if value.is_null() {
                        fields.remove(property);
                    } else {
                        fields.insert(property.clone(), Knowledge::Value(value.clone()));
                    }
                }
                Some(Migration::Retire { .. }) => {}
                None => return Err(Refusal::store_failure()),
            }
            if first.is_none() && before != (retract, fields.clone()) {
                first = Some(*i);
            }
        }
        let Some(first) = first.filter(|_| retract || fields != head.fields) else {
            continue;
        };
        let change = if retract {
            fields = BTreeMap::new();
            Change::Retraction
        } else {
            next.validate_fields(t, &fields)
                .map_err(|v| Refusal::schema(vec![v]))?;
            Change::Update
        };
        let row = read_head_row(tx, domain, &head)?;
        let edit = Edit {
            object_type: t.to_string(),
            key: k.to_string(),
            scope: head.scope.clone(),
            observation: Observation {
                revision: format!("schema-{}", b.version),
                source_revision: digest.clone(),
                observed_at: row.observed_at,
                fresh_until: row.fresh_until,
                change,
                supersedes: Some(head.revision.clone()),
                coverage: row.coverage,
                fields,
                lineage: Lineage {
                    artifact_sha256: digest.clone(),
                    pointer: format!("/migrations/{first}"),
                },
            },
            ingested_at,
        };
        write_edit(tx, domain, &edit, b.version)?;
        migrated += 1;
    }
    Ok(migrated)
}

impl Store {
    /// The candidate checked as [`Store::install_schema`] checks it, and
    /// the set it makes.
    fn check_candidate(&self, bytes: &[u8]) -> Result<(CheckedSchema, SchemaSet), Refusal> {
        let candidate = Schema::parse(bytes).map(|s| s.domain).unwrap_or_default();
        let checked = Schema::check_bytes(bytes, &other_types(&self.set, &candidate))
            .map_err(Refusal::schema)?;
        let next = self
            .set
            .with_domain(checked.clone())
            .map_err(Refusal::schema)?;
        Ok((checked, next))
    }

    /// The plan of a candidate schema against its domain's latest install
    /// (`specs/ont/schema-plan.md` R3 to R7), over one snapshot of the
    /// domain's file; writes nothing. A domain without a file has `from`
    /// none and no change.
    pub fn plan_schema(&self, bytes: &[u8]) -> Result<Plan, Refusal> {
        let (checked, _) = self.check_candidate(bytes)?;
        let domain = checked.pin().domain.clone();
        if !self.files.contains_key(&domain) {
            return Ok(Plan::unchanged(&domain, None, checked.pin()));
        }
        let snapshot = self.snapshot(&domain)?;
        let latest = latest_row(snapshot.connection())?;
        plan_between(snapshot.connection(), &domain, &latest, &checked)
    }

    /// Install a schema through its plan (`specs/ont/schema-plan.md` R8,
    /// R9), under the directory lock of R10 held to the answer: the set
    /// check, the candidate check, a first install with the plan's digest;
    /// else the gate over a snapshot at the pin read under the lock, the
    /// copy into `backup` verified against that pin, and one IMMEDIATE
    /// transaction that repeats the gate over its own rows and writes the
    /// install row, the views and the migrations.
    pub fn install_planned(
        &mut self,
        bytes: &[u8],
        install: &Install,
        backup: Option<&Path>,
    ) -> Result<Planned, Refusal> {
        if self.read_only {
            return Err(Refusal::store_failure());
        }
        let candidate = Schema::parse(bytes).map(|s| s.domain).unwrap_or_default();
        let _lock = self.lock_for_install(&candidate)?;
        let (checked, next) = self.check_candidate(bytes)?;
        let domain = checked.pin().domain.clone();
        if !self.files.contains_key(&domain) {
            let plan = Plan::unchanged(&domain, None, checked.pin());
            let first = Install {
                plan_sha256: Some(plan.sha256()),
                ..install.clone()
            };
            let pin = self.install_first(bytes, &checked, &first, next)?;
            return Ok(Planned {
                pin,
                changed: true,
                plan,
                migrated: 0,
                backed_up: false,
            });
        }
        // The gate before the backup, at the pin read under the lock.
        let reader = open_reader(&self.dir, &domain)?;
        let fresh = refresh(&reader, &domain, &self.set)?;
        let read = fresh
            .as_ref()
            .unwrap_or(&self.set)
            .pin(&domain)
            .cloned()
            .ok_or_else(Refusal::store_failure)?;
        let snapshot = Snapshot::begin(reader, &domain, Some(&read), false)?;
        let (plan, proceed) = gate(snapshot.connection(), &domain, &checked, install)?;
        drop(snapshot);
        if !proceed {
            return Ok(Planned {
                pin: checked.pin().clone(),
                changed: false,
                plan,
                migrated: 0,
                backed_up: false,
            });
        }
        let mut backed_up = false;
        if let Some(target) = backup {
            self.backup_to(&domain, target)?;
            verify_copy(target, &read)?;
            backed_up = true;
        }
        let Store { files, set, .. } = self;
        let connection = files.get_mut(&domain).ok_or_else(Refusal::store_failure)?;
        let tx = db(connection.transaction_with_behavior(TransactionBehavior::Immediate))?;
        let next = match refresh(&tx, &domain, set)? {
            Some(fresh) => fresh
                .with_domain(checked.clone())
                .map_err(Refusal::schema)?,
            None => next,
        };
        let (plan, proceed) = gate(&tx, &domain, &checked, install)?;
        if !proceed {
            return Ok(Planned {
                pin: checked.pin().clone(),
                changed: false,
                plan,
                migrated: 0,
                backed_up,
            });
        }
        let row = Install {
            plan_sha256: Some(plan.sha256()),
            ..install.clone()
        };
        let (pin, _) = install_in(&tx, bytes, &checked, &row)?;
        let migrated = migrate(&tx, &domain, &plan, &checked, &next, install.installed_at)?;
        db(tx.commit())?;
        *set = next;
        Ok(Planned {
            pin,
            changed: true,
            plan,
            migrated,
            backed_up,
        })
    }
}
