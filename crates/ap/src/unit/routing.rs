//! The routing map (`specs/ap/routing.md`): the policy's optional member `routing` (the order of the tiers, the
//! size bound, the lowest implementer and verifier tier for each kind of work and size, and the bar on a tier's
//! stop-and-repair rate), its reader, the live bars (the open or planned findings of the detector `ap-routing`)
//! and the three tests a unit's tiers meet where `ap unit add`, `amend` and `ready` apply and where the dispatch
//! pass would start a stage: `tier_not_in_order`, `tier_below_map`, `tier_over_bar` and
//! `verifier_same_family`, and the floors of a Claude-authored unit (`claude_verifiers`, R15):
//! `effort_below_floor`.
use crate::host::{Failure, System, fail};
use crate::store::{self, work::values};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The detector of the bars' findings (R6).
pub const DETECTOR: &str = "ap-routing";
/// The beginning of a bar's finding key (R6).
pub const KEY_PREFIX: &str = "routing-bar-";

/// One tier of the order: `[runtime, model]`.
pub type Pair = (String, String);

/// The lowest implementer and verifier tier of one size, as indexes into the order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lowest {
    pub implementer: usize,
    pub verifier: usize,
}
/// One row of the map: the lowest tiers of a small and of a large unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub small: Lowest,
    pub large: Lowest,
}
/// The bar on a tier's stop-and-repair rate (R2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bar {
    pub rate: f64,
    pub window_days: u64,
    pub min_merged: u64,
}
/// The member `routing` as read (R2).
#[derive(Debug, Clone, PartialEq)]
pub struct Routing {
    pub order: Vec<Pair>,
    pub large_lines: u64,
    pub map: BTreeMap<String, Row>,
    pub bar: Bar,
    /// The efforts an implementer tier may name (R1, R5); None when the member is absent.
    pub implementer_efforts: Option<Vec<String>>,
    /// `cross_family` (R1, R5): a verifier never on its implementer's runtime; false when absent.
    pub cross_family: bool,
    /// `claude_verifiers` (R1, R15): the verifier floors of a Claude-authored unit; None when absent.
    pub claude_verifiers: Option<ClaudeVerifiers>,
    /// The policy's `units.approval.guarded` patterns, its strings in order (R15); empty when absent. Read here
    /// only to tell a guarded unit; the reader `units` validates the member.
    pub guarded: Vec<String>,
}
/// One floor of `claude_verifiers` (R15): the lowest verifier tier, as an index into the order, and the lowest
/// effort of both tiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Floor {
    pub verifier: usize,
    pub effort: String,
}
/// The member `routing.claude_verifiers` as read (R1, R15): the floor of a guarded, of a large and of a small unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeVerifiers {
    pub guarded: Floor,
    pub large: Floor,
    pub small: Floor,
}
/// The runtime whose units meet the floors of `claude_verifiers` (R15).
pub const CLAUDE: &str = "claude";
/// The paths a unit is guarded by without the policy's list (R15): the engine, the schema and the deployment.
const GUARDED_ALWAYS: [&str; 3] = ["engine/**", "ontology/**", "deploy/**"];

/// The efforts an `agy` model name may end in after its last `-` (R5).
const EFFORT_WORDS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

fn invalid(member: &str, why: &str) -> Failure {
    fail("policy_invalid", "policy", json!(format!("{member} {why}")))
}
/// The members of `v`, which must be exactly `names`.
fn exactly(v: &Value, names: &[&str], at: &str) -> Result<(), Failure> {
    exactly_and(v, names, &[], at)
}
/// The members of `v`: every one of `names`, and of `optional` any.
fn exactly_and(v: &Value, names: &[&str], optional: &[&str], at: &str) -> Result<(), Failure> {
    let o = v
        .as_object()
        .ok_or_else(|| invalid(at, "is not an object"))?;
    for k in o.keys() {
        if !names.contains(&k.as_str()) && !optional.contains(&k.as_str()) {
            return Err(invalid(&format!("{at}.{k}"), "is not a member"));
        }
    }
    for n in names {
        if !o.contains_key(*n) {
            return Err(invalid(&format!("{at}.{n}"), "is missing"));
        }
    }
    Ok(())
}
/// A pair `[runtime, model]`: two texts of 1 to 80 bytes, as a unit's tier holds them.
fn pair(v: &Value, at: &str) -> Result<Pair, Failure> {
    fn word(w: &Value) -> Option<&str> {
        w.as_str().filter(|t| (1..=80).contains(&t.len()))
    }
    match v.as_array().map(Vec::as_slice) {
        Some([r, m]) => match (word(r), word(m)) {
            (Some(r), Some(m)) => Ok((r.to_owned(), m.to_owned())),
            _ => Err(invalid(at, "is not a pair of two texts of 1 to 80 bytes")),
        },
        _ => Err(invalid(at, "is not a pair [runtime, model]")),
    }
}
/// A tier of the map: a pair of the order, as its index.
fn tier_in(order: &[Pair], v: &Value, at: &str) -> Result<usize, Failure> {
    let p = pair(v, at)?;
    order
        .iter()
        .position(|o| *o == p)
        .ok_or_else(|| invalid(at, "is not a pair of routing.order"))
}
fn lowest(order: &[Pair], v: &Value, at: &str) -> Result<Lowest, Failure> {
    exactly(v, &["implementer", "verifier"], at)?;
    Ok(Lowest {
        implementer: tier_in(order, &v["implementer"], &format!("{at}.implementer"))?,
        verifier: tier_in(order, &v["verifier"], &format!("{at}.verifier"))?,
    })
}
fn integer(v: &Value, range: std::ops::RangeInclusive<u64>, at: &str) -> Result<u64, Failure> {
    v.as_u64().filter(|n| range.contains(n)).ok_or_else(|| {
        invalid(
            at,
            &format!(
                "is not an integer from {} to {}",
                range.start(),
                range.end()
            ),
        )
    })
}

/// The reader `routing` (R2): None when the policy has no member `routing`; `policy_invalid` (field `policy`, the
/// detail beginning with the member) for any other form than R2's.
pub fn routing(policy: &Value) -> Result<Option<Routing>, Failure> {
    let Some(r) = policy.get("routing") else {
        return Ok(None);
    };
    exactly_and(
        r,
        &["order", "large_lines", "map", "bar"],
        &["implementer_efforts", "cross_family", "claude_verifiers"],
        "routing",
    )?;
    let list = r["order"]
        .as_array()
        .filter(|l| (2..=20).contains(&l.len()))
        .ok_or_else(|| invalid("routing.order", "is not a list of 2 to 20 pairs"))?;
    let mut order: Vec<Pair> = vec![];
    for (i, v) in list.iter().enumerate() {
        let p = pair(v, &format!("routing.order.{i}"))?;
        if order.contains(&p) {
            return Err(invalid(&format!("routing.order.{i}"), "is named twice"));
        }
        order.push(p);
    }
    let large_lines = integer(&r["large_lines"], 100..=5_000, "routing.large_lines")?;
    let rows = r["map"]
        .as_object()
        .ok_or_else(|| invalid("routing.map", "is not an object"))?;
    let mut map = BTreeMap::new();
    for (kind, row) in rows {
        let at = format!("routing.map.{kind}");
        if kind != "default" && values::UnitKind::parse(kind).is_none() {
            return Err(invalid(&at, "is not a unit kind of the schema or default"));
        }
        exactly(row, &["small", "large"], &at)?;
        let small = lowest(&order, &row["small"], &format!("{at}.small"))?;
        let large = lowest(&order, &row["large"], &format!("{at}.large"))?;
        map.insert(kind.clone(), Row { small, large });
    }
    if !map.contains_key("default") {
        return Err(invalid("routing.map.default", "is missing"));
    }
    let b = &r["bar"];
    exactly(b, &["rate", "window_days", "min_merged"], "routing.bar")?;
    let rate = b["rate"]
        .as_f64()
        .filter(|x| *x > 0.0 && *x <= 1.0)
        .ok_or_else(|| invalid("routing.bar.rate", "is not a number above 0 and at most 1"))?;
    let bar = Bar {
        rate,
        window_days: integer(&b["window_days"], 1..=92, "routing.bar.window_days")?,
        min_merged: integer(&b["min_merged"], 1..=100, "routing.bar.min_merged")?,
    };
    let implementer_efforts = match r.get("implementer_efforts") {
        None => None,
        Some(v) => Some(efforts(v)?),
    };
    let cross_family = match r.get("cross_family") {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| invalid("routing.cross_family", "is not true or false"))?,
    };
    let claude_verifiers = match r.get("claude_verifiers") {
        None => None,
        Some(v) => Some(claude_verifiers(&order, v)?),
    };
    let guarded = policy
        .pointer("/units/approval/guarded")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    Ok(Some(Routing {
        order,
        large_lines,
        map,
        bar,
        implementer_efforts,
        cross_family,
        claude_verifiers,
        guarded,
    }))
}

/// The member `routing.claude_verifiers` (R1): an object of exactly `guarded`, `large` and `small`, each a triple
/// `[runtime, model, effort]` whose pair is one of the order and whose effort is an effort word.
fn claude_verifiers(order: &[Pair], v: &Value) -> Result<ClaudeVerifiers, Failure> {
    const AT: &str = "routing.claude_verifiers";
    exactly(v, &["guarded", "large", "small"], AT)?;
    let floor = |size: &str| -> Result<Floor, Failure> {
        let at = format!("{AT}.{size}");
        let t = v[size]
            .as_array()
            .filter(|l| l.len() == 3)
            .ok_or_else(|| invalid(&at, "is not a triple [runtime, model, effort]"))?;
        let verifier = tier_in(order, &json!([t[0], t[1]]), &at)?;
        let effort = t[2]
            .as_str()
            .filter(|e| EFFORT_WORDS.contains(e))
            .ok_or_else(|| {
                invalid(
                    &format!("{at}.2"),
                    "is not one of low, medium, high, xhigh, max",
                )
            })?;
        Ok(Floor {
            verifier,
            effort: effort.to_owned(),
        })
    };
    Ok(ClaudeVerifiers {
        guarded: floor("guarded")?,
        large: floor("large")?,
        small: floor("small")?,
    })
}

/// Whether a unit is guarded (R15): a reason of `crate::unit::risk::high_reasons` (the kind `schema`, the class
/// `effect`, a pattern of the policy's `units.approval.guarded` met, a protected path) or a pattern of its write set
/// that meets `engine/**`, `ontology/**` or `deploy/**`.
pub fn guarded(r: &Routing, u: &Value) -> bool {
    let mut patterns = r.guarded.clone();
    patterns.extend(GUARDED_ALWAYS.iter().map(|g| (*g).to_owned()));
    !super::risk::high_reasons(u, &patterns).is_empty()
}

/// The floor of `claude_verifiers` a unit meets (R15): None without the member or when its implementer's runtime is
/// not `claude`; else the floor of a guarded unit, of a large one, or of a small one, in that order.
pub fn claude_floor<'a>(r: &'a Routing, u: &Value, large: bool) -> Option<&'a Floor> {
    let cv = r.claude_verifiers.as_ref()?;
    if u["implementer"]["runtime"] != CLAUDE {
        return None;
    }
    Some(if guarded(r, u) {
        &cv.guarded
    } else if large {
        &cv.large
    } else {
        &cv.small
    })
}

/// The rank of an effort word, None for another text (R15).
fn effort_rank(e: &str) -> Option<usize> {
    EFFORT_WORDS.iter().position(|w| *w == e)
}

/// The member `routing.implementer_efforts` (R1): 1 to 10 texts of 1 to 80 bytes, none twice.
fn efforts(v: &Value) -> Result<Vec<String>, Failure> {
    const AT: &str = "routing.implementer_efforts";
    let list = v
        .as_array()
        .filter(|l| (1..=10).contains(&l.len()))
        .ok_or_else(|| invalid(AT, "is not a list of 1 to 10 texts of 1 to 80 bytes"))?;
    let mut out: Vec<String> = vec![];
    for (i, e) in list.iter().enumerate() {
        let e = e
            .as_str()
            .filter(|t| (1..=80).contains(&t.len()))
            .ok_or_else(|| invalid(AT, "is not a list of 1 to 10 texts of 1 to 80 bytes"))?;
        if out.iter().any(|o| o == e) {
            return Err(invalid(&format!("{AT}.{i}"), "is named twice"));
        }
        out.push(e.to_owned());
    }
    Ok(out)
}

/// The member `routing` of the host's policy file for `ap unit add`, `amend` and `ready` (R3): None when the file
/// is absent or has no member; `policy_invalid` (field `policy`) when it cannot be read, is not one JSON object or
/// the member is of another form.
pub fn of_host(s: &impl System) -> Result<Option<Routing>, Failure> {
    match crate::work::policy(s)? {
        Some(p) => routing(&p),
        None => Ok(None),
    }
}

/// The key of the bar's finding of a tier and a kind (R6).
pub fn bar_key(runtime: &str, model: &str, kind: &str) -> String {
    format!("{KEY_PREFIX}{runtime}-{model}-{kind}")
}

/// The live bars (R6): the keys of the findings of the detector `ap-routing` whose key begins `routing-bar-` and
/// whose state is `open` or `planned`, from one search of findings.
pub fn live_bars(s: &mut impl System, store: Option<&str>) -> Result<BTreeSet<String>, Failure> {
    let all = vec![json!({"eq": ["detector", DETECTOR]})];
    let found = store::at(store::search(s, store, "finding", all), "findings")?;
    Ok(found
        .into_iter()
        .filter(|(k, f)| {
            k.starts_with(KEY_PREFIX)
                && f["detector"] == DETECTOR
                && (f["state"] == "open" || f["state"] == "planned")
        })
        .map(|(k, _)| k)
        .collect())
}

/// Whether the unit is checked (R3): it has a kind and both tiers, each with a runtime and a model.
pub fn checked(u: &Value) -> bool {
    let tier = |k: &str| u[k]["runtime"].is_string() && u[k]["model"].is_string();
    u["kind"].is_string() && tier("implementer") && tier("verifier")
}

fn pair_value(p: &Pair) -> Value {
    json!([p.0, p.1])
}

/// The effort test of R5: with the member `implementer_efforts`, an implementer tier whose `effort` is not in the
/// list, or whose runtime is `agy` and whose model ends in an effort word not in the list, is `effort_not_allowed`.
/// Ok without the member or for a unit without an implementer tier; it reads neither the kind nor the verifier.
pub fn effort(r: &Routing, u: &Value) -> Result<(), Failure> {
    let Some(list) = &r.implementer_efforts else {
        return Ok(());
    };
    let t = &u["implementer"];
    if !t.is_object() {
        return Ok(());
    }
    let allowed = |e: &str| list.iter().any(|a| a == e);
    let named = t["effort"].as_str().unwrap_or_default();
    let in_model = (t["runtime"] == "agy")
        .then(|| t["model"].as_str().unwrap_or_default())
        .and_then(|m| m.rsplit_once('-'))
        .map(|(_, w)| w)
        .filter(|w| EFFORT_WORDS.contains(w));
    if !allowed(named) || in_model.is_some_and(|w| !allowed(w)) {
        return Err(fail(
            "effort_not_allowed",
            "implementer",
            json!({"allowed": list}),
        ));
    }
    Ok(())
}

/// The tests of a unit's tiers (R3 to R5): the implementer's effort first, then for a checked unit the three tests,
/// the implementer's before the verifier's: the first refusal, or Ok for a unit that passes. `live` are the live
/// bars. The family test here admits nothing; `check_unit` and the dispatch pass run it with R5's admission and
/// then [`map_tests`].
pub fn judge(r: &Routing, live: &BTreeSet<String>, u: &Value) -> Result<(), Failure> {
    effort(r, u)?;
    family(r, u, |_| false)?;
    map_tests(r, live, u)
}

/// The three tests of R5 over a checked unit (`tier_not_in_order`, `tier_below_map`, `tier_over_bar`), the
/// implementer's before the verifier's, each tier then meeting the effort floor of a Claude-authored unit
/// (`effort_below_floor`, R15), whose verifier tier floor replaces the row's; Ok for a unit that is not checked.
pub fn map_tests(r: &Routing, live: &BTreeSet<String>, u: &Value) -> Result<(), Failure> {
    if !checked(u) {
        return Ok(());
    }
    let kind = u["kind"].as_str().unwrap_or_default();
    let row = r.map.get(kind).or_else(|| r.map.get("default"));
    let Some(row) = row else {
        return Ok(());
    };
    let large = u["estimate_lines"]
        .as_u64()
        .is_some_and(|n| n >= r.large_lines);
    let lowest = if large { row.large } else { row.small };
    // A Claude-authored unit: the floor of `claude_verifiers` replaces the row's verifier tier (R15).
    let floor = claude_floor(r, u, large);
    let verifier_low = floor.map_or(lowest.verifier, |f| f.verifier);
    for (field, low) in [
        ("implementer", lowest.implementer),
        ("verifier", verifier_low),
    ] {
        let t = &u[field];
        let p: Pair = (
            t["runtime"].as_str().unwrap_or_default().to_owned(),
            t["model"].as_str().unwrap_or_default().to_owned(),
        );
        let Some(at) = r.order.iter().position(|o| *o == p) else {
            let order: Vec<Value> = r.order.iter().map(pair_value).collect();
            return Err(fail("tier_not_in_order", field, json!({"order": order})));
        };
        if at < low {
            return Err(fail(
                "tier_below_map",
                field,
                json!({"lowest": pair_value(&r.order[low])}),
            ));
        }
        if field == "implementer" {
            let key = bar_key(&p.0, &p.1, kind);
            if live.contains(&key) {
                let free = r.order[low..]
                    .iter()
                    .find(|o| !live.contains(&bar_key(&o.0, &o.1, kind)))
                    .map_or(Value::Null, pair_value);
                return Err(fail(
                    "tier_over_bar",
                    "implementer",
                    json!({"finding": key, "lowest": free}),
                ));
            }
        }
        // The effort floor of R15, after the tier's other tests.
        if let Some(f) = floor {
            // An effort of another text ranks None, below every word.
            if effort_rank(t["effort"].as_str().unwrap_or_default()) < effort_rank(&f.effort) {
                return Err(fail(
                    "effort_below_floor",
                    field,
                    json!({"lowest": f.effort}),
                ));
            }
        }
    }
    Ok(())
}

/// The family test of R5, right after the effort test: with `cross_family`, first refuses any `agy` implementer
/// whose model family (`crate::review::family_of`) is not `google` even when the unit omits a `verifier` tier, and
/// when both runtimes are present admits `agy` + `agy` iff the implementer is `google` and the verifier has a known
/// non-`google` family (`agy/gemini-*` + `agy/claude-opus-5-5-high`), while refusing same single-family runtimes
/// (`claude`, `codex`), unknown family on `agy`, or equal known family across any runtime with `verifier_same_family`.
pub fn family(r: &Routing, u: &Value, _admit: impl FnOnce(&str) -> bool) -> Result<(), Failure> {
    if !r.cross_family {
        return Ok(());
    }
    let runtime = |field: &str| u[field]["runtime"].as_str();
    let imp_fam = u["implementer"]["model"]
        .as_str()
        .and_then(crate::review::family_of);
    let ver_fam = u["verifier"]["model"]
        .as_str()
        .and_then(crate::review::family_of);
    if runtime("implementer") == Some("agy") && imp_fam != Some("google") {
        let mut detail = json!({"implementer": "agy"});
        if runtime("verifier").is_some_and(|v| v != "agy")
            && let (Some(im), Some(vm)) = (imp_fam, ver_fam)
            && im == vm
        {
            detail["family"] = json!(im);
        }
        return Err(fail("verifier_same_family", "verifier", detail));
    }
    let (Some(i), Some(v)) = (runtime("implementer"), runtime("verifier")) else {
        return Ok(());
    };
    if i == "agy" && v == "agy" {
        if imp_fam == Some("google") && ver_fam.is_some_and(|vm| vm != "google") {
            return Ok(());
        }
        return Err(fail(
            "verifier_same_family",
            "verifier",
            json!({"implementer": i}),
        ));
    }
    if i == v {
        return Err(fail(
            "verifier_same_family",
            "verifier",
            json!({"implementer": i}),
        ));
    }
    if let (Some(im), Some(vm)) = (imp_fam, ver_fam)
        && im == vm
    {
        return Err(fail(
            "verifier_same_family",
            "verifier",
            json!({"implementer": i, "family": im}),
        ));
    }
    Ok(())
}

/// The satisfiability test of R17 over the member alone: with `cross_family`, every author tier the map admits, at
/// every admitted effort, has at least one admitted verifier that [`judge`] accepts. `admit` answers whether the
/// policy's model lists admit a model. The first author without a verifier, as the text of the refusal, or None.
pub fn unreviewable(r: &Routing, admit: impl Fn(&str) -> bool) -> Option<String> {
    if !r.cross_family {
        return None;
    }
    let efforts: Vec<&str> = match &r.implementer_efforts {
        Some(list) => list.iter().map(String::as_str).collect(),
        None => EFFORT_WORDS[..3].to_vec(),
    };
    let order: Vec<&Pair> = r.order.iter().filter(|p| admit(&p.1)).collect();
    let live = BTreeSet::new();
    let tier = |p: &Pair, effort: &str| json!({"runtime": p.0, "model": p.1, "effort": effort});
    for (kind, row) in &r.map {
        for (size, lines, lowest) in [("small", 0, row.small), ("large", r.large_lines, row.large)]
        {
            // An engine path makes a unit guarded (R15); the other path is one no list guards.
            for path in ["src/a.rs", "engine/**"] {
                for author in &order {
                    let at = r.order.iter().position(|p| p == *author);
                    if at < Some(lowest.implementer) {
                        continue;
                    }
                    for effort_word in &efforts {
                        let mut u = json!({"kind": kind, "estimate_lines": lines,
                            "write_set": [path], "implementer": tier(author, effort_word)});
                        if effort(r, &u).is_err() || family(r, &u, |_| false).is_err() {
                            continue;
                        }
                        // A verifier's effort is tested by a floor alone, which the highest word meets.
                        let judged = order.iter().any(|v| {
                            u["verifier"] = tier(v, "max");
                            judge(r, &live, &u).is_ok()
                        });
                        if !judged {
                            return Some(format!(
                                "routing: a {size} unit of kind {kind} on {path} written by {}/{} at effort {effort_word} has no admissible verifier of another family",
                                author.0, author.1
                            ));
                        }
                    }
                }
            }
        }
    }
    None
}

/// Same-family admission override is disabled under fail-closed `routing.cross_family == true`
/// (`specs/ap/routing.md` R5, `specs/ap/policy.md` R22): never admits same-family via `others_short`.
pub fn admitted(
    _s: &mut impl System,
    _policy: &Value,
    _store: Option<&str>,
    _family: &str,
) -> bool {
    false
}

/// Whether the policy's `routing.cross_family` is `true` (R1): a look then never runs on the runtime of the work
/// it judges (`specs/ap/policy.md` R22). An unreadable or absent member is `false`.
pub fn cross_family(policy: &Value) -> bool {
    policy
        .pointer("/routing/cross_family")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// The `waits_on` of the dispatch pass for a refusal of `judge` (R8).
pub fn wait_text(f: &Failure) -> String {
    match f.code {
        "tier_over_bar" => format!(
            "tier over bar: {}",
            f.detail["finding"].as_str().unwrap_or_default()
        ),
        "tier_below_map" => "tier below map".into(),
        "effort_not_allowed" => "effort not allowed".into(),
        "verifier_same_family" => "verifier same family".into(),
        "effort_below_floor" => "effort below floor".into(),
        _ => "tier not in order".into(),
    }
}

/// Checks `ontology.qualified` for a unit of kind `schema` (`specs/ap/routing.md` R16).
/// When `ontology` is absent or `ontology.qualified` is empty, nothing is tested.
/// Both `implementer` and `verifier` pairs present on the unit must be in `ontology.qualified`,
/// else `tier_not_qualified` (field `implementer` or `verifier`, detail `{"qualified": [...]}`).
pub fn check_qualified(policy: &Value, u: &Value) -> Result<(), Failure> {
    if u["kind"] != "schema" {
        return Ok(());
    }
    let Some(qualified) = crate::policy::ontology(policy)? else {
        return Ok(());
    };
    if qualified.is_empty() {
        return Ok(());
    }
    let list: Vec<Value> = qualified.iter().map(pair_value).collect();
    for field in ["implementer", "verifier"] {
        let t = &u[field];
        // Missing tiers are skipped here; `ready_unit` enforces `tiers_missing` in the store.
        let (Some(runtime), Some(model)) = (t["runtime"].as_str(), t["model"].as_str()) else {
            continue;
        };
        if !qualified.iter().any(|(c, m)| c == runtime && m == model) {
            return Err(fail(
                "tier_not_qualified",
                field,
                json!({"qualified": list}),
            ));
        }
    }
    Ok(())
}

/// The check of `ap unit add` and `amend` (R3): with the host's member `routing`, the effort test over
/// every unit with an implementer tier, then one search of the findings and the three tests over the unit `u` as the
/// op leaves it; nothing without the member, and no search for a unit without a kind and both tiers.
pub fn check_unit(s: &mut impl System, store: Option<&str>, u: &Value) -> Result<(), Failure> {
    let Some(policy) = crate::work::policy(s)? else {
        return Ok(());
    };
    let Some(r) = routing(&policy)? else {
        return Ok(());
    };
    effort(&r, u)?;
    family(&r, u, |_| false)?;
    if !checked(u) {
        return Ok(());
    }
    let live = live_bars(s, store)?;
    map_tests(&r, &live, u)
}

/// The check of `ap unit ready` and `program_first` (R7, R16): runs the `routing` checks when present,
/// then checks `ontology.qualified` for units of kind `schema` even when `routing` is absent.
pub fn check_ready(s: &mut impl System, store: Option<&str>, u: &Value) -> Result<(), Failure> {
    let Some(policy) = crate::work::policy(s)? else {
        return Ok(());
    };
    if let Some(r) = routing(&policy)? {
        effort(&r, u)?;
        family(&r, u, |_| false)?;
        if checked(u) {
            let live = live_bars(s, store)?;
            map_tests(&r, &live, u)?;
        }
    }
    check_qualified(&policy, u)
}
