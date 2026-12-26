//! The function `cost` (`specs/ap/measure.md` R9, R10): what a window of UTC days cost, from the runs' `days`, the
//! merged units' `merge_unit` log and the API credit's runs. It reads the store only.
use super::sessions::day_start;
use crate::host::{Failure, System, error, fail, id, ont_within, unread};
use crate::store;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

const BY: [&str; 6] = ["role", "intent", "unit", "day", "runtime", "account"];
const STAGES: [&str; 4] = ["implementer", "fixer", "verifier", "reviewer"];
const LEAD: [&str; 2] = ["lead", "writer"];
/// The tokens of a run that are its context: what each call reads.
const CONTEXT: [&str; 3] = ["input_tokens", "cache_read_tokens", "cache_write_tokens"];
/// `ont read` domain and per-batch item cap (`engine/specs/ont/read-sql.md` R48).
const READ_DOMAIN: &str = "work";
const READ_BATCH_MAX: usize = 32;
pub(super) const DAY: u64 = 86_400;

/// Minimal `select` field list for `run` heads given `(by, intent)`.
fn run_select(w: &Window) -> Vec<&'static str> {
    let mut sel = vec![
        "role",
        "days",
        "started_at",
        "ended_at",
        "duration_seconds",
        "measured_at",
        "status",
        "settled_usd_micros",
        "reserved_usd_micros",
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
    ];
    if w.by == "intent" || w.intent.is_some() {
        sel.push("intent");
        sel.push("unit");
    } else if w.by == "unit" {
        sel.push("unit");
    }
    if w.intent.is_some() {
        sel.push("session");
    }
    if w.by == "runtime" {
        sel.push("runtime");
    }
    if w.by == "account" {
        sel.push("account");
    }
    sel
}

/// Flatten engine field entries (`{"kind":"value","value":v}`) into plain JSON values.
/// Candidate to share via `crates/ap/src/store.rs` alongside `lifecycle/intent-show-read`.
fn field_values(fields: &Map<String, Value>) -> Value {
    fields
        .iter()
        .map(|(k, v)| {
            let val = if v["kind"] == "value" {
                v["value"].clone()
            } else {
                Value::Null
            };
            (k.clone(), val)
        })
        .collect()
}

/// Append search rows from one `ont search` answer and return the next continuation if any.
fn take_search_page(
    kind: &str,
    answer: &Value,
    prev_cont: Option<&Value>,
    out: &mut Vec<store::Found>,
) -> Result<Option<Value>, Failure> {
    let r = &answer["result"];
    for o in r["objects"]
        .as_array()
        .ok_or_else(|| error("store_answer_unreadable", kind))?
    {
        let key = o["id"]["native_key"].as_str();
        let fields = o["head"]["fields"].as_object();
        let (Some(key), Some(fields)) = (key, fields) else {
            return Err(error("store_answer_unreadable", kind));
        };
        out.push((key.to_owned(), field_values(fields)));
    }
    match &r["continuation"] {
        Value::Null => Ok(None),
        c if prev_cont == Some(c) => Err(error("store_answer_unreadable", kind)),
        c => Ok(Some(c.clone())),
    }
}

/// Append log rows from one `ont log` answer and return the next continuation if any.
fn take_log_page(
    answer: &Value,
    prev_cont: Option<&Value>,
    out: &mut store::Logged,
) -> Result<Option<Value>, Failure> {
    let r = &answer["result"];
    let unreadable = || error("store_answer_unreadable", "log");
    out.rows
        .extend(r["rows"].as_array().ok_or_else(unreadable)?.iter().cloned());
    out.withheld += r["withheld"].as_u64().ok_or_else(unreadable)?;
    match &r["continuation"] {
        Value::Null => Ok(None),
        c if prev_cont == Some(c) => Err(unreadable()),
        c => Ok(Some(c.clone())),
    }
}

/// One independent read stream batched by `cost` via `ont read` (`engine/specs/ont/read-sql.md` R48).
/// Future consolidation candidate with `lifecycle/intent-show-read`: move `read_list`
/// (plus `call_store` `"read"` arm for door service) into `crates/ap/src/store.rs`.
enum ReadJob {
    IntentGet {
        key: String,
    },
    Search {
        slot: usize,
        kind: &'static str,
        filter: Option<Value>,
        select: Vec<&'static str>,
        limit: u64,
        continuation: Option<Value>,
    },
    Log {
        action: &'static str,
        domain: &'static str,
        since: String,
        until: String,
        limit: u64,
        continuation: Option<Value>,
    },
}

impl ReadJob {
    fn to_item(&self) -> Value {
        match self {
            ReadJob::IntentGet { key } => {
                json!({"op": "get", "request": {"id": id("intent", key)}})
            }
            ReadJob::Search {
                kind,
                filter,
                select,
                limit,
                continuation,
                ..
            } => {
                let mut req = json!({"object_type": kind, "limit": limit, "select": select});
                if let Some(f) = filter {
                    req["where"] = f.clone();
                }
                if let Some(c) = continuation {
                    req["continuation"] = c.clone();
                }
                json!({"op": "search", "request": req})
            }
            ReadJob::Log {
                action,
                domain,
                since,
                until,
                limit,
                continuation,
            } => {
                let mut req = json!({
                    "action_type": action,
                    "outcome": "applied",
                    "parameters": true,
                    "domain": domain,
                    "since": since,
                    "until": until,
                    "limit": limit,
                });
                if let Some(c) = continuation {
                    req["continuation"] = c.clone();
                }
                json!({"op": "log", "request": req})
            }
        }
    }
    fn field(&self) -> &'static str {
        match self {
            ReadJob::IntentGet { .. } => "intent",
            ReadJob::Search { kind, .. } => kind,
            ReadJob::Log { .. } => "log",
        }
    }
    fn halvable_error(f: &Failure) -> bool {
        f.code == "process_failed"
            && (f.detail["cause"] == "output_too_large" || f.detail["cause"] == "timeout")
    }
}

struct CostReads {
    lead_session: Option<String>,
    /// Slots: 0 = running runs, 1 = ended_at >= floor runs, 2 = units, 3 = merges.
    searches: [Vec<store::Found>; 4],
    merge_log: store::Logged,
}

/// Run a single remaining job through the normal per-command path (preserving halving/retry).
fn run_single_job(
    s: &mut impl System,
    st: Option<&str>,
    job: ReadJob,
    out: &mut CostReads,
) -> Result<(), Failure> {
    match job {
        ReadJob::IntentGet { key } => {
            let fields = store::get(s, st, "intent", &key)?
                .ok_or_else(|| error("unknown_intent", "intent"))?;
            out.lead_session = fields["lead_session"]
                .as_str()
                .filter(|l| !l.is_empty())
                .map(str::to_owned);
        }
        ReadJob::Search {
            slot,
            kind,
            filter,
            select,
            limit,
            continuation,
        } => {
            let mut cur_limit = limit;
            let mut cur_cont = continuation;
            loop {
                let mut q = json!({"object_type": kind, "limit": cur_limit, "select": select});
                if let Some(f) = &filter {
                    q["where"] = f.clone();
                }
                if let Some(c) = &cur_cont {
                    q["continuation"] = c.clone();
                }
                let reply = ont_within(s, &json!({"store": st}), &["search"], &q, 5_000);
                let v: Value = match reply {
                    Err(f) if ReadJob::halvable_error(&f) && cur_limit > 1 => {
                        cur_limit = (cur_limit / 2).max(1);
                        continue;
                    }
                    Err(f) => return Err(f),
                    Ok(r) => {
                        let parsed: Value = serde_json::from_slice(&r.bytes)
                            .map_err(|_| unread("store_answer_unreadable", "search", &r.bytes))?;
                        if parsed["status"] == "refused" && parsed["code"].is_string() {
                            return Err(fail(store::REFUSED, "search", parsed));
                        }
                        if !r.success || parsed["status"] != "ok" {
                            return Err(error("store_answer_unreadable", "search"));
                        }
                        parsed
                    }
                };
                match take_search_page(kind, &v, cur_cont.as_ref(), &mut out.searches[slot])? {
                    None => break,
                    Some(c) => cur_cont = Some(c),
                }
            }
        }
        ReadJob::Log {
            action,
            domain,
            since,
            until,
            limit,
            continuation,
        } => {
            let mut cur_cont = continuation;
            loop {
                let mut q = json!({
                    "action_type": action,
                    "outcome": "applied",
                    "parameters": true,
                    "domain": domain,
                    "since": since,
                    "until": until,
                    "limit": limit,
                });
                if let Some(c) = &cur_cont {
                    q["continuation"] = c.clone();
                }
                let r = ont_within(s, &json!({"store": st}), &["log"], &q, 30_000)?;
                let v: Value = serde_json::from_slice(&r.bytes)
                    .map_err(|_| unread("store_answer_unreadable", "log", &r.bytes))?;
                if v["status"] == "refused" && v["code"].is_string() {
                    return Err(fail(store::REFUSED, "log", v));
                }
                if !r.success || v["status"] != "ok" {
                    return Err(error("store_answer_unreadable", "log"));
                }
                match take_log_page(&v, cur_cont.as_ref(), &mut out.merge_log)? {
                    None => break,
                    Some(c) => cur_cont = Some(c),
                }
            }
        }
    }
    Ok(())
}

/// Execute `jobs` in waves: when 2+ independent reads are pending, send them together in one
/// `ont read` call (one process start, one snapshot); a lone remaining job uses its single command.
fn execute_cost_reads(
    s: &mut impl System,
    st: Option<&str>,
    mut jobs: Vec<ReadJob>,
) -> Result<CostReads, Failure> {
    let mut out = CostReads {
        lead_session: None,
        searches: [vec![], vec![], vec![], vec![]],
        merge_log: store::Logged::default(),
    };
    while !jobs.is_empty() {
        if jobs.len() == 1 {
            let job = jobs.remove(0);
            run_single_job(s, st, job, &mut out)?;
            continue;
        }
        let batch_len = jobs.len().min(READ_BATCH_MAX);
        let batch: Vec<ReadJob> = jobs.drain(..batch_len).collect();
        let items: Vec<Value> = batch.iter().map(ReadJob::to_item).collect();
        let body = json!({"domain": READ_DOMAIN, "reads": items});
        let reply = ont_within(s, &json!({"store": st}), &["read"], &body, 5_000);
        let v: Value = match reply {
            Err(f) if ReadJob::halvable_error(&f) => {
                // Combined batch overflowed ANSWER_LIMIT or hit timeout: run pending jobs singly,
                // starting search jobs at half their limit so a failing 1000 page isn't repeated.
                for job in batch {
                    let halved = match job {
                        ReadJob::Search {
                            slot,
                            kind,
                            filter,
                            select,
                            limit,
                            continuation,
                        } => ReadJob::Search {
                            slot,
                            kind,
                            filter,
                            select,
                            limit: (limit / 2).max(1),
                            continuation,
                        },
                        other => other,
                    };
                    run_single_job(s, st, halved, &mut out)?;
                }
                continue;
            }
            Err(f) => return Err(f),
            Ok(r) => {
                let parsed: Value = serde_json::from_slice(&r.bytes)
                    .map_err(|_| unread("store_answer_unreadable", "read", &r.bytes))?;
                if parsed["status"] == "refused" && parsed["code"].is_string() {
                    return Err(fail(store::REFUSED, "read", parsed));
                }
                if !r.success || parsed["status"] != "ok" {
                    return Err(error("store_answer_unreadable", "read"));
                }
                parsed
            }
        };
        let answers = v["answers"]
            .as_array()
            .filter(|a| a.len() == batch.len())
            .ok_or_else(|| error("store_answer_unreadable", "read"))?;
        let mut next_jobs = Vec::new();
        for (job, entry) in batch.into_iter().zip(answers) {
            let answer = &entry["answer"];
            if answer["status"] == "refused" {
                let code = answer["code"].as_str().unwrap_or_default();
                if matches!(code, "read_list_timeout" | "store_busy") {
                    run_single_job(s, st, job, &mut out)?;
                    continue;
                }
                if matches!(job, ReadJob::IntentGet { .. }) && code == "unavailable" {
                    return Err(error("unknown_intent", "intent"));
                }
                return Err(fail(store::REFUSED, job.field(), answer.clone()));
            }
            if entry["exit"].as_u64() != Some(0) || answer["status"] != "ok" {
                return Err(error("store_answer_unreadable", job.field()));
            }
            match job {
                ReadJob::IntentGet { .. } => {
                    let objs = answer["result"]["objects"]
                        .as_array()
                        .ok_or_else(|| error("store_answer_unreadable", "intent"))?;
                    let [o] = objs.as_slice() else {
                        return Err(error("store_answer_unreadable", "intent"));
                    };
                    let head = o["head"]
                        .as_str()
                        .ok_or_else(|| error("store_answer_unreadable", "intent"))?;
                    let obs = o["observations"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|ob| ob["revision"] == head)
                        .ok_or_else(|| error("store_answer_unreadable", "intent"))?;
                    let fields = obs["fields"]
                        .as_object()
                        .ok_or_else(|| error("store_answer_unreadable", "intent"))?;
                    let flat = field_values(fields);
                    out.lead_session = flat["lead_session"]
                        .as_str()
                        .filter(|l| !l.is_empty())
                        .map(str::to_owned);
                }
                ReadJob::Search {
                    slot,
                    kind,
                    filter,
                    select,
                    limit,
                    continuation,
                } => {
                    if let Some(next_cont) = take_search_page(
                        kind,
                        answer,
                        continuation.as_ref(),
                        &mut out.searches[slot],
                    )? {
                        next_jobs.push(ReadJob::Search {
                            slot,
                            kind,
                            filter,
                            select,
                            limit,
                            continuation: Some(next_cont),
                        });
                    }
                }
                ReadJob::Log {
                    action,
                    domain,
                    since,
                    until,
                    limit,
                    continuation,
                } => {
                    if let Some(next_cont) =
                        take_log_page(answer, continuation.as_ref(), &mut out.merge_log)?
                    {
                        next_jobs.push(ReadJob::Log {
                            action,
                            domain,
                            since,
                            until,
                            limit,
                            continuation: Some(next_cont),
                        });
                    }
                }
            }
        }
        next_jobs.append(&mut jobs);
        jobs = next_jobs;
    }
    Ok(out)
}

struct Window {
    since: String,
    until: String,
    by: String,
    intent: Option<String>,
}

/// The window of the parameters `o`: `since` and `until`, UTC days or RFC 3339 timestamps, `since`
/// not after `until`, at most 92 days (R9). `flow` and `share` read their window as `cost` does.
pub(super) fn window(o: &serde_json::Map<String, Value>) -> Result<(String, String), Failure> {
    bounded(o, false)
}

/// `window`, or with `exclusive` the window of `cost`, whose `until` is the day after its last.
/// When `exclusive` is true and `until` is a non-midnight RFC 3339 timestamp strictly after
/// `since`, `until` advances to the next UTC day so that partial UTC day counts in the window.
fn bounded(
    o: &serde_json::Map<String, Value>,
    exclusive: bool,
) -> Result<(String, String), Failure> {
    let invalid = |f: &str| error("invalid_input", f);
    let parse = |name: &str| -> Result<u64, Failure> {
        let d = o.get(name).and_then(Value::as_str);
        let t = d.and_then(|d| {
            if d.len() == 10 {
                day_start(d)
            } else {
                crate::run::parse_rfc3339(d)
            }
        });
        t.ok_or_else(|| invalid(name))
    };
    let (from_sec, to_sec) = (parse("since")?, parse("until")?);
    if to_sec < from_sec {
        return Err(invalid("until"));
    }
    let (from, to_base) = (from_sec - from_sec % DAY, to_sec - to_sec % DAY);
    let to = if exclusive && to_sec > from_sec && !to_sec.is_multiple_of(DAY) {
        to_base.checked_add(DAY).ok_or_else(|| invalid("until"))?
    } else {
        to_base
    };
    if (to - from) / DAY + u64::from(!exclusive) > 92 {
        return Err(invalid("until"));
    }
    let day = |t| crate::watch::utc(t)[..10].to_owned();
    Ok((day(from), day(to)))
}

/// The day before `since` (UTC `YYYY-MM-DD`), the floor `cost` and `share` pass to their
/// date-filtered `run` search and `run_in_window`.
fn run_window_floor(since: &str) -> String {
    day_start(since)
        .map(|t| crate::watch::utc(t.saturating_sub(DAY))[..10].to_owned())
        .unwrap_or_else(|| since.to_owned())
}

/// Whether a `run` head matches the window condition: `ended_at` at or after `floor`,
/// `started_at` at or after `floor`, or `ended_at` unresolved. Matches the engine's `Tri`
/// evaluation (`engine/crates/ont/src/search.rs`, `eval_with_key`) except that
/// `store::values` flattens non-value kinds to JSON `null`, so an invalid
/// `{"kind":"value","value":null}` head cannot be told apart from an unresolved `ended_at`
/// (`run.ended_at` is `utc_time`, so valid heads never hold `value: null`); per-head
/// `stale`/`partial` do not change `eval_with_key` membership and are not carried by `Found`.
fn run_in_window(fields: &Value, floor: &str) -> bool {
    let ge = |k: &str| {
        fields
            .get(k)
            .and_then(Value::as_str)
            .is_some_and(|v| v >= floor)
    };
    let ended_unresolved = fields.get("ended_at").is_none_or(Value::is_null);
    ge("ended_at") || ge("started_at") || ended_unresolved
}

/// Read `run` heads via two `all`-wrapped searches (`status == "running"` by index and `ended_at >= floor`
/// for the R32 second scan), join them by key, and filter the joined set with `run_in_window`.
pub(super) fn read_runs_in_window(
    s: &mut impl System,
    st: Option<&str>,
    since: &str,
    select: &[&str],
) -> Result<Vec<store::Found>, Failure> {
    let floor = run_window_floor(since);
    let mut sel: Vec<&str> = select.to_vec();
    for need in ["started_at", "ended_at"] {
        if !sel.contains(&need) {
            sel.push(need);
        }
    }
    let running = json!({"all": [{"eq": ["status", "running"]}]});
    let ended = json!({"all": [{"ge": ["ended_at", floor]}]});
    let mut joined = BTreeMap::new();
    for filter in [running, ended] {
        let (rows, _) = store::search_every_filtered(s, st, "run", Some(filter), Some(&sel))?;
        for (key, fields) in rows {
            joined.entry(key).or_insert(fields);
        }
    }
    Ok(joined
        .into_iter()
        .filter(|(_, fields)| run_in_window(fields, &floor))
        .collect())
}

fn parameters(p: &Value) -> Result<Window, Failure> {
    let invalid = |f: &str| error("invalid_input", f);
    let o = p.as_object().ok_or_else(|| invalid("stdin"))?;
    if let Some(k) = o
        .keys()
        .find(|k| !["since", "until", "by", "intent"].contains(&k.as_str()))
    {
        return Err(invalid(k));
    }
    let (since, until) = bounded(o, true)?;
    let by = match o.get("by") {
        None | Some(Value::Null) => "role".to_owned(),
        Some(Value::String(b)) if BY.contains(&b.as_str()) => b.clone(),
        Some(_) => return Err(invalid("by")),
    };
    let intent = match o.get("intent") {
        None | Some(Value::Null) => None,
        Some(Value::String(i)) if !i.is_empty() && i.len() <= 512 => Some(i.clone()),
        Some(_) => return Err(invalid("intent")),
    };
    Ok(Window {
        since,
        until,
        by,
        intent,
    })
}

fn key_of(v: &Value) -> Option<String> {
    v["native_key"].as_str().map(str::to_owned)
}
/// Micro-dollars as USD rounded to 0.01 once.
fn usd(micros: i64) -> f64 {
    ((micros as f64) / 10_000.0).round() / 100.0
}
/// A sum over the merged units, rounded to 0.01; null when none merged.
fn per(n: f64, merged: usize) -> Value {
    match merged {
        0 => Value::Null,
        m => json!((n / m as f64 * 100.0).round() / 100.0),
    }
}
/// Micro-dollars over the merged units, in USD rounded to 0.01 once; null when none merged.
fn per_usd(micros: i64, merged: usize) -> Value {
    match merged {
        0 => Value::Null,
        m => json!(usd((micros as f64 / m as f64).round() as i64)),
    }
}

#[derive(Default)]
struct Group {
    micros: i64,
    messages: u64,
    runs: BTreeSet<String>,
}

/// `cost` over the store `st` (the engine's default when none) with the parameters `p`.
pub(super) fn cost(s: &mut impl System, st: Option<&str>, p: &Value) -> Result<Value, Failure> {
    let w = parameters(p)?;
    let floor = run_window_floor(&w.since);
    let sel = run_select(&w);
    let need_units = w.intent.is_some() || w.by == "intent";
    let mut jobs = Vec::with_capacity(6);
    // Queue cheap reads first so `ont read`'s 5 s budget (`read-sql.md` R48) never cuts them off.
    if let Some(i) = &w.intent {
        jobs.push(ReadJob::IntentGet { key: i.clone() });
    }
    let mf = json!({"all": [{"eq": ["outcome", "landed"]}, {"ge": ["closed_at", w.since]}, {"lt": ["closed_at", w.until]}]});
    jobs.push(ReadJob::Search {
        slot: 3,
        kind: "merge",
        filter: Some(mf),
        select: vec!["outcome", "closed_at", "intent", "unit"],
        limit: store::BULK_PAGE,
        continuation: None,
    });
    if w.since != w.until {
        let ts = |d: &str| format!("{d}T00:00:00Z");
        jobs.push(ReadJob::Log {
            action: "merge_unit",
            domain: READ_DOMAIN,
            since: ts(&w.since),
            until: ts(&w.until),
            limit: store::BULK_PAGE,
            continuation: None,
        });
    }
    if need_units {
        let unit_sel = if w.intent.is_some() {
            vec!["state", "intent"]
        } else {
            vec!["intent"]
        };
        jobs.push(ReadJob::Search {
            slot: 2,
            kind: "unit",
            filter: None,
            select: unit_sel,
            limit: store::BULK_PAGE,
            continuation: None,
        });
    }
    jobs.push(ReadJob::Search {
        slot: 0,
        kind: "run",
        filter: Some(json!({"all": [{"eq": ["status", "running"]}]})),
        select: sel.clone(),
        limit: store::BULK_PAGE,
        continuation: None,
    });
    jobs.push(ReadJob::Search {
        slot: 1,
        kind: "run",
        filter: Some(json!({"all": [{"ge": ["ended_at", floor]}]})),
        select: sel,
        limit: store::BULK_PAGE,
        continuation: None,
    });
    let mut fetched = execute_cost_reads(s, st, jobs)?;
    let lead_session = fetched.lead_session;
    let [running_runs, ended_runs, unit_rows, merges] =
        fetched.searches.each_mut().map(std::mem::take);
    let mut joined = BTreeMap::new();
    for (key, fields) in running_runs.into_iter().chain(ended_runs) {
        joined.entry(key).or_insert(fields);
    }
    let runs: Vec<store::Found> = joined
        .into_iter()
        .filter(|(_, fields)| run_in_window(fields, &floor))
        .collect();
    let units: BTreeMap<String, Value> = unit_rows.into_iter().collect();
    let intent_of = |f: &Value| -> Option<String> {
        key_of(&f["intent"]).or_else(|| {
            let unit = key_of(&f["unit"])?;
            key_of(&units.get(&unit)?["intent"])
        })
    };
    // With `intent`, a run of the Lead without a unit counts also when its session is the intent's `lead_session`
    // (R10), so a Lead of two intents counts toward each; it is then grouped under the given intent.
    let led = |f: &Value| -> bool {
        lead_session.is_some()
            && LEAD.contains(&f["role"].as_str().unwrap_or_default())
            && f["unit"].is_null()
            && f["session"].as_str() == lead_session.as_deref()
    };
    let intent_in = |f: &Value| -> Option<String> {
        match led(f) {
            true => w.intent.clone(),
            false => intent_of(f),
        }
    };
    let mine: Vec<&(String, Value)> = runs
        .iter()
        .filter(|(_, f)| w.intent.is_none() || intent_of(f) == w.intent || led(f))
        .collect();
    let in_window = |d: &str| w.since.as_str() <= d && d < w.until.as_str();
    let mut groups: BTreeMap<Option<String>, Group> = BTreeMap::new();
    let (mut total, mut stages, mut lead, mut writer, mut subagent, mut lead_refusals) =
        (0i64, 0i64, 0i64, 0i64, 0i64, 0u64);
    let mut lead_context = 0f64;
    for (k, f) in &mine {
        let role = f["role"].as_str().unwrap_or_default();
        if role == "lead" {
            // A run's tokens are of its whole life: the window takes its share of the run's messages.
            let messages = |all: bool| -> u64 {
                (f["days"].as_array().into_iter().flatten())
                    .filter(|d| all || d["day"].as_str().is_some_and(in_window))
                    .map(|d| d["messages"].as_u64().unwrap_or(0))
                    .sum()
            };
            let tokens: i64 = CONTEXT.iter().filter_map(|k| f[*k].as_i64()).sum();
            lead_context += tokens as f64 * messages(false) as f64 / messages(true).max(1) as f64;
        }
        for d in f["days"].as_array().into_iter().flatten() {
            let Some(day) = d["day"].as_str().filter(|d| in_window(d)) else {
                continue;
            };
            let micros = d["usd_micros"].as_i64().unwrap_or(0);
            let key = match w.by.as_str() {
                "role" => Some(role.to_owned()),
                "intent" => intent_in(f),
                "unit" => key_of(&f["unit"]),
                "runtime" => f["runtime"].as_str().map(str::to_owned),
                "account" => f["account"].as_str().map(str::to_owned),
                _ => Some(day.to_owned()),
            };
            let g = groups.entry(key).or_default();
            g.micros += micros;
            g.messages += d["messages"].as_u64().unwrap_or(0);
            g.runs.insert(k.clone());
            total += micros;
            if STAGES.contains(&role) {
                stages += micros;
            }
            if role == "lead" {
                lead += micros;
            }
            if role == "writer" {
                writer += micros;
            }
            if role == "subagent" {
                subagent += micros;
            }
            if role == "lead" {
                lead_refusals += d["refusals"].as_u64().unwrap_or(0);
            }
        }
    }
    let mut listed: Vec<Value> = vec![];
    let mut last = None;
    for (key, g) in groups {
        let v =
            json!({"key": key, "usd": usd(g.micros), "messages": g.messages, "runs": g.runs.len()});
        match key {
            Some(_) => listed.push(v),
            None => last = Some(v),
        }
    }
    listed.extend(last);
    let merged = if w.since == w.until {
        0
    } else {
        let log = &fetched.merge_log;
        let ok_unit = |u: &String| match w.intent.as_deref() {
            Some(i) => units.get(u).is_some_and(|f| {
                f["state"] == "merged" && key_of(&f["intent"]).as_deref() == Some(i)
            }),
            None => true,
        };
        if log.withheld > 0 {
            0
        } else {
            let mut seen = BTreeSet::new();
            for r in &log.rows {
                let d = r["submitted_at"].as_str().and_then(|t| t.get(..10));
                if let Some(u) = key_of(&r["parameters"]["unit"])
                    .filter(|u| d.is_some_and(in_window) && ok_unit(u))
                {
                    seen.insert(u);
                }
            }
            seen.len()
        }
    };
    // A landed pull request is a merge object with outcome `landed`, with or without a unit.
    let landed = merges
        .iter()
        .filter(|(_, m)| {
            m["outcome"] == "landed"
                && m["closed_at"]
                    .as_str()
                    .and_then(|t| t.get(..10))
                    .is_some_and(in_window)
                && (w.intent.is_none() || intent_of(m) == w.intent)
        })
        .count();
    let from = day_start(&w.since).unwrap_or(0);
    let to = day_start(&w.until).unwrap_or(0);
    let (mut settled, mut reserved) = (0i64, 0i64);
    for (_, fields) in runs.iter().filter(|(_, f)| f["role"] == "batch") {
        let at = fields["started_at"].as_str().and_then(crate::watch::epoch);
        if !at.is_some_and(|t| from <= t && t < to) {
            continue;
        }
        match (
            fields["status"] == "closed",
            fields["settled_usd_micros"].as_i64(),
        ) {
            (true, Some(s)) => settled = settled.saturating_add(s),
            _ => {
                reserved =
                    reserved.saturating_add(fields["reserved_usd_micros"].as_i64().unwrap_or(0))
            }
        }
    }
    // R10: a run started in the window that has no `measured_at`, or (a union, a run counts once) one that holds a token
    // member above 0 and no spend in its `days` in the window (a run priced 0 for want of a row, or one whose spend
    // falls on its end day after the window).
    let unmeasured = mine
        .iter()
        .filter(|(_, f)| {
            f["started_at"]
                .as_str()
                .and_then(|t| t.get(..10))
                .is_some_and(in_window)
                && (f["measured_at"].is_null()
                    || (holds_tokens(f) && !spends_in_window(f, &in_window))
                    || (!holds_tokens(f) && seconds(f) > 10))
        })
        .count();
    let share = match total.saturating_sub(subagent) {
        0 => Value::Null,
        t => json!((lead as f64 / t as f64 * 1000.0).round() / 10.0),
    };
    Ok(
        json!({"since": w.since, "until": w.until, "by": w.by, "intent": w.intent, "groups": listed,
        "total_usd": usd(total), "merged": merged,
        "usd_a_pr": per_usd(total, merged), "usd_stages_a_pr": per_usd(stages, merged),
        "usd_lead_a_pr": per_usd(lead, merged), "usd_subagent_a_pr": per_usd(subagent, merged),
        "usd_writer_a_pr": per_usd(writer, merged), "lead_share": share,
        "landed": landed, "usd_a_landed_pr": per_usd(total, landed),
        "lead_context_tokens_a_landed_pr": per(lead_context.round(), landed),
        "lead_refusals_a_pr": per(lead_refusals as f64, merged),
        "api": {"settled_usd": usd(settled), "reserved_usd": usd(reserved)}, "unmeasured": unmeasured}),
    )
}

/// A run object with a token member above 0 (`input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_write_tokens`).
fn holds_tokens(run: &Value) -> bool {
    [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
    ]
    .iter()
    .any(|k| run[*k].as_i64().is_some_and(|n| n > 0))
}

/// How long the run took: its `duration_seconds`, else from `started_at` to `ended_at`, else 0.
fn seconds(run: &Value) -> u64 {
    let at = |k: &str| run[k].as_str().and_then(crate::watch::epoch);
    run["duration_seconds"].as_u64().unwrap_or_else(|| {
        at("started_at")
            .zip(at("ended_at"))
            .map_or(0, |(from, to)| to.saturating_sub(from))
    })
}

/// A `days` entry of the run in the window holds spend.
fn spends_in_window(run: &Value, in_window: &impl Fn(&str) -> bool) -> bool {
    run["days"].as_array().into_iter().flatten().any(|d| {
        d["day"].as_str().is_some_and(in_window) && d["usd_micros"].as_i64().is_some_and(|m| m > 0)
    })
}
