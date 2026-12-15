//! `ap wave`: read-only wave brief and derived wave result (`specs/ap/wave.md`).
//!
//! Backed by `work@42` SQL functions (`sql_wave_brief`, `sql_wave_result`, `sql_open_questions`)
//! and qualified `ont search` reads on `unit` and `request`. Writes nothing and runs no finding or
//! lesson scan.
use crate::host::{Failure, Host, System, error};
use crate::store::{self, Found, Seen, at};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::Write,
    process::ExitCode,
};

const UNITS: [&str; 8] = [
    "stopped", "accepted", "running", "ready", "draft", "merged", "done", "dropped",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Brief(String),
    Result(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub store: Option<String>,
    pub text: bool,
    pub call: Call,
}

fn plain(k: &str) -> bool {
    !k.starts_with('-') && (1..=512).contains(&k.len()) && !k.chars().any(char::is_control)
}

/// Parses `ap wave <brief|result> <wave> [--store <path>] [--text]` (`specs/ap/wave.md` R1, R2).
pub fn parse(argv: &[OsString]) -> Result<Args, Failure> {
    let usage = || error("usage", "args");
    let (first, rest) = argv.split_first().ok_or_else(usage)?;
    let sub = first.to_str().ok_or_else(usage)?;
    if !matches!(sub, "brief" | "result") {
        return Err(usage());
    }
    let (mut store, mut text, mut wave) = (None, false, None);
    let mut it = rest.iter().map(|a| a.to_str());
    while let Some(arg) = it.next() {
        match arg.ok_or_else(usage)? {
            "--text" if !text => text = true,
            "--store" if store.is_none() => {
                let p = it
                    .next()
                    .flatten()
                    .filter(|p| p.starts_with('/') && !p.chars().any(char::is_control));
                store = Some(p.ok_or_else(usage)?.to_owned());
            }
            k if wave.is_none() && plain(k) => wave = Some(k.to_owned()),
            _ => return Err(usage()),
        }
    }
    let wave = wave.ok_or_else(usage)?;
    let call = match sub {
        "brief" => Call::Brief(wave),
        "result" => Call::Result(wave),
        _ => return Err(usage()),
    };
    Ok(Args { store, text, call })
}

fn opt_str(v: &Value) -> Value {
    match v.as_str() {
        Some(s) if !s.is_empty() => Value::String(s.to_owned()),
        _ => Value::Null,
    }
}

fn req_str<'a>(obj: &'a Value, field: &str) -> Result<&'a str, Failure> {
    obj.get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| error("store_answer_unreadable", "sql_wave_brief"))
}

fn req_i64(obj: &Value, field: &str) -> Result<i64, Failure> {
    obj.get(field)
        .and_then(Value::as_i64)
        .ok_or_else(|| error("store_answer_unreadable", "sql_wave_brief"))
}

/// Calls `ont fn sql_wave_brief` for `wave`, refusing an empty result as `unknown_wave` (R4).
fn fetch_wave_brief(
    s: &mut impl System,
    store: Option<&str>,
    wave: &str,
) -> Result<Value, Failure> {
    let v = at(
        store::function(s, store, "sql_wave_brief", &json!({ "wave": wave })),
        "sql_wave_brief",
    )?;
    let rows = v
        .as_array()
        .ok_or_else(|| error("store_answer_unreadable", "sql_wave_brief"))?;
    let Some(row) = rows.first() else {
        return Err(error("unknown_wave", "wave"));
    };
    if !row.is_object() {
        return Err(error("store_answer_unreadable", "sql_wave_brief"));
    }
    Ok(row.clone())
}

/// Whether `unit` belongs to `wave` (exact match to `sql_wave_brief` / `sql_wave_result`, R6).
fn unit_in_wave(fields: &Value, wave: &str, number: i64, intent: &str) -> bool {
    match fields["wave_ref"]["native_key"].as_str() {
        Some(wr) => wr == wave,
        None => {
            fields["wave"].as_i64() == Some(number)
                && fields["intent"]["native_key"].as_str() == Some(intent)
        }
    }
}

/// Orders wave units topologically by intra-wave `depends_on` edges with ascending key tie-break
/// (R6); any cycle members follow in ascending key order.
fn order_units(units: Vec<Found>) -> Vec<Found> {
    let mut map: BTreeMap<String, Value> = units.into_iter().collect();
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (key, fields) in &map {
        let mut deps = BTreeSet::new();
        for dep in fields["depends_on"].as_array().into_iter().flatten() {
            if let Some(dk) = dep["native_key"].as_str()
                && dk != key
                && map.contains_key(dk)
            {
                deps.insert(dk.to_owned());
            }
        }
        in_degree.insert(key.clone(), deps.len());
        for dk in deps {
            dependents.entry(dk).or_default().push(key.clone());
        }
    }

    let mut ready: BTreeSet<String> = in_degree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(k, _)| k.clone())
        .collect();
    let mut ordered = Vec::with_capacity(map.len());
    while let Some(key) = ready.pop_first() {
        if let Some(fields) = map.remove(&key) {
            ordered.push((key.clone(), fields));
        }
        if let Some(children) = dependents.get(&key) {
            for child in children {
                if let Some(deg) = in_degree.get_mut(child) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert(child.clone());
                    }
                }
            }
        }
    }
    for (key, fields) in map {
        ordered.push((key, fields));
    }
    ordered
}

/// Whether a `current` request is routed to the wave's intent or directly to the wave (R7).
fn request_for_wave(f: &Value, intent_key: &str, wave_key: &str) -> bool {
    match f["route"].as_str() {
        Some("intent") => f["intent"]["native_key"].as_str() == Some(intent_key),
        Some("subject") => {
            let kind = f["subject"]["object_type"].as_str();
            let key = f["subject"]["native_key"].as_str();
            (kind == Some("intent") && key == Some(intent_key))
                || (kind == Some("wave") && key == Some(wave_key))
        }
        _ => false,
    }
}

fn brief(s: &mut impl System, store: Option<&str>, wave: &str) -> Result<Value, Failure> {
    let b = fetch_wave_brief(s, store, wave)?;
    let wave_key = req_str(&b, "wave")?;
    let intent_key = req_str(&b, "intent_key")?;
    let number = req_i64(&b, "number")?;
    let priority = req_i64(&b, "priority")?;
    let state = req_str(&b, "state")?;
    let design_path = req_str(&b, "design_path")?;
    let design_heading = req_str(&b, "design_heading")?;
    let design_digest = req_str(&b, "design_digest")?;
    let limits = req_str(&b, "limits")?;

    let open_questions = at(
        store::function(s, store, "sql_open_questions", &json!({ "wave": wave })),
        "sql_open_questions",
    )?;
    if !open_questions.is_array() {
        return Err(error("store_answer_unreadable", "sql_open_questions"));
    }

    let mut units = at(
        store::search_bulk(s, store, "unit", vec![json!({ "in": ["state", UNITS] })]),
        "units",
    )?;
    units.retain(|(_, f)| unit_in_wave(f, wave_key, number, intent_key));
    let unit_rows: Vec<Value> = order_units(units)
        .into_iter()
        .map(|(k, f)| {
            json!({
                "unit": k,
                "state": f["state"],
                "class": f["class"],
                "kind": f["kind"],
                "pull_request": f["pull_request"],
                "merged_commit": f["merged_commit"],
                "stop_cause": f["stop_cause"],
            })
        })
        .collect();

    let req_filter = vec![
        json!({ "eq": ["status", "current"] }),
        json!({ "in": ["route", ["intent", "subject"]] }),
    ];
    let mut requests = at(
        store::search_limit(
            s,
            store,
            "request",
            req_filter,
            store::STATUS_PAGE,
            &mut Seen::default(),
        ),
        "requests",
    )?;
    requests.retain(|(_, f)| request_for_wave(f, intent_key, wave_key));
    requests.sort_by_key(|(k, f)| {
        (
            f["said_at"].as_str().unwrap_or_default().to_owned(),
            k.clone(),
        )
    });
    let request_rows: Vec<Value> = requests
        .into_iter()
        .map(|(k, f)| {
            json!({
                "request": k,
                "kind": f["kind"],
                "said_at": f["said_at"],
                "words_verified": f["words_verified"],
            })
        })
        .collect();

    Ok(json!({
        "status": "ok",
        "wave": wave_key,
        "intent": intent_key,
        "number": number,
        "priority": priority,
        "state": state,
        "design": {
            "path": design_path,
            "heading": design_heading,
            "digest": design_digest,
        },
        "plan_digest": opt_str(&b["plan_digest"]),
        "limits": limits,
        "limits_extra": opt_str(&b["limits_extra"]),
        "lead_session": opt_str(&b["lead_session"]),
        "lead_lease_until": opt_str(&b["lead_lease_until"]),
        "units": unit_rows,
        "requests": request_rows,
        "open_questions": open_questions,
    }))
}

fn result(s: &mut impl System, store: Option<&str>, wave: &str) -> Result<Value, Failure> {
    let b = fetch_wave_brief(s, store, wave)?;
    let wave_key = req_str(&b, "wave")?;
    let intent_key = req_str(&b, "intent_key")?;
    let state = req_str(&b, "state")?;
    let opened_at = req_str(&b, "opened_at")?;
    let units = req_i64(&b, "units")?;
    let units_merged = req_i64(&b, "units_merged")?;
    let units_open = req_i64(&b, "units_open")?;
    let decisions = req_i64(&b, "decisions")?;
    let open_questions = req_i64(&b, "open_questions")?;

    let rows = at(
        store::function(s, store, "sql_wave_result", &json!({ "wave": wave })),
        "sql_wave_result",
    )?;
    if !rows.is_array() {
        return Err(error("store_answer_unreadable", "sql_wave_result"));
    }

    Ok(json!({
        "status": "ok",
        "wave": wave_key,
        "intent": intent_key,
        "state": state,
        "opened_at": opened_at,
        "ended_at": opt_str(&b["ended_at"]),
        "end_reason": opt_str(&b["end_reason"]),
        "summary": {
            "units": units,
            "units_merged": units_merged,
            "units_open": units_open,
            "decisions": decisions,
            "open_questions": open_questions,
        },
        "rows": rows,
    }))
}

fn execute_with(
    s: &mut impl System,
    store: Option<&str>,
    call: &Call,
    remote: Option<crate::client::Endpoint>,
) -> Result<Value, Failure> {
    if let Some(endpoint) = remote {
        let mut transport = crate::client::Transport::new(s, endpoint);
        return dispatch(&mut transport, store, call);
    }
    dispatch(s, store, call)
}

fn dispatch(s: &mut impl System, store: Option<&str>, call: &Call) -> Result<Value, Failure> {
    match call {
        Call::Brief(wave) => brief(s, store, wave),
        Call::Result(wave) => result(s, store, wave),
    }
}

pub fn execute(s: &mut impl System, store: Option<&str>, call: &Call) -> Result<Value, Failure> {
    let remote = crate::client::resolve(s, store)?;
    execute_with(s, store, call, remote)
}

/// Scrubs control characters to spaces for deterministic single-line text output.
fn one(t: &str) -> String {
    t.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn text_or<'a>(v: &'a Value, fallback: &'a str) -> String {
    match v {
        Value::String(s) if !s.is_empty() => one(s),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => fallback.to_owned(),
    }
}

fn brief_text(v: &Value) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "wave {} [{}] intent={} number={} priority={}\n",
        text_or(&v["wave"], "-"),
        text_or(&v["state"], "-"),
        text_or(&v["intent"], "-"),
        text_or(&v["number"], "-"),
        text_or(&v["priority"], "-"),
    ));
    out.push_str(&format!(
        "design {} :: {} ({})\n",
        text_or(&v["design"]["path"], "-"),
        text_or(&v["design"]["heading"], "-"),
        text_or(&v["design"]["digest"], "-"),
    ));
    out.push_str(&format!(
        "plan_digest {}\n",
        text_or(&v["plan_digest"], "none")
    ));
    out.push_str(&format!("limits {}\n", text_or(&v["limits"], "-")));
    if let Some(extra) = v["limits_extra"].as_str().filter(|s| !s.is_empty()) {
        out.push_str(&format!("limits_extra {}\n", one(extra)));
    }
    let session = v["lead_session"].as_str().filter(|s| !s.is_empty());
    let lease = v["lead_lease_until"].as_str().filter(|s| !s.is_empty());
    match (session, lease) {
        (None, None) => out.push_str("lease none\n"),
        _ => out.push_str(&format!(
            "lease session={} until={}\n",
            session.map(one).unwrap_or_else(|| "-".to_owned()),
            lease.map(one).unwrap_or_else(|| "-".to_owned()),
        )),
    }

    let units = v["units"].as_array().map_or(&[][..], Vec::as_slice);
    out.push_str(&format!("units ({}):\n", units.len()));
    for u in units {
        let stop = match u["stop_cause"].as_str().filter(|s| !s.is_empty()) {
            Some(c) => format!(" stop={}", one(c)),
            None => String::new(),
        };
        out.push_str(&format!(
            "  {} [{}] {}/{} pr={} commit={}{stop}\n",
            text_or(&u["unit"], "-"),
            text_or(&u["state"], "-"),
            text_or(&u["class"], "-"),
            text_or(&u["kind"], "-"),
            text_or(&u["pull_request"], "-"),
            text_or(&u["merged_commit"], "-"),
        ));
    }

    let requests = v["requests"].as_array().map_or(&[][..], Vec::as_slice);
    out.push_str(&format!("requests ({}):\n", requests.len()));
    for r in requests {
        out.push_str(&format!(
            "  {} {} {} verified={}\n",
            text_or(&r["said_at"], "-"),
            text_or(&r["kind"], "-"),
            text_or(&r["request"], "-"),
            text_or(&r["words_verified"], "-"),
        ));
    }

    let questions = v["open_questions"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    out.push_str(&format!("open_questions ({}):\n", questions.len()));
    for q in questions {
        out.push_str(&format!(
            "  {} [{}/{}] due={}: {}\n",
            text_or(&q["question"], "-"),
            text_or(&q["to"], "-"),
            text_or(&q["class"], "-"),
            text_or(&q["due_at"], "-"),
            text_or(&q["text"], "-"),
        ));
    }
    out
}

fn result_text(v: &Value) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "wave {} [{}] intent={} opened={} ended={}\n",
        text_or(&v["wave"], "-"),
        text_or(&v["state"], "-"),
        text_or(&v["intent"], "-"),
        text_or(&v["opened_at"], "-"),
        text_or(&v["ended_at"], "-"),
    ));
    if let Some(reason) = v["end_reason"].as_str().filter(|s| !s.is_empty()) {
        out.push_str(&format!("end_reason {}\n", one(reason)));
    }
    let s = &v["summary"];
    out.push_str(&format!(
        "summary units={} merged={} open={} decisions={} open_questions={}\n",
        text_or(&s["units"], "0"),
        text_or(&s["units_merged"], "0"),
        text_or(&s["units_open"], "0"),
        text_or(&s["decisions"], "0"),
        text_or(&s["open_questions"], "0"),
    ));
    out.push_str("kind | key | state | at | detail\n");
    out.push_str("---- | --- | ----- | -- | ------\n");
    for row in v["rows"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "{} | {} | {} | {} | {}\n",
            text_or(&row["kind"], "-"),
            text_or(&row["key"], "-"),
            text_or(&row["state"], "-"),
            text_or(&row["at"], "-"),
            text_or(&row["detail"], "-"),
        ));
    }
    out
}

/// Deterministic human-readable rendering for `--text` (R8, R9).
pub fn text_of(call: &Call, v: &Value) -> String {
    match call {
        Call::Brief(_) => brief_text(v),
        Call::Result(_) => result_text(v),
    }
}

pub fn cli(argv: &[OsString]) -> ExitCode {
    let result = parse(argv).and_then(|a| {
        let remote = crate::client::resolve(&Host, a.store.as_deref())?;
        let v = execute_with(&mut Host, a.store.as_deref(), &a.call, remote)?;
        Ok(if a.text {
            text_of(&a.call, &v)
        } else {
            format!("{v}\n")
        })
    });
    let (written, status) = match result {
        Ok(out) => (std::io::stdout().write_all(out.as_bytes()), 0),
        Err(f) => {
            let v =
                json!({"error": {"code": store::code(&f), "field": f.field, "detail": f.detail}});
            (writeln!(std::io::stderr(), "{v}"), 2)
        }
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}
