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

fn collect_recall(
    s: &mut impl System,
    st: Option<&str>,
    intent: &str,
    all_units: &[(String, Value)],
    in_window: &dyn Fn(&str) -> bool,
    merged_keys: &BTreeSet<&str>,
    extra_landed: usize,
) -> Result<RecallTelemetry, Failure> {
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
        let stop_log = store::logged(s, st, "stop_unit")?;
        stop_log_cut = stop_log.withheld > 0;
        for row in stop_log.rows {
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
        let filter = json!({"all": [{"eq": ["kind", "packet"]}, {"eq": ["status", "closed"]}]});
        for (key, r) in
            store::search_every_where(s, st, "review", Some(filter), store::STATUS_PAGE)?.0
        {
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
                    key,
                    head: text("head"),
                    round: r.get("round").and_then(Value::as_i64),
                    round_id: (false, 0),
                    verdict: text("verdict"),
                    closed_at: text("closed_at"),
                    label: extract_label(&r),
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
    let mut rest = p.clone();
    let by = rest.as_object_mut().and_then(|o| o.remove("by"));
    let (since, until, intent) = parameters(&rest, true)?;
    let tier = match by {
        None | Some(Value::Null) => false,
        Some(Value::String(b)) if b == "tier" => true,
        Some(_) => return Err(error("invalid_input", "by")),
    };
    let intent = intent.unwrap_or_default();
    if store::get(s, st, "intent", &intent)?.is_none() {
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
    let all_units = store::search_every(s, st, "unit", store::STATUS_PAGE)?.0;
    let unit_intent: BTreeMap<&str, &str> = all_units
        .iter()
        .filter_map(|(k, u)| Some((k.as_str(), u["intent"]["native_key"].as_str()?)))
        .collect();
    // Count landed merges of the intent in `[since, until]` (inclusive) that are not already counted via `rows`.
    let until_next = day_start(&until)
        .and_then(|t| t.checked_add(DAY))
        .map(|t| crate::watch::utc(t)[..10].to_owned())
        .unwrap_or_else(|| until.clone());
    let mf = json!({"all": [{"eq": ["outcome", "landed"]}, {"ge": ["closed_at", since]}, {"lt": ["closed_at", until_next]}]});
    let msel = ["outcome", "closed_at", "intent", "unit"];
    let merges = store::search_every_filtered(s, st, "merge", Some(mf), Some(&msel))?.0;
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
        let filter = json!({"all": [{"eq": ["kind", "page"]}, {"eq": ["status", "closed"]}]});
        for (key, r) in
            store::search_every_where(s, st, "review", Some(filter), store::STATUS_PAGE)?.0
        {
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
                    key,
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
    let recall = collect_recall(s, st, &intent, &all_units, &in_window, &mine, extra_landed)?;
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
