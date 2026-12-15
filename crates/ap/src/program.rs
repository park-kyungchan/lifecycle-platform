//! `ap program status`: the program in one read-only call — the live waves by state, the open
//! questions to the design Lead and to the user, the unrouted requests, the active holds, the credit
//! pools and the open findings of severity `act` or `urgent` (`specs/ap/program.md` R1 to R3).
use crate::client;
use crate::host::{Failure, Host, System, error};
use crate::store::{self, Found, Seen, at};
use serde_json::{Value, json};
use std::{ffi::OsString, io::Write, process::ExitCode};

pub const HELP: &str = "Usage: ap program status [--store <path>] [--text]\nReads, in one call and without a write, the live waves by state (running, planned, blocked), the open questions to the design Lead and to the user, the unrouted requests, the active holds, the credit pools and the open findings of severity act or urgent; prints one JSON object, or with --text a short overview (specs/ap/program.md).\n";

/// The live states of a wave, in the order the overview lists them (R2).
pub const WAVE_STATES: [&str; 3] = ["running", "planned", "blocked"];
/// Who an open question waits on (R2).
pub const QUESTION_TARGETS: [&str; 2] = ["design_lead", "user"];
/// The severities of a finding the overview names, the most pressing first (R2).
pub const SEVERITIES: [&str; 2] = ["urgent", "act"];
/// The most bytes of a text member a line of `--text` holds (R3).
pub const TEXT_MOST: usize = 160;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub store: Option<String>,
    pub text: bool,
}

/// The arguments after `ap program` (R1): `status`, then `--store <absolute path>` and `--text`, each
/// at most once.
pub fn parse(argv: &[OsString]) -> Result<Args, Failure> {
    let usage = || error("usage", "args");
    let words: Option<Vec<&str>> = argv.iter().map(|a| a.to_str()).collect();
    let words = words.ok_or_else(usage)?;
    let (sub, rest) = words.split_first().ok_or_else(usage)?;
    if *sub != "status" {
        return Err(usage());
    }
    let (mut store, mut text) = (None, false);
    let mut it = rest.iter().copied();
    while let Some(arg) = it.next() {
        match arg {
            "--text" if !text => text = true,
            "--store" if store.is_none() => {
                let p = it
                    .next()
                    .filter(|p| p.starts_with('/') && !p.chars().any(char::is_control));
                store = Some(p.ok_or_else(usage)?.to_owned());
            }
            _ => return Err(usage()),
        }
    }
    Ok(Args { store, text })
}

fn eq(k: &str, v: &str) -> Value {
    json!({"eq": [k, v]})
}
fn any(k: &str, v: &[&str]) -> Value {
    json!({"in": [k, v]})
}
/// Every object of `kind` the filter matches, over every page; the failure names the list (R2).
fn list(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    name: &str,
    all: Vec<Value>,
) -> Result<Vec<Found>, Failure> {
    let found = store::search_limit(
        s,
        store,
        kind,
        all,
        store::STATUS_PAGE,
        &mut Seen::default(),
    );
    at(found, name)
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn key_of(v: &Value) -> Value {
    v["native_key"].clone()
}
fn subject(v: &Value) -> Value {
    match (v["object_type"].as_str(), v["native_key"].as_str()) {
        (Some(t), Some(k)) => json!({"type": t, "key": k}),
        _ => Value::Null,
    }
}
fn rank(order: &[&str], v: &Value) -> usize {
    order.iter().position(|o| v == o).unwrap_or(order.len())
}
fn number(v: &Value) -> i64 {
    v.as_i64().unwrap_or(i64::MAX)
}

fn wave_row((k, f): &Found) -> Value {
    json!({"wave": k, "intent": key_of(&f["intent"]), "number": f["number"], "priority": f["priority"],
        "state": f["state"], "design_path": f["design_path"], "design_heading": f["design_heading"],
        "lead_session": f["lead_session"], "lead_lease_until": f["lead_lease_until"], "limits": f["limits"]})
}
fn question_row((k, f): &Found) -> Value {
    json!({"question": k, "to": f["to"], "class": f["class"], "intent": key_of(&f["intent"]),
        "wave": key_of(&f["wave"]), "unit": key_of(&f["unit"]), "from": f["from"], "text": f["text"],
        "due_at": f["due_at"], "asked_at": f["asked_at"]})
}
fn request_row((k, f): &Found) -> Value {
    json!({"request": k, "kind": f["kind"], "topic": f["topic"], "reading": f["reading"],
        "said_at": f["said_at"], "session": f["session"]})
}
fn hold_row((k, f): &Found) -> Value {
    json!({"hold": k, "effect": f["effect"], "until": f["until"], "subject": subject(&f["subject"]),
        "scope": f["scope"], "set_at": f["set_at"]})
}
fn pool_row((k, f): &Found) -> Value {
    json!({"pool": k, "provider": f["provider"], "pool_kind": f["pool_kind"],
        "remaining_pct": f["remaining_pct"], "remaining_units": f["remaining_units"],
        "resets_at": f["resets_at"], "expires_at": f["expires_at"], "priority": f["priority"],
        "updated_at": f["updated_at"]})
}
fn finding_row((k, f): &Found) -> Value {
    json!({"finding": k, "severity": f["severity"], "kind": f["kind"], "detector": f["detector"],
        "summary": f["summary"], "subject": subject(&f["subject"]), "last_seen_at": f["last_seen_at"]})
}

/// The overview (R2): one object, read only, remote mode resolved as `ap status` resolves it.
pub fn status(s: &mut impl System, store: Option<&str>) -> Result<Value, Failure> {
    match client::resolve(s, store)? {
        Some(endpoint) => overview(&mut client::Transport::new(s, endpoint), None),
        None => overview(s, store),
    }
}

fn overview(s: &mut impl System, store: Option<&str>) -> Result<Value, Failure> {
    let mut waves = list(s, store, "wave", "waves", vec![any("state", &WAVE_STATES)])?;
    waves.sort_by_key(|(k, f)| (number(&f["priority"]), k.clone()));
    let all = vec![eq("state", "open"), any("to", &QUESTION_TARGETS)];
    let mut questions = list(s, store, "question", "questions", all)?;
    questions.sort_by_key(|(k, f)| (text(&f["asked_at"]).to_owned(), k.clone()));
    let all = vec![eq("status", "current"), eq("route", "unrouted")];
    let mut requests = list(s, store, "request", "requests", all)?;
    requests.sort_by_key(|(k, f)| (text(&f["said_at"]).to_owned(), k.clone()));
    let mut holds = list(s, store, "hold", "holds", vec![eq("status", "active")])?;
    holds.sort_by_key(|(k, f)| (text(&f["set_at"]).to_owned(), k.clone()));
    let mut pools = list(s, store, "credit_pool", "credit_pools", vec![])?;
    pools.sort_by_key(|(k, f)| (number(&f["priority"]), k.clone()));
    let all = vec![eq("state", "open"), any("severity", &SEVERITIES)];
    let mut findings = list(s, store, "finding", "findings", all)?;
    findings.sort_by(|(ka, a), (kb, b)| {
        let order = rank(&SEVERITIES, &a["severity"]).cmp(&rank(&SEVERITIES, &b["severity"]));
        let newer = text(&b["last_seen_at"]).cmp(text(&a["last_seen_at"]));
        order.then(newer).then(ka.cmp(kb))
    });

    let mut by_state = serde_json::Map::new();
    let mut wave_counts = serde_json::Map::new();
    for state in WAVE_STATES {
        let rows: Vec<Value> = waves
            .iter()
            .filter(|(_, f)| f["state"] == state)
            .map(wave_row)
            .collect();
        wave_counts.insert(state.to_owned(), json!(rows.len()));
        by_state.insert(state.to_owned(), Value::Array(rows));
    }
    let mut by_target = serde_json::Map::new();
    let mut question_counts = serde_json::Map::new();
    for to in QUESTION_TARGETS {
        let rows: Vec<Value> = questions
            .iter()
            .filter(|(_, f)| f["to"] == to)
            .map(question_row)
            .collect();
        question_counts.insert(to.to_owned(), json!(rows.len()));
        by_target.insert(to.to_owned(), Value::Array(rows));
    }
    let severity = |sev: &str| {
        findings
            .iter()
            .filter(|(_, f)| f["severity"] == sev)
            .count()
    };
    let counts = json!({
        "waves": wave_counts,
        "questions": question_counts,
        "requests": requests.len(),
        "holds": holds.len(),
        "credit_pools": pools.len(),
        "findings": {"urgent": severity("urgent"), "act": severity("act")},
    });
    Ok(json!({
        "counts": counts,
        "waves": by_state,
        "questions": by_target,
        "requests": requests.iter().map(request_row).collect::<Vec<_>>(),
        "holds": holds.iter().map(hold_row).collect::<Vec<_>>(),
        "credit_pools": pools.iter().map(pool_row).collect::<Vec<_>>(),
        "findings": findings.iter().map(finding_row).collect::<Vec<_>>(),
    }))
}

/// One line's member: a string with control characters as spaces, cut to `TEXT_MOST` bytes at a
/// character boundary; null or empty as `-`; any other value as JSON (R3).
fn cell(v: &Value) -> String {
    let t = match v {
        Value::Null => return "-".to_owned(),
        Value::String(t) if t.is_empty() => return "-".to_owned(),
        Value::String(t) => t.clone(),
        other => other.to_string(),
    };
    let t: String = t
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut end = TEXT_MOST.min(t.len());
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    t[..end].to_owned()
}
fn subject_cell(v: &Value) -> String {
    match (v["type"].as_str(), v["key"].as_str()) {
        (Some(t), Some(k)) => cell(&json!(format!("{t}:{k}"))),
        _ => "-".to_owned(),
    }
}
fn rows(v: &Value) -> &[Value] {
    v.as_array().map_or(&[][..], Vec::as_slice)
}

/// The `--text` overview (R3): a line of counts, then one line per row.
pub fn text_of(v: &Value) -> String {
    let c = &v["counts"];
    let mut out = format!(
        "program waves running={} planned={} blocked={} questions design_lead={} user={} requests={} holds={} findings urgent={} act={} credit_pools={}\n",
        c["waves"]["running"],
        c["waves"]["planned"],
        c["waves"]["blocked"],
        c["questions"]["design_lead"],
        c["questions"]["user"],
        c["requests"],
        c["holds"],
        c["findings"]["urgent"],
        c["findings"]["act"],
        c["credit_pools"],
    );
    for state in WAVE_STATES {
        for w in rows(&v["waves"][state]) {
            out.push_str(&format!(
                "wave {} state={} intent={} number={} priority={} lead={} until={}: {}\n",
                cell(&w["wave"]),
                cell(&w["state"]),
                cell(&w["intent"]),
                cell(&w["number"]),
                cell(&w["priority"]),
                cell(&w["lead_session"]),
                cell(&w["lead_lease_until"]),
                cell(&w["design_heading"]),
            ));
        }
    }
    for to in QUESTION_TARGETS {
        for q in rows(&v["questions"][to]) {
            out.push_str(&format!(
                "question {} to={} class={} wave={} unit={} due={}: {}\n",
                cell(&q["question"]),
                cell(&q["to"]),
                cell(&q["class"]),
                cell(&q["wave"]),
                cell(&q["unit"]),
                cell(&q["due_at"]),
                cell(&q["text"]),
            ));
        }
    }
    for r in rows(&v["requests"]) {
        out.push_str(&format!(
            "request {} kind={} topic={} said={}: {}\n",
            cell(&r["request"]),
            cell(&r["kind"]),
            cell(&r["topic"]),
            cell(&r["said_at"]),
            cell(&r["reading"]),
        ));
    }
    for h in rows(&v["holds"]) {
        out.push_str(&format!(
            "hold {} subject={} until={}: {}\n",
            cell(&h["hold"]),
            subject_cell(&h["subject"]),
            cell(&h["until"]),
            cell(&h["effect"]),
        ));
    }
    for f in rows(&v["findings"]) {
        out.push_str(&format!(
            "finding {} severity={} kind={} detector={} subject={}: {}\n",
            cell(&f["finding"]),
            cell(&f["severity"]),
            cell(&f["kind"]),
            cell(&f["detector"]),
            subject_cell(&f["subject"]),
            cell(&f["summary"]),
        ));
    }
    for p in rows(&v["credit_pools"]) {
        out.push_str(&format!(
            "pool {} provider={} kind={} remaining_pct={} remaining={} resets={} expires={}\n",
            cell(&p["pool"]),
            cell(&p["provider"]),
            cell(&p["pool_kind"]),
            cell(&p["remaining_pct"]),
            cell(&p["remaining_units"]),
            cell(&p["resets_at"]),
            cell(&p["expires_at"]),
        ));
    }
    out
}

/// `ap program <args>`: the answer on standard output, exit 0; a refusal as one JSON line on
/// standard error, exit 2; a failed write of the answer, exit 4.
pub fn cli(argv: &[OsString]) -> ExitCode {
    let result = parse(argv).and_then(|a| {
        let v = status(&mut Host, a.store.as_deref())?;
        Ok(if a.text {
            text_of(&v)
        } else {
            format!("{v}\n")
        })
    });
    let (written, code) = match result {
        Ok(out) => (std::io::stdout().write_all(out.as_bytes()), 0),
        Err(f) => {
            let v =
                json!({"error": {"code": store::code(&f), "field": f.field, "detail": f.detail}});
            (writeln!(std::io::stderr(), "{v}"), 2)
        }
    };
    ExitCode::from(if written.is_ok() { code } else { 4 })
}
