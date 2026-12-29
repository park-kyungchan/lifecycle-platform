//! The function `flow` (`specs/ap/measure.md` R11): how an intent's merged units of a window flowed, from the rows of
//! `ap status --indicators`, the units' reviews of kind `page`, and read-only verifier disagreement & recall telemetry
//! across both `merged` and `stopped` units of the intent. It reads the store only.
use super::cost::{DAY, window};
use super::sessions::day_start;
use crate::host::{Failure, System, error};
use crate::status::{self, Call};
use crate::store;
use crate::watch::epoch;
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// The parameters of `flow` and `share` (R9, R11, R12): the window and the intent, which `flow` requires and `share`
/// may leave out; no other member (`flow`'s `by` is read apart, R17).
pub(super) fn parameters(
    p: &Value,
    intent_required: bool,
) -> Result<(String, String, Option<String>), Failure> {
    let invalid = |f: &str| error("invalid_input", f);
    let o = p.as_object().ok_or_else(|| invalid("stdin"))?;
    if let Some(k) = o
        .keys()
        .find(|k| !["since", "until", "intent"].contains(&k.as_str()))
    {
        return Err(invalid(k));
    }
    let (since, until) = window(o)?;
    let intent = match o.get("intent") {
        None | Some(Value::Null) if !intent_required => None,
        Some(Value::String(i)) if !i.is_empty() && i.len() <= 512 => Some(i.clone()),
        _ => return Err(invalid("intent")),
    };
    Ok((since, until, intent))
}

/// The median of the values (the mean of the two middle ones for an even count), null for none: R40's.
fn median(mut v: Vec<u64>) -> Value {
    v.sort_unstable();
    match (v.len(), v.len() / 2) {
        (0, _) => Value::Null,
        (n, m) if !n.is_multiple_of(2) => json!(v[m]),
        (_, m) if (v[m - 1] + v[m]).is_multiple_of(2) => json!((v[m - 1] + v[m]) / 2),
        (_, m) => json!((v[m - 1] + v[m]) as f64 / 2.0),
    }
}
/// `n` over `of` rounded to `places` (1, 100 or 1000 steps); null with nothing to divide by.
fn ratio(n: usize, of: usize, steps: f64) -> Value {
    match of {
        0 => Value::Null,
        d => json!((n as f64 / d as f64 * steps).round() / steps),
    }
}

/// Compare two RFC 3339 timestamps chronologically, falling back to byte order if either does not parse.
fn ts_cmp(a: &str, b: &str) -> Ordering {
    match (epoch(a), epoch(b)) {
        (Some(ea), Some(eb)) => ea.cmp(&eb),
        _ => a.cmp(b),
    }
}

/// True when timestamp `a` is strictly prior to timestamp `b`.
fn ts_lt(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && ts_cmp(a, b) == Ordering::Less
}

/// Structured ground-truth defect label extracted from a review or a parsed `stop_unit` `detail` JSON object.
#[derive(Default)]
struct DefectLabel {
    ground_truth: Option<bool>,
    classes: BTreeSet<String>,
}

fn extract_label(obj: &Value) -> DefectLabel {
    let mut label = DefectLabel::default();
    if let Some(b) = obj.get("ground_truth_defect").and_then(Value::as_bool) {
        label.ground_truth = Some(b);
    }
    if let Some(c) = obj
        .get("defect_class")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        label.classes.insert(c.to_owned());
    }
    if let Some(arr) = obj.get("defect_classes").and_then(Value::as_array) {
        for c in arr
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            label.classes.insert(c.to_owned());
        }
    }
    if !label.classes.is_empty() && label.ground_truth.is_none() {
        label.ground_truth = Some(true);
    }
    label
}

fn parse_stop_detail(detail: &Value) -> Value {
    match detail {
        Value::Object(_) => detail.clone(),
        Value::String(s) => {
            let t = s.trim();
            if t.starts_with('{') {
                serde_json::from_str::<Value>(t).unwrap_or(Value::Null)
            } else {
                Value::Null
            }
        }
        _ => Value::Null,
    }
}

/// Unique identifier for a verifier review round: `(unit_key, head, round_id)`.
/// Explicit `round` values use `(true, n)` (preserving valid `round: 0`); missing rounds use `(false, idx + 1)`.
type RoundKey = (String, String, (bool, i64));

struct PacketReview {
    key: String,
    head: String,
    round: Option<i64>,
    round_id: (bool, i64),
    verdict: String,
    closed_at: String,
    label: DefectLabel,
}

struct LateStop {
    submitted_at: String,
    label: DefectLabel,
}

/// Verifier disagreement & recall telemetry across both `merged` and `stopped` units in `[since, until]`.
struct RecallTelemetry {
    late_lead_rejected_rounds: Value,
    verifier_accepted_rounds: Value,
    late_lead_reject_rate: Value,
    recall: Value,
    tp: Value,
    fn_count: Value,
    fp: Value,
    recurring_defect_classes: Value,
    stop_log_cut: bool,
}

/// Landed `merge` rows cached alongside the `(since, until)` window they were read for.
type CachedMerges = ((String, String), Vec<(String, Value)>);

/// Recall-specific cached full-store reads, kept separate so `all_units` can stay borrowed alongside them.
#[derive(Default)]
struct RecallCache {
    stop_log: Option<store::Logged>,
    packet_reviews: Option<Vec<(String, Value)>>,
}

/// Cached full-store reads shared across repeated `flow` evaluations on one store (e.g. `ap measure routing`).
#[derive(Default)]
pub(super) struct FlowSnapshot {
    known_intents: Option<BTreeSet<String>>,
    all_units: Option<Vec<(String, Value)>>,
    merges: Option<CachedMerges>,
    page_reviews: Option<Vec<(String, Value)>>,
    recall: RecallCache,
}

impl FlowSnapshot {
    /// Create a snapshot seeded with intent keys already confirmed to exist by the caller.
    pub(super) fn with_known_intents(intents: BTreeSet<String>) -> Self {
        Self {
            known_intents: Some(intents),
            ..Self::default()
        }
    }
}

fn load_units<'a>(
    slot: &'a mut Option<Vec<(String, Value)>>,
    s: &mut impl System,
    st: Option<&str>,
) -> Result<&'a [(String, Value)], Failure> {
    if let Some(rows) = slot {
        return Ok(rows.as_slice());
    }
    let rows = store::search_every(s, st, "unit", store::STATUS_PAGE)?.0;
    Ok(slot.insert(rows).as_slice())
}

fn load_merges<'a>(
    slot: &'a mut Option<CachedMerges>,
    s: &mut impl System,
    st: Option<&str>,
    since: &str,
    until: &str,
) -> Result<&'a [(String, Value)], Failure> {
    let hit = slot
        .as_ref()
        .is_some_and(|((ws, wu), _)| ws == since && wu == until);
    if !hit {
        // Count landed merges in `[since, until]` (inclusive) via the half-open `[since, until_next)` range.
        let until_next = day_start(until)
            .and_then(|t| t.checked_add(DAY))
            .map(|t| crate::watch::utc(t)[..10].to_owned())
            .unwrap_or_else(|| until.to_owned());
        let mf = json!({"all": [{"eq": ["outcome", "landed"]}, {"ge": ["closed_at", since]}, {"lt": ["closed_at", until_next]}]});
        let msel = ["outcome", "closed_at", "intent", "unit"];
        let rows = store::search_every_filtered(s, st, "merge", Some(mf), Some(&msel))?.0;
        *slot = Some(((since.to_owned(), until.to_owned()), rows));
    }
    match slot {
        Some((_, rows)) => Ok(rows.as_slice()),
        None => Ok(&[]),
    }
}

fn load_reviews<'a>(
    slot: &'a mut Option<Vec<(String, Value)>>,
    s: &mut impl System,
    st: Option<&str>,
    kind: &str,
) -> Result<&'a [(String, Value)], Failure> {
    if let Some(rows) = slot {
        return Ok(rows.as_slice());
    }
    let filter = json!({"all": [{"eq": ["kind", kind]}, {"eq": ["status", "closed"]}]});
    let rows = store::search_every_where(s, st, "review", Some(filter), store::STATUS_PAGE)?.0;
    Ok(slot.insert(rows).as_slice())
}

fn load_stop_log<'a>(
    slot: &'a mut Option<store::Logged>,
    s: &mut impl System,
    st: Option<&str>,
) -> Result<&'a store::Logged, Failure> {
    match slot {
        Some(log) => Ok(log),
        None => Ok(slot.insert(store::logged(s, st, "stop_unit")?)),
    }
}

fn collect_recall(
    s: &mut impl System,
    st: Option<&str>,
    intent: &str,
    snapshot: &mut FlowSnapshot,
    in_window: &dyn Fn(&str) -> bool,
    merged_keys: &BTreeSet<&str>,
    extra_landed: usize,
) -> Result<RecallTelemetry, Failure> {
    let all_units = load_units(&mut snapshot.all_units, s, st)?;
    let mut stopped_units: BTreeMap<String, &Value> = BTreeMap::new();
    for (k, u) in all_units {
        if u["intent"]["native_key"] == intent && u["state"] == "stopped" {
            stopped_units.insert(k.clone(), u);
        }
    }

    let mut stop_log_cut = false;
    let mut late_stops_by_unit: BTreeMap<String, Vec<LateStop>> = BTreeMap::new();
    let mut stopped_in_window: BTreeSet<String> = BTreeSet::new();
    for (k, u) in &stopped_units {
        if u["ended_at"]
            .as_str()
            .and_then(|t| t.get(..10))
            .is_some_and(in_window)
        {
            stopped_in_window.insert(k.clone());
        }
    }

    if !merged_keys.is_empty() || !stopped_units.is_empty() {
        let stop_log = load_stop_log(&mut snapshot.recall.stop_log, s, st)?;
        stop_log_cut = stop_log.withheld > 0;
        for row in &stop_log.rows {
            let params = &row["parameters"];
            let Some(uk) = params["unit"]["native_key"].as_str() else {
                continue;
            };
            let submitted_at = row["submitted_at"].as_str().unwrap_or_default();
            if stopped_units.contains_key(uk) && submitted_at.get(..10).is_some_and(in_window) {
                stopped_in_window.insert(uk.to_owned());
            }
            if params["cause"] == "lead_rejected" {
                let detail = parse_stop_detail(&params["detail"]);
                let label = extract_label(&detail);
                late_stops_by_unit
                    .entry(uk.to_owned())
                    .or_default()
                    .push(LateStop {
                        submitted_at: submitted_at.to_owned(),
                        label,
                    });
            }
        }
    }

    let mut scope_units: BTreeSet<String> = merged_keys.iter().map(|u| (*u).to_owned()).collect();
    scope_units.extend(stopped_in_window);

    let mut reviews_by_unit: BTreeMap<String, Vec<PacketReview>> = BTreeMap::new();
    if !scope_units.is_empty() {
        for (key, r) in load_reviews(&mut snapshot.recall.packet_reviews, s, st, "packet")? {
            let Some(unit) = r["unit"]["native_key"]
                .as_str()
                .filter(|u| scope_units.contains(*u))
            else {
                continue;
            };
            if r["kind"] != "packet" || r["status"] != "closed" {
                continue;
            }
            let text = |m: &str| r[m].as_str().unwrap_or_default().to_owned();
            reviews_by_unit
                .entry(unit.to_owned())
                .or_default()
                .push(PacketReview {
                    key: key.clone(),
                    head: text("head"),
                    round: r.get("round").and_then(Value::as_i64),
                    round_id: (false, 0),
                    verdict: text("verdict"),
                    closed_at: text("closed_at"),
                    label: extract_label(r),
                });
        }
    }

    // Track distinct accepted rounds, per-round ground-truth labels, and defect class counts.
    let mut accepted_rounds: BTreeSet<RoundKey> = BTreeSet::new();
    let mut late_rejected_rounds: BTreeSet<RoundKey> = BTreeSet::new();
    let mut round_verdict: BTreeMap<RoundKey, String> = BTreeMap::new();
    let mut round_label: BTreeMap<RoundKey, DefectLabel> = BTreeMap::new();
    let mut defect_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut round_defect_counted: BTreeSet<(RoundKey, String)> = BTreeSet::new();
    let mut unpaired_defect_counted: BTreeSet<(String, String, String)> = BTreeSet::new();

    for (unit_key, revs) in &mut reviews_by_unit {
        revs.sort_by(|a, b| ts_cmp(&a.closed_at, &b.closed_at).then_with(|| a.key.cmp(&b.key)));
        for (idx, rev) in revs.iter_mut().enumerate() {
            rev.round_id = match rev.round {
                Some(n) => (true, n),
                None => (false, (idx + 1) as i64),
            };
            let rk: RoundKey = (unit_key.clone(), rev.head.clone(), rev.round_id);
            if rev.verdict == "accept" {
                accepted_rounds.insert(rk.clone());
            }
            round_verdict.insert(rk.clone(), rev.verdict.clone());
            let entry = round_label.entry(rk.clone()).or_default();
            if entry.ground_truth.is_none() && rev.label.ground_truth.is_some() {
                entry.ground_truth = rev.label.ground_truth;
            }
            for cls in &rev.label.classes {
                entry.classes.insert(cls.clone());
                if round_defect_counted.insert((rk.clone(), cls.clone())) {
                    *defect_counts.entry(cls.clone()).or_default() += 1;
                }
            }
        }
    }

    for unit_key in &scope_units {
        let Some(stops) = late_stops_by_unit.get_mut(unit_key) else {
            continue;
        };
        stops.sort_by(|a, b| ts_cmp(&a.submitted_at, &b.submitted_at));
        let empty_revs: &[PacketReview] = &[];
        let revs = reviews_by_unit
            .get(unit_key)
            .map_or(empty_revs, Vec::as_slice);
        for stop in stops {
            // Pair with the immediately preceding closed `accept` packet review prior to the stop timestamp.
            let preceding = revs
                .iter()
                .rev()
                .find(|r| r.verdict == "accept" && ts_lt(&r.closed_at, &stop.submitted_at));
            if let Some(rev) = preceding {
                let rk: RoundKey = (unit_key.clone(), rev.head.clone(), rev.round_id);
                late_rejected_rounds.insert(rk.clone());
                let entry = round_label.entry(rk.clone()).or_default();
                if let Some(gt) = stop.label.ground_truth
                    && (gt || entry.ground_truth.is_none())
                {
                    entry.ground_truth = Some(gt);
                }
                for cls in &stop.label.classes {
                    entry.classes.insert(cls.clone());
                    if round_defect_counted.insert((rk.clone(), cls.clone())) {
                        *defect_counts.entry(cls.clone()).or_default() += 1;
                    }
                }
            } else {
                for cls in &stop.label.classes {
                    if unpaired_defect_counted.insert((
                        unit_key.clone(),
                        stop.submitted_at.clone(),
                        cls.clone(),
                    )) {
                        *defect_counts.entry(cls.clone()).or_default() += 1;
                    }
                }
            }
        }
    }

    let mut labeled = 0usize;
    let (mut tp, mut fn_count, mut fp) = (0usize, 0usize, 0usize);
    for (rk, label) in &round_label {
        let Some(actual_defect) = label.ground_truth else {
            continue;
        };
        labeled += 1;
        let verdict = if accepted_rounds.contains(rk) {
            "accept"
        } else {
            round_verdict.get(rk).map(String::as_str).unwrap_or("")
        };
        let predicted_defect = matches!(verdict, "repair" | "reject");
        match (actual_defect, predicted_defect) {
            (true, true) => tp += 1,
            (true, false) => fn_count += 1,
            (false, true) => fp += 1,
            (false, false) => {}
        }
    }

    let mut recurring: Vec<(String, u64)> = defect_counts
        .into_iter()
        .filter(|(_, count)| *count >= 2)
        .collect();
    recurring.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let recurring_defect_classes: Value = recurring
        .into_iter()
        .map(|(cls, count)| {
            json!({
                "defect_class": cls,
                "count": count,
                "promotion_candidate": true,
            })
        })
        .collect();

    let accepted_n = accepted_rounds.len();
    let late_n = late_rejected_rounds.len();
    let no_unit_scope = scope_units.is_empty() && extra_landed > 0;
    let (recall, tp_v, fn_v, fp_v) = if labeled == 0 {
        (Value::Null, Value::Null, Value::Null, Value::Null)
    } else {
        (
            ratio(tp, tp + fn_count, 1000.0),
            json!(tp),
            json!(fn_count),
            json!(fp),
        )
    };
    let (late_v, accepted_v, recurring_v) = if no_unit_scope {
        (Value::Null, Value::Null, Value::Null)
    } else {
        (json!(late_n), json!(accepted_n), recurring_defect_classes)
    };

    Ok(RecallTelemetry {
        late_lead_rejected_rounds: late_v,
        verifier_accepted_rounds: accepted_v,
        late_lead_reject_rate: ratio(late_n, accepted_n, 1000.0),
        recall,
        tp: tp_v,
        fn_count: fn_v,
        fp: fp_v,
        recurring_defect_classes: recurring_v,
        stop_log_cut,
    })
}

/// The group of a unit in `flow` by `tier` (R17): its runtime, model and kind, each ordered with null last.
type Tier<'a> = [(bool, &'a str); 3];

/// `flow`'s groups by tier (R17) over the rows of the indicators: one group for each runtime, model and kind of
/// the rows' `ran` and `kind`, a null one last in its member, as `cost`'s null key is (R10).
fn tiers(rows: &[&Value]) -> Value {
    fn part(v: &Value) -> (bool, &str) {
        (v.as_str().is_none(), v.as_str().unwrap_or_default())
    }
    let mut groups: BTreeMap<Tier, Vec<&Value>> = BTreeMap::new();
    for r in rows {
        let key = [
            part(&r["ran"]["runtime"]),
            part(&r["ran"]["model"]),
            part(&r["kind"]),
        ];
        groups.entry(key).or_default().push(r);
    }
    groups
        .into_values()
        .map(|g| {
            let n = g.len();
            // A row whose `stops` is null (a cut log) counts as no stop (R17); infrastructure
            // `check_not_started` stops (0-step runner failures) are excluded from tier failure bars.
            let stopped = |r: &Value| {
                r["stops"]
                    .as_array()
                    .is_some_and(|c| c.iter().any(|cause| cause != "check_not_started"))
            };
            let repairs = |r: &Value| r["repairs"].as_u64().unwrap_or(0);
            let count = |f: &dyn Fn(&Value) -> bool| g.iter().filter(|r| f(r)).count();
            let either = count(&|r| stopped(r) || repairs(r) > 0);
            json!({"runtime": g[0]["ran"]["runtime"], "model": g[0]["ran"]["model"], "kind": g[0]["kind"],
                "merged": n, "first_accept": ratio(count(&|r| r["first_verdict"] == "accept"), n, 1000.0),
                "units_stopped": count(&stopped),
                "repairs": g.iter().map(|r| repairs(r)).sum::<u64>(),
                "stopped_or_repaired": either, "stop_repair_rate": ratio(either, n, 1000.0)})
        })
        .collect()
}

/// One page look of a unit: when it closed, its key and its verdict.
type Look = (String, String, String);

/// `flow` over the store `st` (the engine's default when none) with the parameters `p`.
pub(super) fn flow(s: &mut impl System, st: Option<&str>, p: &Value) -> Result<Value, Failure> {
    flow_with_snapshot(s, st, p, &mut FlowSnapshot::default())
}

/// Like `flow`, reusing preloaded/cached full-store collections in `snapshot`.
pub(super) fn flow_with_snapshot(
    s: &mut impl System,
    st: Option<&str>,
    p: &Value,
    snapshot: &mut FlowSnapshot,
) -> Result<Value, Failure> {
    let mut rest = p.clone();
    let by = rest.as_object_mut().and_then(|o| o.remove("by"));
    let (since, until, intent) = parameters(&rest, true)?;
    let tier = match by {
        None | Some(Value::Null) => false,
        Some(Value::String(b)) if b == "tier" => true,
        Some(_) => return Err(error("invalid_input", "by")),
    };
    let intent = intent.unwrap_or_default();
    let known = snapshot
        .known_intents
        .as_ref()
        .is_some_and(|set| set.contains(&intent));
    if !known && store::get(s, st, "intent", &intent)?.is_none() {
        return Err(error("unknown_intent", "intent"));
    }
    let indicators = status::execute(s, st, &Call::Indicators(Some(intent.clone())))?;
    let in_window = |d: &str| since.as_str() <= d && d <= until.as_str();
    let rows: Vec<&Value> = indicators["units"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            r["merged_at"]
                .as_str()
                .and_then(|m| m.get(..10))
                .is_some_and(in_window)
        })
        .collect();
    let unit_merged = rows.len();
    let mine: BTreeSet<&str> = rows.iter().filter_map(|r| r["unit"].as_str()).collect();
    let all_units = load_units(&mut snapshot.all_units, s, st)?;
    let unit_intent: BTreeMap<&str, &str> = all_units
        .iter()
        .filter_map(|(k, u)| Some((k.as_str(), u["intent"]["native_key"].as_str()?)))
        .collect();
    // Count landed merges of the intent in `[since, until]` (inclusive) that are not already counted via `rows`.
    let merges = load_merges(&mut snapshot.merges, s, st, &since, &until)?;
    let extra_landed = merges
        .iter()
        .filter(|(_, m)| {
            if m["outcome"] != "landed"
                || !m["closed_at"]
                    .as_str()
                    .and_then(|t| t.get(..10))
                    .is_some_and(in_window)
            {
                return false;
            }
            let unit_key = m["unit"]["native_key"].as_str();
            if unit_key.is_some_and(|u| mine.contains(u)) {
                return false;
            }
            let merge_intent = m["intent"]["native_key"]
                .as_str()
                .or_else(|| unit_key.and_then(|u| unit_intent.get(u).copied()));
            merge_intent == Some(intent.as_str())
        })
        .count();
    let merged = unit_merged + extra_landed;
    let no_unit_merges = unit_merged == 0 && extra_landed > 0;
    let days = (day_start(&until).unwrap_or(0) - day_start(&since).unwrap_or(0)) / DAY + 1;
    let numbers = rows
        .iter()
        .filter_map(|r| r["minutes"].as_u64())
        .collect::<Vec<_>>();
    let verdicts: Vec<&Value> = rows
        .iter()
        .map(|r| &r["first_verdict"])
        .filter(|v| v.is_string())
        .collect();
    let accepted = verdicts.iter().filter(|v| **v == "accept").count();
    let mut stops: BTreeMap<String, u64> = BTreeMap::new();
    let mut stopped = 0;
    for r in &rows {
        let causes = r["stops"].as_array().map_or(&[][..], Vec::as_slice);
        stopped += usize::from(!causes.is_empty());
        for c in causes.iter().filter_map(Value::as_str) {
            *stops.entry(c.to_owned()).or_default() += 1;
        }
    }
    // The page looks of the merged units: their closed reviews of kind `page`, in the order of their closing.
    let mut looks: BTreeMap<String, Vec<Look>> = BTreeMap::new();
    if unit_merged > 0 {
        for (key, r) in load_reviews(&mut snapshot.page_reviews, s, st, "page")? {
            let unit = r["unit"]["native_key"]
                .as_str()
                .filter(|u| mine.contains(u));
            if let Some(unit) = unit
                && r["kind"] == "page"
                && r["status"] == "closed"
            {
                let text = |m: &str| r[m].as_str().unwrap_or_default().to_owned();
                looks.entry(unit.to_owned()).or_default().push((
                    text("closed_at"),
                    key.clone(),
                    text("verdict"),
                ));
            }
        }
    }
    let (mut total, mut after, mut first) = (0, 0, 0);
    for l in looks.values_mut() {
        l.sort();
        total += l.len();
        first += usize::from(l[0].2 == "accept");
        if let Some(n) = l.iter().position(|k| k.2 == "accept") {
            after += l.len() - n - 1;
        }
    }
    let recall = collect_recall(s, st, &intent, snapshot, &in_window, &mine, extra_landed)?;
    let log_cut = rows.iter().any(|r| r["log_cut"] == true) || recall.stop_log_cut;
    let (units_stopped_v, stops_v) = if no_unit_merges {
        (Value::Null, Value::Null)
    } else {
        (json!(stopped), json!(stops))
    };
    let mut answer = json!({"intent": intent, "since": since, "until": until, "merged": merged,
        "merged_a_day": (merged as f64 / days as f64 * 100.0).round() / 100.0,
        "median_minutes": median(numbers),
        "packet_first_accept": ratio(accepted, verdicts.len(), 1000.0),
        "units_stopped": units_stopped_v, "stops": stops_v,
        "page_looks": ratio(total, unit_merged, 100.0),
        "looks_after_accept": ratio(after, unit_merged, 100.0),
        "first_accept": ratio(first, unit_merged, 1000.0),
        "log_cut": log_cut,
        "late_lead_rejected_rounds": recall.late_lead_rejected_rounds,
        "verifier_accepted_rounds": recall.verifier_accepted_rounds,
        "late_lead_reject_rate": recall.late_lead_reject_rate,
        "recall": recall.recall,
        "tp": recall.tp,
        "fn": recall.fn_count,
        "fp": recall.fp,
        "recurring_defect_classes": recall.recurring_defect_classes});
    if tier {
        answer["groups"] = tiers(&rows);
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{Answer, Reply};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn oid(kind: &str, key: &str) -> Value {
        json!({
            "object_type": kind,
            "namespace": {"instance": "vps://palantirkc", "account": "root"},
            "native_key": key,
        })
    }

    fn wrap(fields: &Value) -> Value {
        fields
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
            .collect::<serde_json::Map<String, Value>>()
            .into()
    }

    fn reply(v: &Value) -> Answer {
        let bytes = serde_json::to_vec(v).unwrap();
        Ok(Reply {
            success: v["status"] == "ok",
            exit: None,
            stdout: bytes.clone(),
            bytes,
        })
    }

    struct FlowFake {
        wall: u64,
        objects: BTreeMap<(String, String), Value>,
        log: Vec<Value>,
        calls: Vec<(Vec<String>, Value)>,
    }

    impl FlowFake {
        fn new() -> Self {
            Self {
                wall: 1_795_393_200, // 2026-11-23T00:20:00Z
                objects: BTreeMap::new(),
                log: vec![],
                calls: vec![],
            }
        }

        fn put(&mut self, kind: &str, key: &str, fields: Value) {
            self.objects
                .insert((kind.to_owned(), key.to_owned()), fields);
        }

        fn count_search(&self, kind: &str, filter_eq: Option<(&str, &str)>) -> usize {
            self.calls
                .iter()
                .filter(|(args, body)| {
                    if args.first().map(String::as_str) != Some("search")
                        || body["object_type"] != kind
                    {
                        return false;
                    }
                    match filter_eq {
                        None => body.get("where").is_none(),
                        Some((field, val)) => body["where"]["all"]
                            .as_array()
                            .is_some_and(|all| all.iter().any(|c| c["eq"] == json!([field, val]))),
                    }
                })
                .count()
        }

        fn count_log(&self, action: &str) -> usize {
            self.calls
                .iter()
                .filter(|(args, body)| {
                    args.first().map(String::as_str) == Some("log") && body["action_type"] == action
                })
                .count()
        }

        fn count_get(&self, kind: &str) -> usize {
            self.calls
                .iter()
                .filter(|(args, body)| {
                    args.first().map(String::as_str) == Some("get")
                        && body["id"]["object_type"] == kind
                })
                .count()
        }

        fn matches_where(fields: &Value, body: &Value) -> bool {
            let Some(all) = body["where"]["all"].as_array() else {
                return true;
            };
            all.iter().all(|c| {
                if let Some(eq) = c.get("eq") {
                    fields[eq[0].as_str().unwrap()] == eq[1]
                } else if let Some(inc) = c.get("in") {
                    inc[1]
                        .as_array()
                        .unwrap()
                        .contains(&fields[inc[0].as_str().unwrap()])
                } else if let Some(ge) = c.get("ge") {
                    fields[ge[0].as_str().unwrap()].as_str() >= ge[1].as_str()
                } else if let Some(lt) = c.get("lt") {
                    fields[lt[0].as_str().unwrap()].as_str() < lt[1].as_str()
                } else {
                    false
                }
            })
        }

        fn ok(&self, result: Value) -> Answer {
            reply(&json!({
                "status": "ok",
                "now": self.wall,
                "schema": {"work": {"version": 25}},
                "result": result,
            }))
        }

        fn seed(&mut self) {
            for intent in ["i1", "i2"] {
                self.put("intent", intent, json!({"status": "confirmed"}));
                let uk = format!("{intent}-u1");
                let sk = format!("{intent}-s1");
                self.put(
                    "unit",
                    &uk,
                    json!({"state": "merged", "intent": oid("intent", intent), "class": "plain", "kind": "rust"}),
                );
                self.put(
                    "unit",
                    &sk,
                    json!({"state": "stopped", "intent": oid("intent", intent), "class": "plain", "kind": "rust", "ended_at": "2026-11-18T10:00:00Z"}),
                );
                self.put(
                    "run",
                    &format!("{uk}-impl"),
                    json!({"role": "implementer", "runtime": "claude", "model": "claude-sonnet-4-6", "status": "closed", "started_at": "2026-11-17T08:00:00Z", "unit": oid("unit", &uk)}),
                );
                self.put(
                    "review",
                    &format!("{uk}-pkt-1"),
                    json!({"unit": oid("unit", &uk), "kind": "packet", "status": "closed", "head": "h1", "round": 1, "verdict": "accept", "closed_at": "2026-11-17T08:30:00Z"}),
                );
                self.put(
                    "review",
                    &format!("{uk}-pg-1"),
                    json!({"unit": oid("unit", &uk), "kind": "page", "status": "closed", "verdict": "accept", "closed_at": "2026-11-17T08:40:00Z"}),
                );
                self.put(
                    "review",
                    &format!("{sk}-pkt-1"),
                    json!({"unit": oid("unit", &sk), "kind": "packet", "status": "closed", "head": "hs", "round": 1, "verdict": "accept", "closed_at": "2026-11-18T08:00:00Z"}),
                );
                self.put(
                    "merge",
                    &format!("{intent}-extra"),
                    json!({"outcome": "landed", "closed_at": "2026-11-19T12:00:00Z", "intent": oid("intent", intent)}),
                );
                self.log.push(json!({"action_type": "start_unit", "submitted_at": "2026-11-17T08:00:00Z", "parameters": {"unit": oid("unit", &uk)}}));
                self.log.push(json!({"action_type": "merge_unit", "submitted_at": "2026-11-17T09:00:00Z", "parameters": {"unit": oid("unit", &uk)}}));
                self.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-11-18T09:00:00Z", "parameters": {"unit": oid("unit", &sk), "cause": "lead_rejected", "detail": {"ground_truth_defect": true, "defect_class": "missing_guard"}}}));
            }
            // Extra landed merge in an earlier window to prove merge cache refreshes when window changes.
            self.put(
                "merge",
                "i1-earlier",
                json!({"outcome": "landed", "closed_at": "2026-11-10T12:00:00Z", "intent": oid("intent", "i1")}),
            );
        }
    }

    impl System for FlowFake {
        fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
            assert_eq!(program, "ont");
            self.calls.push((args.to_vec(), input.clone()));
            match args[0].as_str() {
                "search" => {
                    let want = input["object_type"].as_str().unwrap();
                    let objects: Vec<Value> = self
                        .objects
                        .iter()
                        .filter(|((k, _), f)| k == want && Self::matches_where(f, input))
                        .map(
                            |((k, key), f)| json!({"id": oid(k, key), "head": {"fields": wrap(f)}}),
                        )
                        .collect();
                    self.ok(json!({
                        "basis": {"qualified": true},
                        "objects": objects,
                        "continuation": null,
                    }))
                }
                "get" => {
                    let id = &input["id"];
                    let key = (
                        id["object_type"].as_str().unwrap().to_owned(),
                        id["native_key"].as_str().unwrap().to_owned(),
                    );
                    let Some(f) = self.objects.get(&key) else {
                        return reply(&json!({"status": "refused", "code": "unavailable"}));
                    };
                    self.ok(json!({
                        "objects": [{"id": id, "head": "r1", "observations": [{"revision": "r1", "fields": wrap(f)}]}],
                    }))
                }
                "log" => {
                    let action = &input["action_type"];
                    let rows: Vec<Value> = self
                        .log
                        .iter()
                        .filter(|r| r["action_type"] == *action)
                        .cloned()
                        .collect();
                    self.ok(json!({
                        "rows": rows,
                        "withheld": 0,
                        "continuation": null,
                    }))
                }
                other => panic!("unexpected ont {other}"),
            }
        }
        fn environment(&self) -> Vec<(String, String)> {
            vec![]
        }
        fn wall(&self) -> SystemTime {
            UNIX_EPOCH + Duration::from_secs(self.wall)
        }
        fn policy_file(&self) -> Option<PathBuf> {
            None
        }
    }

    #[test]
    fn flow_snapshot_matches_uncached_and_loads_each_collection_once() {
        let mut uncached = FlowFake::new();
        uncached.seed();
        let mut cached = FlowFake::new();
        cached.seed();

        let known: BTreeSet<String> = ["i1", "i2"].into_iter().map(str::to_owned).collect();
        let mut snapshot = FlowSnapshot::with_known_intents(known);

        for intent in ["i1", "i2"] {
            let p = json!({"intent": intent, "since": "2026-11-16", "until": "2026-11-22", "by": "tier"});
            let want = flow(&mut uncached, None, &p).unwrap();
            let got = flow_with_snapshot(&mut cached, None, &p, &mut snapshot).unwrap();
            assert_eq!(got, want, "mismatch for {intent}");
            assert_eq!(got["merged"], json!(2));
            assert_eq!(got["late_lead_rejected_rounds"], json!(1));
        }

        // Uncached scanned each shared full-store collection once per intent (2 each).
        assert_eq!(uncached.count_search("unit", None), 2);
        assert_eq!(
            uncached.count_search("merge", Some(("outcome", "landed"))),
            2
        );
        assert_eq!(uncached.count_search("review", Some(("kind", "page"))), 2);
        assert_eq!(uncached.count_search("review", Some(("kind", "packet"))), 4); // 2 indicators + 2 collect_recall
        assert_eq!(uncached.count_log("stop_unit"), 4); // 2 indicators + 2 collect_recall
        assert_eq!(uncached.count_get("intent"), 4); // 2 flow + 2 indicators head_now

        // Shared FlowSnapshot loaded each shared collection once across both intents.
        assert_eq!(cached.count_search("unit", None), 1);
        assert_eq!(cached.count_search("merge", Some(("outcome", "landed"))), 1);
        assert_eq!(cached.count_search("review", Some(("kind", "page"))), 1);
        assert_eq!(cached.count_search("review", Some(("kind", "packet"))), 3); // 2 indicators + 1 collect_recall
        assert_eq!(cached.count_log("stop_unit"), 3); // 2 indicators + 1 collect_recall
        assert_eq!(cached.count_get("intent"), 2); // 0 flow + 2 indicators head_now

        // Changing the window refreshes the cached merge search while keeping other caches intact.
        let p_old =
            json!({"intent": "i1", "since": "2026-11-09", "until": "2026-11-15", "by": "tier"});
        let want_old = flow(&mut uncached, None, &p_old).unwrap();
        let got_old = flow_with_snapshot(&mut cached, None, &p_old, &mut snapshot).unwrap();
        assert_eq!(got_old, want_old);
        assert_eq!(got_old["merged"], json!(1));
        assert_eq!(cached.count_search("merge", Some(("outcome", "landed"))), 2);
        assert_eq!(cached.count_search("unit", None), 1);
        assert_eq!(cached.count_search("review", Some(("kind", "page"))), 1);
        assert_eq!(cached.count_search("review", Some(("kind", "packet"))), 4); // 3 indicators + 1 collect_recall
        assert_eq!(cached.count_log("stop_unit"), 4); // 3 indicators + 1 collect_recall

        // Unknown intent absent from known_intents still returns unknown_intent via store::get.
        let p_missing = json!({"intent": "missing", "since": "2026-11-16", "until": "2026-11-22"});
        let err = flow_with_snapshot(&mut cached, None, &p_missing, &mut snapshot).unwrap_err();
        assert_eq!((err.code, err.field.as_str()), ("unknown_intent", "intent"));
    }
}
