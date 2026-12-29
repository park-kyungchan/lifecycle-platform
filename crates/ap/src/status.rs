//! `ap status`: what to do next, what waits for the owner, what is broken and what is held; one intent or
//! unit; and the whole answer (README "The status", `specs/ap/status.md`). It writes nothing.
mod form;
pub(crate) mod quota;
mod usage;

use crate::host::{Failure, Host, System, error, fail};
use crate::store::{self, Found, Seen, at};
use serde_json::{Value, json};
use std::{cmp::Reverse, ffi::OsString, io::Write, process::ExitCode};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

/// The request of delivery on this host (its member `state`), and the directory it defaults to.
const DELIVER: &str = "/etc/agent-platform/deliver.json";
const STATE: &str = "/var/lib/agent-platform/deliver";
const DAY: u64 = 86_400;
const UNITS: [&str; 8] = [
    "stopped", "accepted", "running", "ready", "draft", "merged", "done", "dropped",
];
const MERGE_STATUSES: [&str; 3] = ["queued", "started", "closed"];
const SEVERITY: [&str; 3] = ["urgent", "act", "info"];
/// Entries a section of the text form holds, and the oldest requests it names.
const ENTRIES: usize = 9;
const OLDEST: usize = 5;
/// The requests of an intent `ap status <intent>` names without `--requests`.
const NEWEST: usize = 5;

pub enum Call {
    /// `--all`: every open intent, live unit, run, finding, hold and unrouted request.
    Overview,
    Key(String),
    /// A key with `--requests`: an intent's every request, not the newest five.
    KeyAll(String),
    /// A key with `--full`: a unit with every property, review and run, not the short answer.
    KeyFull(String),
    /// `--wait --pr <n>`: until the pull request landed or was refused (with `--installed`, installed).
    WaitPr {
        pull_request: u64,
        repository: Option<String>,
        installed: bool,
        timeout: u64,
    },
    /// `--wait <intent>` with its timeout in seconds.
    Wait(String, u64),
    /// `--wait <intent>` with its timeout in seconds and `--since-seq <seq>` (`MF-05`).
    WaitSinceSeq(String, u64, u64),
    /// `--indicators`, of one intent or of every merged unit.
    Indicators(Option<String>),
    /// `--brief <intent>`: the forty lines a Lead reads first.
    Brief(String),
    /// No argument, or `--brief` without an intent: the first command of a session, for `--directory <path>` or
    /// the working directory.
    Open(Option<String>),
    /// `--sql-brief`: deterministic pre-turn context packet from `sql_work_brief`, `sql_route_model`,
    /// `sql_write_set_overlap`, `sql_next_units` and `sql_service_health`.
    SqlBrief,
}
pub struct Args {
    pub store: Option<String>,
    pub text: bool,
    pub call: Call,
}
/// `--store <absolute path>`, `--text`, `--all` or one key and `--requests` (with a key only), each at most
/// once; `--full` (with a key, without `--requests`); or `--wait <intent>` with `--timeout <seconds>`,
/// `--since-seq <seq>` and `--store`; or `--wait --pr <n>` with `--repo`, `--installed`, `--timeout` and `--store`; or
/// `--indicators` with an optional intent, `--text` and `--store`; or `--brief` with an intent or with
/// `--directory <absolute path>`, and `--store`.
pub fn parse(argv: &[OsString]) -> Result<Args, Failure> {
    let usage = || error("usage", "args");
    let (mut store, mut text, mut all, mut key) = (None, false, false, None);
    let (mut wait, mut timeout, mut since_seq, mut indicators) = (None, None, None, false);
    let (mut brief, mut requests, mut directory, mut sql_brief) = (None, false, None, false);
    let (mut full, mut pr, mut repo, mut installed) = (false, None, None, false);
    let plain = |k: &str| {
        !k.starts_with('-') && (1..=512).contains(&k.len()) && !k.chars().any(char::is_control)
    };
    let mut it = argv.iter().map(|a| a.to_str()).peekable();
    while let Some(arg) = it.next() {
        match arg.ok_or_else(usage)? {
            "--text" if !text => text = true,
            "--store" if store.is_none() => {
                let p = it.next().flatten().filter(|p| p.starts_with('/'));
                store = Some(p.ok_or_else(usage)?.to_owned());
            }
            "--all" if !all => all = true,
            "--term" => {
                let said = json!("a word of the store is answered by: ap explain <word>");
                return Err(fail("usage", "args", said));
            }
            "--indicators" if !indicators => indicators = true,
            "--sql-brief" if !sql_brief => sql_brief = true,
            "--requests" if !requests => requests = true,
            "--full" if !full => full = true,
            "--installed" if !installed => installed = true,
            "--pr" if pr.is_none() => {
                let n = it
                    .next()
                    .flatten()
                    .filter(|t| t.bytes().all(|b| b.is_ascii_digit()));
                let n = n.and_then(|t| t.parse::<u64>().ok()).filter(|n| *n > 0);
                pr = Some(n.ok_or_else(usage)?);
            }
            "--repo" if repo.is_none() => {
                repo = Some(it.next().flatten().filter(|r| plain(r)).ok_or_else(usage)?);
            }
            "--brief" if brief.is_none() => {
                let named = it.next_if(|a| !a.is_some_and(|a| a.starts_with('-')));
                brief = Some(match named {
                    Some(a) => Some(a.filter(|k| plain(k)).ok_or_else(usage)?),
                    None => None,
                });
            }
            "--directory" if directory.is_none() => {
                let absolute = |d: &&str| d.starts_with('/') && !d.chars().any(char::is_control);
                directory = Some(it.next().flatten().filter(absolute).ok_or_else(usage)?);
            }
            "--wait" if wait.is_none() => {
                let named = it.next_if(|a| !a.is_some_and(|a| a.starts_with('-')));
                wait = Some(match named {
                    Some(a) => Some(a.filter(|k| plain(k)).ok_or_else(usage)?),
                    None => None,
                });
            }
            "--timeout" if timeout.is_none() => {
                let digits = |t: &&str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
                let n = it.next().flatten().filter(digits);
                let n = n.and_then(|t| t.parse::<u64>().ok());
                timeout = Some(n.filter(|n| (30..=86_400).contains(n)).ok_or_else(usage)?);
            }
            "--since-seq" if since_seq.is_none() => {
                let digits = |t: &&str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
                let n = it.next().flatten().filter(digits);
                let n = n.and_then(|t| t.parse::<u64>().ok());
                since_seq = Some(n.ok_or_else(usage)?);
            }
            k if key.is_none() && plain(k) => key = Some(k.to_owned()),
            _ => return Err(usage()),
        }
    }
    if directory.is_some() && brief.is_none() {
        return Err(usage());
    }
    if since_seq.is_some() && wait.is_none() {
        return Err(usage());
    }
    // A wait is for an intent or for a pull request, and each flag belongs to one of the forms.
    let of_pr = matches!(wait, Some(None));
    if of_pr != pr.is_some()
        || (!of_pr && (repo.is_some() || installed))
        || (of_pr && since_seq.is_some())
        || (full && (key.is_none() || requests || indicators))
    {
        return Err(usage());
    }
    if let (Some(pull_request), false, None, false, None, false, false) =
        (pr, all, &key, indicators, &brief, requests, sql_brief)
    {
        if text {
            return Err(usage());
        }
        let call = Call::WaitPr {
            pull_request,
            repository: repo.map(str::to_owned),
            installed,
            timeout: timeout.unwrap_or(14_400),
        };
        return Ok(Args { store, text, call });
    }
    if pr.is_some() {
        return Err(usage());
    }
    let call = match (
        all,
        key,
        wait.flatten(),
        timeout,
        indicators,
        brief,
        requests,
        sql_brief,
    ) {
        (true, None, None, None, false, None, false, false) => Call::Overview,
        (false, None, None, None, false, None, false, false) => Call::Open(None),
        (false, Some(k), None, None, false, None, false, false) if full => Call::KeyFull(k),
        (false, Some(k), None, None, false, None, false, false) => Call::Key(k),
        (false, Some(k), None, None, false, None, true, false) => Call::KeyAll(k),
        (false, None, Some(i), t, false, None, false, false) if !text => match since_seq {
            Some(seq) => Call::WaitSinceSeq(i.to_owned(), t.unwrap_or(14_400), seq),
            None => Call::Wait(i.to_owned(), t.unwrap_or(14_400)),
        },
        (false, k, None, None, true, None, false, false) => Call::Indicators(k),
        (false, None, None, None, false, Some(Some(i)), false, false)
            if !text && directory.is_none() =>
        {
            Call::Brief(i.to_owned())
        }
        (false, None, None, None, false, Some(None), false, false) if !text => {
            Call::Open(directory.map(str::to_owned))
        }
        (false, None, None, None, false, None, false, true) => Call::SqlBrief,
        _ => return Err(usage()),
    };
    Ok(Args { store, text, call })
}

fn eq(k: &str, v: &str) -> Value {
    json!({"eq": [k, v]})
}
fn any(k: &str, v: &[&str]) -> Value {
    json!({"in": [k, v]})
}
/// Every object of `kind` the filter matches, over every page; a page that is not qualified is
/// `store_answer_unqualified` (from `store.rs`), and the failure names the list.
fn list(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    name: &str,
    all: Vec<Value>,
) -> Result<Vec<Found>, Failure> {
    at(
        store::search_limit(
            s,
            store,
            kind,
            all,
            store::STATUS_PAGE,
            &mut Seen::default(),
        ),
        name,
    )
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
/// The native key a reference names, or null.
fn key_of(v: &Value) -> Value {
    v["native_key"].clone()
}
fn keys_of(v: &Value) -> Value {
    v.as_array()
        .into_iter()
        .flatten()
        .map(key_of)
        .collect::<Vec<_>>()
        .into()
}
fn rank(order: &[&str], v: &Value) -> usize {
    order.iter().position(|o| v == o).unwrap_or(order.len())
}
/// The first `max` bytes of `t`, cut back to a character boundary, and whether it was cut.
pub(crate) fn cut(t: &str, max: usize) -> (&str, bool) {
    let mut end = max.min(t.len());
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    (&t[..end], end < t.len())
}

/// Seconds since 1970 as `YYYY-MM-DDTHH:MM:SSZ`.
fn utc(secs: u64) -> String {
    let z = (secs / DAY) as i64 + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let r = secs % DAY;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        r / 3600,
        r % 3600 / 60,
        r % 60
    )
}
/// The seconds since 1970 of `YYYY-MM-DDTHH:MM:SSZ`.
fn epoch(t: &str) -> Option<u64> {
    let fixed = [
        (4, '-'),
        (7, '-'),
        (10, 'T'),
        (13, ':'),
        (16, ':'),
        (19, 'Z'),
    ];
    let shaped = t.len() == 20 && fixed.iter().all(|&(i, c)| t.as_bytes()[i] == c as u8);
    let n = |a: usize, b: usize| t.get(a..b)?.parse::<i64>().ok().filter(|n| *n >= 0);
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (h, mi, sec) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    if !shaped || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y = y - i64::from(m <= 2);
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * DAY as i64 + h * 3600 + mi * 60 + sec).ok()
}

fn request_row((k, f): &Found) -> Value {
    json!({"request": k, "topic": f["topic"], "kind": f["kind"], "said_at": f["said_at"],
        "words_verified": f["words_verified"]})
}
/// A unit as point R7 gives it; `ended` adds the end of a unit that is not live.
fn unit_row((k, f): &Found, ended: bool) -> Value {
    let mut o = json!({"unit": k, "intent": key_of(&f["intent"]), "lane": f["lane"], "class": f["class"],
        "wave": f["wave"], "state": f["state"], "repository": f["repository"], "pull_request": f["pull_request"],
        "head": f["head"], "depends_on": keys_of(&f["depends_on"])});
    match f["state"].as_str() {
        Some("ready") => o["waits_on"] = f["waits_on"].clone(),
        Some("stopped") => o["stop_cause"] = f["stop_cause"].clone(),
        _ => {}
    }
    if ended {
        (o["ended_at"], o["merged_commit"]) = (f["ended_at"].clone(), f["merged_commit"].clone());
    }
    o
}
fn finding_row((k, f): &Found) -> Value {
    json!({"finding": k, "severity": f["severity"], "kind": f["kind"], "state": f["state"],
        "summary": f["summary"], "last_seen_at": f["last_seen_at"]})
}
/// What a hold is about: the type and the native key of its `subject` (R10).
fn subject_of(f: &Value) -> Option<(&str, &str)> {
    let subject = &f["subject"];
    Some((
        subject["object_type"].as_str()?,
        subject["native_key"].as_str()?,
    ))
}
/// Whether the subject of the hold `f` is the unit or the intent `key` of that `kind`.
fn names_of(f: &Value, kind: &str, key: &str) -> bool {
    subject_of(f) == Some((kind, key))
}
/// Whether the finding `f` belongs to the intent `key`, whose units `named` tells: its subject is the intent
/// or one of its units, or it was planned into them, its `intent` the intent or its `unit` one of its units
/// (R14, R46).
fn belongs(f: &Value, key: &str, named: impl Fn(&str) -> bool) -> bool {
    let subject = subject_of(f)
        .is_some_and(|(t, k)| (t == "intent" && k == key) || (t == "unit" && named(k)));
    let planned =
        f["unit"]["native_key"].as_str().is_some_and(&named) || f["intent"]["native_key"] == key;
    subject || planned
}
/// Whether a new open finding `f` wakes the wait on the intent `key`, whose units `named` tells (R28): of
/// severity `urgent`, or of severity `act` and about the intent (`belongs`) or about an object of type `host`.
fn wakes_wait(f: &Value, key: &str, named: impl Fn(&str) -> bool) -> bool {
    let host = subject_of(f).is_some_and(|(t, _)| t == "host");
    f["severity"] == "urgent" || (f["severity"] == "act" && (host || belongs(f, key, named)))
}
/// Whether the finding `f` is open with a severity of `act` or `urgent` (R46).
fn severe(f: &Value) -> bool {
    f["state"] == "open" && (f["severity"] == "act" || f["severity"] == "urgent")
}
/// Whether an intent key names lessons, academy or phone work: holds `academy`, `lesson` or
/// `phone`, or an ASCII alphanumeric word starting with `edu`.
fn private_intent(key: &str) -> bool {
    let l = key.to_ascii_lowercase();
    ["academy", "lesson", "phone"].iter().any(|w| l.contains(w))
        || l.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w.starts_with("edu"))
}
fn hold_row((k, f): &Found) -> Value {
    let subject = subject_of(f);
    let named = |kind: &str| subject.filter(|s| s.0 == kind).map(|s| s.1);
    json!({"hold": k, "effect": f["effect"], "until": f["until"],
        "subject": subject.map(|(t, k)| json!({"type": t, "key": k})),
        "unit": named("unit"), "intent": named("intent"), "scope": f["scope"]})
}
/// ` w<wave>` after a unit's class for a unit that has a wave, else nothing (R17, R45).
fn wave(w: &Value) -> String {
    w.as_i64().map_or(String::new(), |n| format!(" w{n}"))
}
fn sort_units(units: &mut [Found]) {
    units.sort_by_key(|(k, f)| (rank(&UNITS, &f["state"]), k.clone()));
}
fn sort_findings(findings: &mut [Found]) {
    let order = |(k, f): &Found| {
        (
            rank(&SEVERITY, &f["severity"]),
            Reverse(text(&f["last_seen_at"]).to_owned()),
            k.clone(),
        )
    };
    findings.sort_by_key(order);
}
fn sort_holds(holds: &mut [Found]) {
    holds.sort_by_key(|(k, f)| (text(&f["set_at"]).to_owned(), k.clone()));
}
fn active_holds(s: &mut impl System, store: Option<&str>) -> Result<Vec<Found>, Failure> {
    list(s, store, "hold", "holds", vec![eq("status", "active")])
}
fn all_units(s: &mut impl System, store: Option<&str>) -> Result<Vec<Found>, Failure> {
    list(s, store, "unit", "units", vec![any("state", &UNITS)])
}
fn all_merges(s: &mut impl System, store: Option<&str>) -> Result<Vec<Found>, Failure> {
    list(
        s,
        store,
        "merge",
        "merges",
        vec![any("status", &MERGE_STATUSES)],
    )
}
fn open_findings(s: &mut impl System, store: Option<&str>) -> Result<Vec<Found>, Failure> {
    let all = vec![any("state", &["open", "planned"])];
    list(s, store, "finding", "findings", all)
}

/// What this host's delivery files hold: the request of delivery (one JSON object, or none when it
/// cannot be read), the state directory it names (the default without one), and the record of the
/// last delivery (one JSON object, or none).
#[derive(Clone, Debug)]
pub(crate) struct DeliveryFiles {
    pub request: Option<Value>,
    pub state: String,
    pub record: Option<Value>,
}
/// The two files read through the host: the request, then the record at the path it names.
pub(crate) fn delivery_files(s: &impl System) -> DeliveryFiles {
    let request = s.read(DELIVER).ok();
    let request = request.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let request = request.filter(Value::is_object);
    let state = request.as_ref().and_then(|v| {
        v["state"]
            .as_str()
            .filter(|p| p.starts_with('/'))
            .map(str::to_owned)
    });
    let state = state
        .as_deref()
        .unwrap_or(STATE)
        .trim_end_matches('/')
        .to_owned();
    let path = format!("{state}/last.json");
    let record = s.read(&path).ok();
    let record = record.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    DeliveryFiles {
        request,
        state,
        record: record.filter(Value::is_object),
    }
}
/// The record of the last delivery, read through the host: the path from the request of delivery.
fn delivery(s: &impl System) -> Option<Value> {
    let record = delivery_files(s).record?;
    let at = |k: &str| record[k].clone();
    Some(json!({"at": at("at"), "end": at("end"), "tip": at("tip"), "target": at("target")}))
}

fn overview(s: &mut impl System, store: Option<&str>) -> Result<Value, Failure> {
    let mut seen = Seen::default();
    let unrouted = vec![eq("status", "current"), eq("route", "unrouted")];
    let mut requests = at(
        store::search_limit(s, store, "request", unrouted, store::STATUS_PAGE, &mut seen),
        "requests",
    )?;
    let (Some(now), Some(schema)) = (seen.now, seen.schema) else {
        return Err(error("store_answer_unreadable", "now"));
    };
    requests.sort_by_key(|(k, f)| (text(&f["said_at"]).to_owned(), k.clone()));
    let status = any(
        "status",
        &["draft", "assumed", "confirmed", "met", "retired"],
    );
    let (closed_intents, mut intents): (Vec<Found>, Vec<Found>) =
        list(s, store, "intent", "intents", vec![status])?
            .into_iter()
            .partition(|(_, f)| matches!(f["status"].as_str(), Some("met" | "retired")));
    intents.sort_by_key(|(k, _)| k.clone());
    let closed_map: BTreeMap<&str, &str> = closed_intents
        .iter()
        .filter_map(|(k, f)| Some((k.as_str(), f["status"].as_str()?)))
        .collect();
    let mut every = all_units(s, store)?;
    sort_units(&mut every);
    let all_criteria = if intents.is_empty() {
        vec![]
    } else {
        list(
            s,
            store,
            "criterion",
            "criteria",
            vec![any("state", &["open", "pass", "fail", "waived"])],
        )?
    };
    let mut intent_rows = vec![];
    for (key, f) in &intents {
        let criteria: Vec<&Found> = all_criteria
            .iter()
            .filter(|c| c.1["intent"]["native_key"] == key.as_str())
            .collect();
        let count = |state: &str| criteria.iter().filter(|c| c.1["state"] == state).count();
        let mut units = serde_json::Map::new();
        for (_, u) in every
            .iter()
            .filter(|(_, u)| u["intent"]["native_key"] == key.as_str())
        {
            let n = units.entry(text(&u["state"])).or_insert(json!(0));
            *n = json!(n.as_u64().unwrap_or(0) + 1);
        }
        let (outcome, outcome_cut) = cut(text(&f["outcome"]), 200);
        intent_rows.push(json!({"intent": key, "status": f["status"], "confirmed": store::confirmed(f),
            "lead_session": f["lead_session"], "outcome": outcome, "outcome_cut": outcome_cut,
            "criteria": {"open": count("open"), "pass": count("pass"), "fail": count("fail"), "waived": count("waived")},
            "units": units}));
    }
    let live = ["ready", "running", "accepted", "stopped"];
    let live: Vec<&Found> = every
        .iter()
        .filter(|(_, f)| live.iter().any(|l| f["state"] == *l))
        .collect();
    let mut runs = list(s, store, "run", "runs", vec![eq("status", "running")])?;
    runs.sort_by_key(|(k, f)| (text(&f["started_at"]).to_owned(), k.clone()));
    let mut findings = open_findings(s, store)?;
    sort_findings(&mut findings);
    let (mut parked_items, mut parked_urgent_act, mut parked_private) = (vec![], 0usize, 0usize);
    for (k, f) in findings.iter().filter(|(_, f)| f["state"] == "planned") {
        let Some(ik) = f["intent"]["native_key"].as_str() else {
            continue;
        };
        let Some(&st) = closed_map.get(ik) else {
            continue;
        };
        parked_urgent_act += usize::from(f["severity"] == "act" || f["severity"] == "urgent");
        if private_intent(ik) {
            parked_private += 1;
        } else {
            let row = json!({"finding": k, "severity": f["severity"], "kind": f["kind"],
                "intent": ik, "intent_status": st, "summary": f["summary"],
                "last_seen_at": f["last_seen_at"]});
            parked_items.push(row);
        }
    }
    let mut holds = active_holds(s, store)?;
    sort_holds(&mut holds);
    let delivered = delivery(s);
    let mut need = vec![];
    let mut push = |kind: &str, (k, why): (&String, &Value)| {
        need.push(json!({"kind": kind, "key": k, "why": why}))
    };
    let state = |f: &Found, v: &str| f.1["state"] == v;
    let severe = |f: &&Found, v: &str| f.1["severity"] == v && f.1["state"] == "open";
    findings
        .iter()
        .filter(|f| severe(f, "urgent"))
        .for_each(|f| push("finding", (&f.0, &f.1["summary"])));
    live.iter()
        .filter(|u| state(u, "stopped"))
        .for_each(|u| push("unit", (&u.0, &u.1["stop_cause"])));
    let wait = json!("waits for the Lead's reading or merge");
    live.iter()
        .filter(|u| state(u, "accepted"))
        .for_each(|u| push("unit", (&u.0, &wait)));
    findings
        .iter()
        .filter(|f| severe(f, "act"))
        .for_each(|f| push("finding", (&f.0, &f.1["summary"])));
    for r in requests
        .iter()
        .filter(|(_, f)| epoch(text(&f["said_at"])).is_some_and(|t| t + DAY < now))
    {
        push(
            "request",
            (
                &r.0,
                &json!(format!("unrouted since {}", text(&r.1["said_at"]))),
            ),
        );
    }
    let mut answer = json!({"at": utc(now), "schema": schema, "needs_lead": need,
        "requests_unrouted": {"count": requests.len(), "oldest": requests.iter().take(20).map(request_row).collect::<Vec<_>>()},
        "intents": intent_rows,
        "units": live.iter().map(|u| unit_row(u, false)).collect::<Vec<_>>(),
        "runs": runs.iter().map(|(k, f)| json!({"run": k, "unit": key_of(&f["unit"]), "intent": key_of(&f["intent"]),
            "role": f["role"], "runtime": f["runtime"], "model": f["model"], "started_at": f["started_at"]})).collect::<Vec<_>>(),
        "findings": findings.iter().map(finding_row).collect::<Vec<_>>(),
        "parked_findings": {"count": parked_items.len() + parked_private,
            "act_or_urgent": parked_urgent_act, "excluded": parked_private, "items": parked_items},
        "holds": holds.iter().map(hold_row).collect::<Vec<_>>(),
        "delivery": delivered});
    if delivered.is_none() {
        answer["delivery_unreadable"] = json!(true);
    }
    Ok(answer)
}

/// An intent in full, or a unit: the short answer, or with `full` everything. A key that names neither is
/// `unknown_key`. With `every` an intent keeps all its requests, else the newest `NEWEST` and their count.
fn keyed(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    every: bool,
    full: bool,
) -> Result<Value, Failure> {
    let intent = at(store::get(s, store, "intent", key), "intent")?;
    let unit = at(store::get(s, store, "unit", key), "unit")?;
    match (intent, unit) {
        (Some(i), also) => {
            let mut v = intent_in_full(s, store, key, i)?;
            newest_requests(&mut v, every);
            if also.is_some() {
                v["also_unit"] = json!(true);
            }
            Ok(v)
        }
        (None, Some(u)) if full => unit_in_full(s, store, key, u),
        (None, Some(u)) => unit_short(s, store, key, &u),
        (None, None) => Err(error("unknown_key", "key")),
    }
}
/// The member `requests` of an intent keeps its newest `NEWEST` rows (they come oldest first) unless `every`;
/// `requests_count` is the count of all of them.
fn newest_requests(v: &mut Value, every: bool) {
    let Some(rows) = v["requests"].as_array_mut() else {
        return;
    };
    let all = rows.len();
    if !every {
        rows.drain(..all.saturating_sub(NEWEST));
    }
    v["requests_count"] = json!(all);
}
fn intent_in_full(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    i: Value,
) -> Result<Value, Failure> {
    let mut v = store::intent_shown(s, store, key, i)?;
    let mut mine: Vec<Found> = all_units(s, store)?;
    mine.retain(|(_, u)| u["intent"]["native_key"] == key);
    sort_units(&mut mine);
    let names: Vec<&String> = mine.iter().map(|u| &u.0).collect();
    let named = |u: &str| names.iter().any(|n| *n == u);
    let (mut findings, others): (Vec<Found>, Vec<Found>) =
        (open_findings(s, store)?.into_iter()).partition(|f| belongs(&f.1, key, named));
    sort_findings(&mut findings);
    let elsewhere = others.iter().filter(|f| severe(&f.1)).count();
    let mut reviews = list(s, store, "review", "plan_reviews", vec![eq("kind", "plan")])?;
    reviews.retain(|(_, r)| r["intent"]["native_key"] == key);
    reviews.sort_by_key(|(k, r)| (Reverse(text(&r["started_at"]).to_owned()), k.clone()));
    let mut holds = active_holds(s, store)?;
    let here = |f: &Found| {
        names_of(&f.1, "intent", key)
            || subject_of(&f.1).is_some_and(|(t, u)| t == "unit" && names.iter().any(|n| *n == u))
    };
    sort_holds(&mut holds);
    holds.sort_by_key(|h| !here(h));
    v["units"] = mine.iter().map(|u| unit_row(u, true)).collect();
    v["findings"] = findings.iter().map(finding_row).collect();
    v["findings_elsewhere"] = json!(elsewhere);
    v["plan_reviews"] = reviews.iter().map(|(k, r)| json!({"review": k, "head": r["head"], "round": r["round"],
        "status": r["status"], "verdict": r["verdict"], "started_at": r["started_at"], "closed_at": r["closed_at"]})).collect();
    v["holds"] = holds
        .iter()
        .map(|h| {
            let mut o = hold_row(h);
            o["here"] = json!(here(h));
            o
        })
        .collect();
    Ok(v)
}
/// The objects a view of a unit lists, each read with `get`.
fn of_unit(
    s: &mut impl System,
    store: Option<&str>,
    (view, kind): (&str, &str),
    key: &str,
) -> Result<Vec<Found>, Failure> {
    let keys = at(store::view_keys(s, store, view, json!({"unit": key})), view)?;
    let mut found = vec![];
    for k in keys {
        let o = at(store::get(s, store, kind, &k), kind)?;
        found.push((k, o.ok_or_else(|| error("store_answer_unreadable", kind))?));
    }
    Ok(found)
}
fn unit_in_full(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    mut v: Value,
) -> Result<Value, Failure> {
    let reviews = of_unit(s, store, ("reviews_of_unit", "review"), key)?;
    let runs = of_unit(s, store, ("runs_of_unit", "run"), key)?;
    let mut holds = active_holds(s, store)?;
    holds.retain(|h| names_of(&h.1, "unit", key));
    sort_holds(&mut holds);
    let blocked = blockers(s, store, &v)?;
    v["unit"] = json!(key);
    v["reviews"] = reviews.iter().map(|(k, r)| json!({"review": k, "kind": r["kind"], "head": r["head"],
        "round": r["round"], "status": r["status"], "verdict": r["verdict"], "closed_at": r["closed_at"],
        "report": r["report"]})).collect();
    v["runs"] = runs.iter().map(|(k, r)| json!({"run": k, "role": r["role"], "model": r["model"],
        "status": r["status"], "state": r["state"], "started_at": r["started_at"], "ended_at": r["ended_at"],
        "tokens": {"input": r["input_tokens"], "cache_read": r["cache_read_tokens"],
            "cache_write": r["cache_write_tokens"], "output": r["output_tokens"]}})).collect();
    v["holds"] = holds.iter().map(hold_row).collect();
    v["blocked_by"] = json!(blocked);
    Ok(v)
}

/// The units of `depends_on` that are not `merged` or `done`, each with its state.
fn blockers(s: &mut impl System, store: Option<&str>, unit: &Value) -> Result<Vec<Value>, Failure> {
    let mut blocked = vec![];
    for dep in unit["depends_on"].as_array().cloned().unwrap_or_default() {
        let name = text(&dep["native_key"]).to_owned();
        let state = at(store::get(s, store, "unit", &name), "unit")?.map(|u| u["state"].clone());
        if !state
            .as_ref()
            .is_some_and(|st| st == "merged" || st == "done")
        {
            blocked.push(json!({"unit": name, "state": state}));
        }
    }
    Ok(blocked)
}
/// The bytes of a stop detail, and the entries of a list, that the short answer of a unit keeps.
const DETAIL_BYTES: usize = 700;
const SHORT_ROWS: usize = 3;
/// What is asked about a unit most: where it is, why it stopped and what its last review said, under
/// 2 KB. The last review is the newest closed one, else the newest started.
fn unit_short(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    u: &Value,
) -> Result<Value, Failure> {
    // The view lists oldest started first; a time sorts after the cell of a review that is not closed.
    let view = "reviews_of_unit";
    let rows = at(store::view_rows(s, store, view, json!({"unit": key})), view)?;
    let closed = |r: &serde_json::Map<String, Value>| {
        r.get("Closed at").and_then(Value::as_str).and_then(epoch)
    };
    let newest = match rows.iter().max_by_key(|r| closed(r)) {
        Some(r) => {
            let k = (r.get("Key").and_then(Value::as_str))
                .ok_or_else(|| error("store_answer_unreadable", view))?;
            let review = at(store::get(s, store, "review", k), "review")?;
            Some((
                k,
                review.ok_or_else(|| error("store_answer_unreadable", "review"))?,
            ))
        }
        None => None,
    };
    let mut holds = active_holds(s, store)?;
    holds.retain(|h| names_of(&h.1, "unit", key));
    sort_holds(&mut holds);
    let mut blocked = blockers(s, store, u)?;
    let mut v = json!({"unit": key, "intent": key_of(&u["intent"])});
    for m in [
        "state",
        "class",
        "lane",
        "repository",
        "pull_request",
        "head",
        "merged_commit",
        "stop_cause",
    ] {
        if !u[m].is_null() {
            v[m] = u[m].clone();
        }
    }
    if let Some(detail) = u["stop_detail"].as_str() {
        let line = one(detail);
        let (head, more) = cut(&line, DETAIL_BYTES);
        v["stop_detail"] = json!(head);
        if more {
            v["stop_detail_cut"] = json!(true);
        }
    }
    v["last_review"] = newest.map_or(Value::Null, |(k, r)| {
        json!({"review": k, "kind": r["kind"], "round": r["round"], "status": r["status"],
            "verdict": r["verdict"], "closed_at": r["closed_at"], "report": r["report"]})
    });
    if !holds.is_empty() {
        v["holds_count"] = json!(holds.len());
        v["holds"] = (holds.iter().take(SHORT_ROWS))
            .map(|(k, h)| json!({"hold": k, "effect": cut(text(&h["effect"]), 80).0}))
            .collect();
    }
    if !blocked.is_empty() {
        v["blocked_by_count"] = json!(blocked.len());
        blocked.truncate(SHORT_ROWS);
        v["blocked_by"] = json!(blocked);
    }
    v["full"] = json!(format!("ap status {key} --full"));
    Ok(v)
}

/// The lines of the brief, and the bytes of one with its line break.
const BRIEF_LINES: usize = 40;
const BRIEF_BYTES: usize = 120;
/// The lines each section of a block may use; they sum to `BRIEF_LINES` (R44, R45).
const CAP_STATUS: usize = 2;
const CAP_NEXT: usize = 3;
const CAP_CRITERIA: usize = 4;
const CAP_UNITS: usize = 18;
const CAP_NEEDS: usize = 6;
const CAP_HOLDS: usize = 6;
const CAP_DELIVERY: usize = 1;
const _: () = assert!(
    CAP_STATUS + CAP_NEXT + CAP_CRITERIA + CAP_UNITS + CAP_NEEDS + CAP_HOLDS + CAP_DELIVERY
        == BRIEF_LINES
);

/// A section's lines cut to `cap`: past it, the last line is `<label> (+N more)` for the entries not shown,
/// and it counts inside the cap.
fn capped(label: &str, mut lines: Vec<String>, cap: usize) -> Vec<String> {
    if lines.len() > cap {
        let keep = cap.saturating_sub(1);
        let more = lines.len() - keep;
        lines.truncate(keep);
        lines.push(format!("{label} (+{more} more)"));
    }
    lines
}
/// The own entries of a section cut to `cap` less the line that counts what lies elsewhere, which follows them
/// only when it is given (R45).
fn sectioned(label: &str, own: Vec<String>, elsewhere: Option<String>, cap: usize) -> Vec<String> {
    let room = cap - usize::from(elsewhere.is_some());
    let mut lines = capped(label, own, room);
    lines.extend(elsewhere);
    lines
}
/// The states in `order` with their counts, as `<state> <n>` joined by `, `, then `deferred <n>` when `off` is
/// above 0; `none` for nothing.
fn counted<'a>(order: &[&str], states: impl Iterator<Item = &'a Value>, off: usize) -> String {
    let states: Vec<&Value> = states.collect();
    let mut parts: Vec<String> = order
        .iter()
        .filter_map(|o| {
            let n = states.iter().filter(|s| **s == *o).count();
            (n > 0).then(|| format!("{o} {n}"))
        })
        .collect();
    if off > 0 {
        parts.push(format!("deferred {off}"));
    }
    match parts.is_empty() {
        true => "none".to_owned(),
        false => parts.join(", "),
    }
}
/// What a block reads besides its intent: the units, findings and holds of the store, the delivery record
/// and the store's clock.
struct Facts {
    now: u64,
    units: Vec<Found>,
    findings: Vec<Found>,
    holds: Vec<Found>,
    delivered: Option<Value>,
}
fn facts(s: &mut impl System, store: Option<&str>) -> Result<Facts, Failure> {
    let mut seen = Seen::default();
    let mut units = at(
        store::search_limit(
            s,
            store,
            "unit",
            vec![any("state", &UNITS)],
            store::STATUS_PAGE,
            &mut seen,
        ),
        "units",
    )?;
    let now = seen
        .now
        .ok_or_else(|| error("store_answer_unreadable", "now"))?;
    sort_units(&mut units);
    let mut findings: Vec<Found> = open_findings(s, store)?
        .into_iter()
        .filter(|f| f.1["state"] == "open")
        .collect();
    findings.sort_by_key(|(k, f)| (Reverse(text(&f["last_seen_at"]).to_owned()), k.clone()));
    let mut holds = active_holds(s, store)?;
    sort_holds(&mut holds);
    let delivered = delivery(s);
    Ok(Facts {
        now,
        units,
        findings,
        holds,
        delivered,
    })
}
/// The notes cut into at most `CAP_NEXT` lines: each a `next ` and the next bytes of the notes, cut back to a
/// character boundary; `next -` for none.
fn next_lines(notes: &Value) -> Vec<String> {
    let all = one(notes.as_str().unwrap_or_default());
    let mut rest = all.as_str();
    let mut lines = vec![];
    while lines.len() < CAP_NEXT && !rest.is_empty() {
        let (head, _) = cut(rest, BRIEF_BYTES - 1 - "next ".len());
        rest = &rest[head.len()..];
        if !head.trim().is_empty() {
            lines.push(format!("next {}", head.trim_end()));
        }
    }
    if lines.is_empty() {
        lines.push("next -".to_owned());
    }
    lines
}
/// One block of the brief: the sections of R45 for the intent `key`, whose stored fields are `i`.
fn brief_block(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    i: &Value,
    facts: &Facts,
) -> Result<Vec<String>, Failure> {
    let mine = vec![json!({"eq": ["intent", crate::host::id("intent", key)]})];
    let criteria = list(s, store, "criterion", "criteria", mine)?;
    let value = |v: &Value| one(v.as_str().unwrap_or("-"));
    let units: Vec<&Found> = (facts.units.iter())
        .filter(|(_, u)| u["intent"]["native_key"] == key)
        .collect();
    let named = |u: &str| units.iter().any(|n| n.0 == u);

    let confirmed = store::confirmed(i);
    let status = vec![
        format!(
            "status {key} {}, confirmed {confirmed}",
            value(&i["status"])
        ),
        format!("status lead {}", value(&i["lead_session"])),
    ];
    let next = next_lines(&i["notes"]);

    let states = ["open", "pass", "fail", "waived"];
    let mut failed: Vec<&Found> = criteria.iter().filter(|c| c.1["state"] == "fail").collect();
    failed.sort_by_key(|(k, c)| (text(&c["added_at"]).to_owned(), k.clone()));
    let failed: Vec<String> = (failed.iter())
        .map(|(k, _)| format!("criterion {} fail", one(k)))
        .collect();
    let mut criterion = vec![format!(
        "criterion {}",
        counted(&states, criteria.iter().map(|c| &c.1["state"]), 0)
    )];
    criterion.extend(capped("criterion", failed, CAP_CRITERIA - 1));

    // The units: counts, then what is stopped, waits, is owed, runs and is ready, each by key.
    let deferred = |u: &&Found| !u.1["deferred_by"].is_null();
    let live: Vec<&Found> = units.iter().copied().filter(|u| !deferred(u)).collect();
    let on = |state: &'static str| live.iter().filter(move |u| u.1["state"] == state);
    let class = |u: &Found| value(&u.1["class"]);
    let stopped = on("stopped").map(|u| {
        let cause = u.1["stop_cause"].as_str().filter(|c| !c.is_empty());
        let cause = one(cause.unwrap_or("-"));
        format!("unit {} stopped {} stopped: {cause}", one(&u.0), class(u))
    });
    let accepted = on("accepted").map(|u| {
        let (head, approved) = (u.1["head"].as_str(), u.1["approved_head"].as_str());
        let by_lead = ["contract", "effect"].iter().any(|c| u.1["class"] == *c);
        let wait = match by_lead && (approved.is_none() || approved != head) {
            true => {
                let short: String = head.unwrap_or("-").chars().take(7).collect();
                format!("waits lead: approve {}", one(&short))
            }
            false => "waits: merge".to_owned(),
        };
        format!("unit {} accepted {} {wait}", one(&u.0), class(u))
    });
    let owed = on("merged")
        .filter(|u| owes_use(&u.1))
        .map(|u| format!("unit {} use owed", one(&u.0)));
    let running = on("running").map(|u| {
        let began = u.1["started_at"].as_str().and_then(epoch);
        let minutes = began.map_or("-".to_owned(), |t| {
            (facts.now.saturating_sub(t) / 60).to_string()
        });
        format!("unit {} running {} {minutes} min", one(&u.0), class(u))
    });
    let ready = on("ready").map(|u| {
        let waits = match u.1["waits_on"].as_str() {
            Some(w) => format!(" waits on {}", one(w)),
            None => String::new(),
        };
        format!("unit {} ready {}{waits}", one(&u.0), class(u))
    });
    let mut off: Vec<&Found> = units.iter().copied().filter(|u| deferred(u)).collect();
    off.sort_by_key(|u| u.0.clone());
    let put_off = off.iter().map(|u| format!("unit {} deferred", one(&u.0)));
    let entries: Vec<String> = stopped
        .chain(accepted)
        .chain(owed)
        .chain(running)
        .chain(ready)
        .chain(put_off)
        .collect();
    let mut unit = vec![format!(
        "unit {}",
        counted(
            &UNITS,
            live.iter().map(|u| &u.1["state"]),
            units.len() - live.len()
        )
    )];
    unit.extend(capped("unit", entries, CAP_UNITS - 1));

    // The findings of the intent, newest first, and how many others of severity act or urgent are open.
    let (own, other): (Vec<&Found>, Vec<&Found>) =
        (facts.findings.iter()).partition(|f| belongs(&f.1, key, named));
    let found: Vec<String> = (own.iter())
        .map(|(k, f)| {
            format!(
                "needs finding {} {}: {}",
                one(k),
                value(&f["severity"]),
                one(text(&f["summary"]))
            )
        })
        .collect();
    let others = other.iter().filter(|f| severe(&f.1)).count();
    let elsewhere = (others > 0).then(|| format!("needs (+{others} elsewhere: ap status --all)"));
    let needs = sectioned("needs", found, elsewhere, CAP_NEEDS);

    // The holds of the intent, its units and the hosts, oldest first.
    let (own, other): (Vec<&Found>, Vec<&Found>) = facts.holds.iter().partition(|h| {
        names_of(&h.1, "intent", key)
            || subject_of(&h.1).is_some_and(|(t, k)| t == "host" || (t == "unit" && named(k)))
    });
    let held: Vec<String> = (own.iter())
        .map(|h| {
            let scope = match h.1["scope"].as_str() {
                Some(x) => format!(" scope {}", one(x)),
                None => String::new(),
            };
            let subject =
                subject_of(&h.1).map_or(String::new(), |(t, k)| format!(" {t} {}", one(k)));
            format!(
                "hold {} until {}{subject}{scope}",
                value(&h.1["effect"]),
                value(&h.1["until"])
            )
        })
        .collect();
    let elsewhere = (!other.is_empty()).then(|| format!("hold (+{} elsewhere)", other.len()));
    let holds = sectioned("hold", held, elsewhere, CAP_HOLDS);

    let last = vec![match &facts.delivered {
        Some(d) => format!(
            "delivery {} {} tip {} target {}",
            value(&d["at"]),
            value(&d["end"]),
            value(&d["tip"]),
            value(&d["target"])
        ),
        None => "delivery unreadable".to_owned(),
    }];
    debug_assert!(
        status.len() <= CAP_STATUS && next.len() <= CAP_NEXT && last.len() <= CAP_DELIVERY
    );
    Ok([status, next, criterion, unit, needs, holds, last]
        .into_iter()
        .flatten()
        .take(BRIEF_LINES)
        .map(|l| cut(&l, BRIEF_BYTES - 1).0.to_owned())
        .collect())
}
/// `ap status --brief <intent>`: one block of at most `BRIEF_LINES` lines of `BRIEF_BYTES` bytes, in the
/// sections of R45. It reads what `ap status <intent>` and `ap status --all` read, and writes nothing.
fn brief(s: &mut impl System, store: Option<&str>, key: &str) -> Result<Value, Failure> {
    let Some(i) = at(store::get(s, store, "intent", key), "intent")? else {
        return Err(error("unknown_intent", "intent"));
    };
    let facts = facts(s, store)?;
    Ok(json!({"brief": brief_block(s, store, key, &i, &facts)?}))
}

/// The bytes of the first answer of a session, and the bytes of a line that names an intent of the task
/// directory. What another line may use before the lines that matter most get more stands in `SECTIONS`.
const FRONT_BYTES: usize = 2048;
/// Maximum bytes of the `00.` first-rules block printed ahead of the front-door brief (R64).
const RULES_BYTES: usize = 3072;
const FRONT_WIDE: usize = 232;
/// The first lines of the intents that are wide in a task directory: its own intents come first.
const FRONT_OWN: usize = 4;
/// The lines a section other than the intents keeps while an intent could still have a line of its own.
const FRONT_KEPT: usize = 3;
/// The sections, in their order: the name in a row of `sql_front_door`, the words over its lines, and the
/// least bytes of a line.
const SECTIONS: [(&str, &str, usize); 4] = [
    ("intent", "next steps of the open intents", 64),
    ("owner", "waits for the owner", 120),
    ("broken", "broken", 64),
    ("hold", "active holds", 64),
];
/// `ap status` and `ap status --brief`: the current `00.` first rules in at most `RULES_BYTES` bytes ahead
/// of the rows of `sql_front_door` and the record of the last delivery in at most `FRONT_BYTES` bytes
/// (R63, R64), or more when the active holds alone need more. A store whose schema has no such function is read by `searched_rows`.
type FrontDoorQueries = (
    Result<Vec<Value>, Failure>,
    Result<Vec<String>, Failure>,
    Result<Option<String>, Failure>,
    (Option<String>, Option<String>),
);
fn front_door_rows(
    s: &mut impl System,
    store: Option<&str>,
    dir: &str,
) -> Result<Vec<Value>, Failure> {
    let asked = json!({ "directory": dir });
    let door = store::function_with_default_role(s, store, "sql_front_door", &asked, "watch");
    let mut rows = match door {
        Err(f) if store::code(&f) == "unknown_function" => searched_rows(s, store, dir)?,
        answer => {
            let mut rows = answer?
                .as_array()
                .ok_or_else(|| error("store_answer_unreadable", "fn"))?
                .clone();
            add_unit_rows(s, store, &mut rows)?;
            add_hold_rows(s, store, &mut rows)?;
            rows
        }
    };
    drop_landed_prs(s, store, &mut rows)?;
    Ok(rows)
}
fn run_front_door_queries<S: System, F: Fn() -> S + Sync>(
    s: &mut impl System,
    parallel: bool,
    make_sys: F,
    store: Option<&str>,
    dir: &str,
    now: u64,
) -> FrontDoorQueries {
    if parallel {
        std::thread::scope(|scope| {
            let h_rules = scope.spawn(|| {
                let mut sys = make_sys();
                rules_lines(&mut sys, store)
            });
            let h_parked = scope.spawn(|| {
                let mut sys = make_sys();
                parked_line(&mut sys, store)
            });
            let h_builders = scope.spawn(|| {
                let mut sys = make_sys();
                builders_line(&mut sys, store, now)
            });
            let rows_res = front_door_rows(s, store, dir);
            let brief_res = h_rules
                .join()
                .unwrap_or_else(|_| Err(error("process_failed", "rules")));
            let parked_res = h_parked
                .join()
                .unwrap_or_else(|_| Err(error("process_failed", "parked")));
            let builders_res = h_builders
                .join()
                .unwrap_or_else(|_| (None, Some("process_failed".to_owned())));
            (rows_res, brief_res, parked_res, builders_res)
        })
    } else {
        let rows_res = front_door_rows(s, store, dir);
        if rows_res.is_err() {
            return (rows_res, Ok(vec![]), Ok(None), (None, None));
        }
        let brief_res = rules_lines(s, store);
        if brief_res.is_err() {
            return (rows_res, brief_res, Ok(None), (None, None));
        }
        let parked_res = parked_line(s, store);
        if parked_res.is_err() {
            return (rows_res, brief_res, parked_res, (None, None));
        }
        let builders_res = builders_line(s, store, now);
        (rows_res, brief_res, parked_res, builders_res)
    }
}
fn front_door(
    s: &mut impl System,
    store: Option<&str>,
    directory: Option<&str>,
) -> Result<Value, Failure> {
    let dir = match directory {
        Some(d) => d.to_owned(),
        None => {
            let io = || error("io_error", "directory");
            let cwd = s.cwd().map_err(|_| io())?;
            cwd.to_str().ok_or_else(io)?.to_owned()
        }
    };
    let own = s
        .work_root()
        .to_str()
        .is_some_and(|w| dir.starts_with(&format!("{w}/")));
    let now = s
        .wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (rows_res, brief_res, parked_res, (builders, builders_left)) =
        run_front_door_queries(s, s.parallel_quota_probes(), || Host, store, &dir, now);
    let mut rows = rows_res?;
    let mut brief = brief_res?;
    let parked = parked_res?;
    let record = delivery(s);
    let installed = match record {
        None => "installed: no record of a delivery can be read here".to_owned(),
        Some(d) => format!(
            "installed: the last delivery ended {} at {}, main {}",
            one(text(&d["end"])),
            one(text(&d["at"])),
            cut(&one(text(&d["tip"])), 8).0
        ),
    };
    if let Some(code) = builders_left {
        rows.push(more_row("builders", &code));
    }
    let form = form::line(&s.work_root(), &dir, FRONT_WIDE);
    let extra = builders.into_iter().chain(form).chain(parked).collect();
    brief.extend(front_lines(&rows, now, own, extra, installed));
    Ok(json!({"brief": brief}))
}
/// Reviews that started before this moment, when the lineage of author runs was installed, seldom name their author run.
const BUILDERS_NAMED_SINCE: &str = "2026-12-27T01:23:00Z";
/// One fixed line of `sql_builder_outcomes` since the later of 14 days ago and
/// `BUILDERS_NAMED_SINCE` (R63), bounded to `FRONT_WIDE` bytes by naming fewer than 4 rows when
/// needed, or a `left out` entry on a refusal other than `unknown_function` or when no row fits
/// (`too_long`). `unknown_function` is silent.
fn builders_line(
    s: &mut impl System,
    store: Option<&str>,
    now: u64,
) -> (Option<String>, Option<String>) {
    let since = utc(now.saturating_sub(14 * DAY)).max(BUILDERS_NAMED_SINCE.to_owned());
    let answer = match store::function_with_default_role(
        s,
        store,
        "sql_builder_outcomes",
        &json!({ "since": since }),
        "watch",
    ) {
        Ok(v) => v,
        Err(f) if store::code(&f) == "unknown_function" => return (None, None),
        Err(f) => return (None, Some(store::code(&f).to_owned())),
    };
    let Some(rows) = answer.as_array() else {
        return (None, Some("unreadable".to_owned()));
    };
    let items: Vec<String> = rows
        .iter()
        .filter(|r| r["first_looks"].as_u64().unwrap_or(0) >= 5)
        .take(4)
        .map(|r| {
            let model = one(text(&r["model"]));
            let effort = one(text(&r["effort"]));
            let repair = r["repair"].as_u64().unwrap_or(0);
            let first = r["first_looks"].as_u64().unwrap_or(0);
            if effort.is_empty() {
                format!("{model} {repair} of {first}")
            } else {
                format!("{model} {effort} {repair} of {first}")
            }
        })
        .collect();
    if items.is_empty() {
        return (None, None);
    }
    let day = &since[5..10];
    let prefix = format!(
        "builders, first looks since {day} that name one, sent to repair (not corrected for size): "
    );
    let mut shown = items.len();
    while shown > 0 {
        let line = format!("{prefix}{}", items[..shown].join(", "));
        if line.len() <= FRONT_WIDE {
            return (Some(line), None);
        }
        shown -= 1;
    }
    (None, Some("too_long".to_owned()))
}
/// Bounded `rules not shown: ...` line fitting within `max` bytes, naming each omitted key when
/// all fit and counting the remainder otherwise.
fn omitted_rules_line(keys: &[&str], max: usize) -> String {
    let prefix = "rules not shown: ";
    let whole = format!("{prefix}{}", keys.join(", "));
    if whole.len() <= max {
        return whole;
    }
    let mut buf = prefix.to_owned();
    let mut shown = 0;
    for (i, key) in keys.iter().enumerate() {
        let sep = if shown == 0 { "" } else { ", " };
        let rem = keys.len() - i - 1;
        let tail = if rem > 0 {
            format!(", (+{rem} more)")
        } else {
            String::new()
        };
        if buf.len() + sep.len() + key.len() + tail.len() <= max {
            buf.push_str(sep);
            buf.push_str(key);
            shown += 1;
        } else {
            let rest = keys.len() - shown;
            if shown == 0 {
                let suffix = if rest > 1 {
                    format!("..., (+{} more)", rest - 1)
                } else {
                    "...".to_owned()
                };
                let room = max.saturating_sub(buf.len() + suffix.len());
                buf.push_str(cut(key, room).0);
                buf.push_str(&suffix);
            } else {
                buf.push_str(&format!(", (+{rest} more)"));
            }
            break;
        }
    }
    buf
}
/// Current principles whose `order_key` begins with `00.`, ordered by `order_key` then key and
/// printed whole within `RULES_BYTES` bytes (R63, R64). Empty when the store holds none.
fn rules_lines(s: &mut impl System, store: Option<&str>) -> Result<Vec<String>, Failure> {
    let q = vec![eq("status", "current")];
    let cols = &["order_key", "statement"];
    let found = at(
        store::search_selected(s, store, "principle", q, cols, store::BULK_PAGE),
        "principles",
    )?;
    let mut rules: Vec<(String, String, String)> = found
        .into_iter()
        .filter_map(|(k, p)| {
            let order = p["order_key"].as_str()?;
            order.starts_with("00.").then(|| {
                let key = one(&k);
                let line = format!("{} {}: {}", one(order), key, one(text(&p["statement"])));
                (order.to_owned(), key, line)
            })
        })
        .collect();
    if rules.is_empty() {
        return Ok(vec![]);
    }
    rules.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let head = "first rules:".to_owned();
    let head_bytes = head.len() + 1;
    let total: usize = head_bytes + rules.iter().map(|(_, _, l)| l.len() + 1).sum::<usize>();
    if total <= RULES_BYTES {
        let mut out = Vec::with_capacity(rules.len() + 1);
        out.push(head);
        out.extend(rules.into_iter().map(|(_, _, l)| l));
        return Ok(out);
    }
    let mut prefix = Vec::with_capacity(rules.len() + 1);
    prefix.push(head_bytes);
    for (_, _, l) in &rules {
        prefix.push(prefix.last().copied().unwrap_or(0) + l.len() + 1);
    }
    let keys: Vec<&str> = rules.iter().map(|(_, k, _)| k.as_str()).collect();
    for kept in (0..rules.len()).rev() {
        let note = format!("rules not shown: {}", keys[kept..].join(", "));
        if prefix[kept] + note.len() < RULES_BYTES {
            let mut out = Vec::with_capacity(kept + 2);
            out.push(head);
            out.extend(rules.into_iter().take(kept).map(|(_, _, l)| l));
            out.push(note);
            return Ok(out);
        }
    }
    let room = RULES_BYTES.saturating_sub(head_bytes + 1);
    Ok(vec![head, omitted_rules_line(&keys, room)])
}
/// One line naming how many planned findings belong to a `met` or `retired` intent, with how many
/// of them are `act` or `urgent`; none when there are none (R67).
fn parked_line(s: &mut impl System, store: Option<&str>) -> Result<Option<String>, Failure> {
    let q = vec![any("status", &["met", "retired"])];
    let closed = at(
        store::search_selected(s, store, "intent", q, &["status"], store::BULK_PAGE),
        "intents",
    )?;
    if closed.is_empty() {
        return Ok(None);
    }
    let keys: BTreeSet<&str> = closed.iter().map(|(k, _)| k.as_str()).collect();
    let cols = &["severity", "intent"];
    let q = vec![eq("state", "planned")];
    let planned = at(
        store::search_selected(s, store, "finding", q, cols, store::BULK_PAGE),
        "findings",
    )?;
    let (mut total, mut urgent_or_act) = (0usize, 0usize);
    for (_, f) in &planned {
        let ik = f["intent"]["native_key"].as_str();
        if ik.is_some_and(|k| keys.contains(k)) {
            total += 1;
            urgent_or_act += usize::from(f["severity"] == "act" || f["severity"] == "urgent");
        }
    }
    let noun = if total == 1 { "finding" } else { "findings" };
    Ok((total > 0).then(|| {
        format!("parked: {total} planned {noun} on closed intents ({urgent_or_act} act or urgent)")
    }))
}
/// Parse `(pull_request, repository)` from a broken pull-request row (`"pull request <n> of <repo> did not land: ..."`).
fn broken_pr_row(row: &Value) -> Option<(u64, &str)> {
    if row["section"] != "broken" {
        return None;
    }
    let rest = row["text"].as_str()?.strip_prefix("pull request ")?;
    let (num, after) = rest.split_once(" of ")?;
    let (repo, _) = after.split_once(" did not land:")?;
    (!repo.is_empty()).then_some((num.parse::<u64>().ok()?, repo))
}
/// Whether a pull request reported under `broken` is already merged or has its head in `main` (R67).
fn pr_already_landed(
    s: &mut impl System,
    store: Option<&str>,
    merge_key: &str,
    pr: u64,
    repo: &str,
) -> Result<bool, Failure> {
    let merge = at(store::get(s, store, "merge", merge_key), "merge")?;
    let (mut head, mut unit_key) = (None, None);
    if let Some(m) = merge.as_ref() {
        if m["outcome"] == "landed" {
            return Ok(true);
        }
        head = m["head"].as_str().filter(|h| {
            !h.is_empty() && !h.starts_with('-') && h.bytes().all(|b| b.is_ascii_hexdigit())
        });
        unit_key = m["unit"]["native_key"].as_str();
    }
    let cloned = crate::policy::clone_of(s, repo).ok();
    if let Some(clone) = cloned.as_deref() {
        let targets = ["origin/main", "main"];
        let ancestor = head.is_some_and(|h| {
            targets.into_iter().any(|t| {
                crate::review::git(s, clone, &["merge-base", "--is-ancestor", h, t]).is_ok()
            })
        });
        if ancestor {
            return Ok(true);
        }
        let grep = format!("--grep=Merge pull request #{pr}([^0-9]|$)|\\(#{pr}\\)");
        for t in targets {
            let cmd = [
                "log",
                "-n",
                "1",
                "--format=%H",
                "--extended-regexp",
                &grep,
                t,
            ];
            match crate::review::git(s, clone, &cmd) {
                Ok(out) if !out.trim().is_empty() => return Ok(true),
                Ok(_) => break,
                Err(_) => continue,
            }
        }
    }
    if let Some(uk) = unit_key
        && at(store::get(s, store, "unit", uk), "unit")?.is_some_and(|u| u["state"] == "merged")
    {
        return Ok(true);
    }
    if merge.is_some() && cloned.is_none() {
        let q = vec![json!({"eq": ["pull_request", pr]})];
        let cols = &["repository", "outcome"];
        let others = at(
            store::search_selected(s, store, "merge", q, cols, store::STATUS_PAGE),
            "merges",
        )?;
        if others
            .iter()
            .any(|(_, m)| m["repository"] == repo && m["outcome"] == "landed")
        {
            return Ok(true);
        }
    }
    Ok(false)
}
/// Omit any broken pull-request row whose head is an ancestor of main or that is already merged (R67).
fn drop_landed_prs(
    s: &mut impl System,
    store: Option<&str>,
    rows: &mut Vec<Value>,
) -> Result<(), Failure> {
    let mut keep = Vec::with_capacity(rows.len());
    for row in rows.drain(..) {
        if let Some((pr, repo)) = broken_pr_row(&row) {
            let (key, repo) = (text(&row["key"]).to_owned(), repo.to_owned());
            if pr_already_landed(s, store, &key, pr, &repo)? {
                continue;
            }
        }
        keep.push(row);
    }
    *rows = keep;
    Ok(())
}
/// The `left out: ...` summary within `FRONT_WIDE` bytes, counting any entries that do not fit.
fn left_line(items: &[String]) -> String {
    if items.is_empty() {
        return "left out: nothing".to_owned();
    }
    let whole = format!("left out: {}", items.join("; "));
    if whole.len() <= FRONT_WIDE {
        return whole;
    }
    let mut buf = "left out: ".to_owned();
    let mut shown = 0;
    for (i, item) in items.iter().enumerate() {
        let sep = if shown == 0 { "" } else { "; " };
        let rem = items.len() - i - 1;
        let tail = if rem > 0 {
            format!("; (+{rem} more)")
        } else {
            String::new()
        };
        if buf.len() + sep.len() + item.len() + tail.len() <= FRONT_WIDE {
            buf.push_str(sep);
            buf.push_str(item);
            shown += 1;
        } else {
            let rest = items.len() - shown;
            if shown == 0 {
                let suffix = if rest > 1 {
                    format!("...; (+{} more)", rest - 1)
                } else {
                    "...".to_owned()
                };
                let room = FRONT_WIDE.saturating_sub(buf.len() + suffix.len());
                buf.push_str(cut(item, room).0);
                buf.push_str(&suffix);
            } else {
                buf.push_str(&format!("; (+{rest} more)"));
            }
            break;
        }
    }
    buf
}
/// The lines of the first answer. A line is cut to its share of the bytes; when even the least share is too
/// much, rows are left out from the end of a section and counted in the last line.
fn front_lines(
    rows: &[Value],
    now: u64,
    own: bool,
    extra: Vec<String>,
    installed: String,
) -> Vec<String> {
    let place = |name: &str| SECTIONS.iter().position(|s| s.0 == name);
    let mut lines: [Vec<String>; 4] = Default::default();
    let (mut out, mut other) = ([0u64; 4], vec![]);
    for r in rows {
        let (key, said) = (one(text(&r["key"])), one(text(&r["text"])));
        let age = r["at"]
            .as_str()
            .and_then(epoch)
            .map(|t| now.saturating_sub(t));
        let age = match age {
            Some(s) if s >= DAY => format!(" {}d", s / DAY),
            Some(s) if s >= 3600 => format!(" {}h", s / 3600),
            Some(s) => format!(" {}m", s / 60),
            None => String::new(),
        };
        match (place(text(&r["section"])), place(&key)) {
            // A key the store drew for itself (`act-...`) tells a reader nothing.
            (Some(n), _) if key.starts_with("act-") => lines[n].push(format!("-{age}: {said}")),
            (Some(n), _) => lines[n].push(format!("{key}{age}: {said}")),
            // A row `more` with the name of a section counts its rows the store did not give.
            (None, Some(n)) if text(&r["section"]) == "more" => {
                let count = said.split(' ').next().and_then(|c| c.parse::<u64>().ok());
                out[n] += count.unwrap_or(1);
            }
            (None, _) => other.push(format!("{key}: {said}")),
        }
    }
    loop {
        let heads: Vec<String> = (SECTIONS.iter().zip(&lines).enumerate())
            .map(|(n, ((_, words, _), l))| match (l.is_empty(), out[n]) {
                (true, 0) => format!("{words}: none"),
                (true, k) => format!("{words}: {k} not shown"),
                (false, _) => format!("{words}:"),
            })
            .collect();
        let left: Vec<String> = (SECTIONS.iter().zip(&out))
            .filter(|(_, n)| **n > 0)
            .map(|((name, ..), n)| format!("{name}: {n} not shown"))
            .chain(other.iter().cloned())
            .collect();
        let last = format!(
            "{}. Everything: ap status --all; one: ap status <key>",
            left_line(&left)
        );
        // The least share of each line, then what is left over: to the owner's lines and the holds first.
        let least = |n: usize, i: usize, l: &String| match own && n == 0 && i < FRONT_OWN {
            true => (l.len() + 1).min(FRONT_WIDE),
            false => (l.len() + 1).min(SECTIONS[n].2),
        };
        let mut share: Vec<Vec<usize>> = (lines.iter().enumerate())
            .map(|(n, all)| {
                all.iter()
                    .enumerate()
                    .map(|(i, l)| least(n, i, l))
                    .collect()
            })
            .collect();
        let fixed: usize = heads
            .iter()
            .chain(&extra)
            .chain([&installed, &last])
            .map(|l| l.len() + 1)
            .sum();
        let used = fixed + share.iter().flatten().sum::<usize>();
        if used > FRONT_BYTES {
            let long = |n: &usize| lines[*n].len() > FRONT_KEPT;
            let most = [0, 1, 2]
                .into_iter()
                .max_by_key(|n| lines[*n].len())
                .unwrap_or(0);
            let from = [2, 1].into_iter().find(long).unwrap_or(most);
            if lines[from].pop().is_some() {
                out[from] += 1;
                continue;
            }
        }
        let mut spare = FRONT_BYTES.saturating_sub(used);
        for n in [1, 3, 0, 2] {
            for (width, l) in share[n].iter_mut().zip(&lines[n]) {
                let more = (l.len() + 1 - *width).min(spare);
                (*width, spare) = (*width + more, spare - more);
            }
        }
        let mut all = vec![];
        for (n, head) in heads.into_iter().enumerate() {
            all.push(head);
            for (width, l) in share[n].iter().zip(&lines[n]) {
                all.push(match l.len() < *width {
                    true => l.clone(),
                    false => format!("{}...", cut(l, width.saturating_sub(4)).0),
                });
            }
        }
        all.extend(extra);
        all.extend([installed, last]);
        return all;
    }
}
/// Whether a merged unit owes a recorded use (R45).
fn owes_use(u: &Value) -> bool {
    let given = u["use"].as_str().filter(|t| !t.is_empty());
    given.is_some_and(|t| !t.starts_with("none:")) && u["used_at"].is_null()
}
/// One row of the front door: `said` on one line, at most 200 bytes, ending with `...` if cut (R64).
fn front_row(section: &str, key: &str, said: &str, at: &Value) -> Value {
    let cleaned = one(said);
    let (head, was_cut) = cut(&cleaned, 200);
    let text = match was_cut {
        true => format!("{}...", cut(&cleaned, 197).0),
        false => head.to_owned(),
    };
    json!({"section": section, "key": key, "text": text, "at": at})
}
fn more_row(key: &str, said: &str) -> Value {
    json!({"section": "more", "key": key, "text": said, "at": ""})
}
/// Add stopped units under `broken` and counts of accepted units and owed uses under `more`,
/// deduplicated against any rows `sql_front_door` already gave.
fn add_unit_rows(
    s: &mut impl System,
    store: Option<&str>,
    rows: &mut Vec<Value>,
) -> Result<(), Failure> {
    let want = vec![any("state", &["stopped", "accepted"])];
    let mut units = list(s, store, "unit", "units", want)?;
    units.sort_by_key(|(k, _)| k.clone());
    let (mut stopped, mut accepted) = (vec![], 0usize);
    for (k, u) in &units {
        if u["state"] == "stopped" {
            let seen = rows
                .iter()
                .any(|r| r["section"] == "broken" && r["key"] == k.as_str());
            if !seen {
                let cause = u["stop_cause"].as_str().filter(|c| !c.is_empty());
                let at = if u["ended_at"].is_string() {
                    &u["ended_at"]
                } else {
                    &u["amended_at"]
                };
                let said = format!("unit stopped: {}", cause.unwrap_or("-"));
                stopped.push(front_row("broken", k, &said, at));
            }
        } else if u["state"] == "accepted" {
            accepted += 1;
        }
    }
    if !stopped.is_empty() {
        stopped.append(rows);
        *rows = stopped;
    }
    if !rows
        .iter()
        .any(|r| r["section"] == "more" && r["key"] == "unit")
    {
        let owed = match store::function_with_default_role(
            s,
            store,
            "sql_units_owing_use",
            &json!({}),
            "watch",
        ) {
            Ok(v) => v
                .as_array()
                .ok_or_else(|| error("store_answer_unreadable", "fn"))?
                .len(),
            Err(f) if store::code(&f) == "unknown_function" => {
                list(s, store, "unit", "units", vec![eq("state", "merged")])?
                    .iter()
                    .filter(|(_, u)| owes_use(u))
                    .count()
            }
            Err(f) => return Err(f),
        };
        let parts: Vec<String> = [(accepted, "accepted"), (owed, "owed use")]
            .into_iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, w)| format!("{n} {w}"))
            .collect();
        if !parts.is_empty() {
            rows.push(more_row("unit", &parts.join(", ")));
        }
    }
    Ok(())
}
/// When `sql_front_door` truncated active holds (a `more` row for `hold`), read all active holds
/// directly so no active hold is ever omitted from the brief.
fn add_hold_rows(
    s: &mut impl System,
    store: Option<&str>,
    rows: &mut Vec<Value>,
) -> Result<(), Failure> {
    if !rows
        .iter()
        .any(|r| r["section"] == "more" && r["key"] == "hold")
    {
        return Ok(());
    }
    let mut holds = active_holds(s, store)?;
    holds.sort_by_key(|(k, h)| (Reverse(text(&h["set_at"]).to_owned()), k.clone()));
    rows.retain(|r| !(r["section"] == "more" && r["key"] == "hold"));
    for (k, h) in &holds {
        let seen = rows
            .iter()
            .any(|r| r["section"] == "hold" && r["key"] == k.as_str());
        if !seen {
            rows.push(front_row("hold", k, text(&h["effect"]), &h["set_at"]));
        }
    }
    Ok(())
}
/// The rows of `sql_front_door` for a store whose schema does not have the function yet, by one search for each
/// section, plus counts of what is left out or unread. It goes when every store has the function.
fn searched_rows(
    s: &mut impl System,
    store: Option<&str>,
    dir: &str,
) -> Result<Vec<Value>, Failure> {
    let mut rows = vec![];
    let open = vec![any("status", &["draft", "assumed", "confirmed"])];
    let (drafts, mut intents): (Vec<_>, Vec<_>) = list(s, store, "intent", "intents", open)?
        .into_iter()
        .partition(|(_, i)| i["status"] == "draft");
    let inside = |i: &Value| {
        let of = i["directory"].as_str().map(|d| d.trim_end_matches('/'));
        of.filter(|d| !d.is_empty()).is_some_and(|d| {
            dir.strip_prefix(d)
                .is_some_and(|r| r.is_empty() || r.starts_with('/'))
        })
    };
    let newest = |v: &Value| Reverse(text(v).to_owned());
    intents.sort_by_key(|(k, i)| (!inside(i), newest(&i["amended_at"]), k.clone()));
    for (k, i) in &intents {
        let notes = text(&i["notes"]);
        let step = |l: &&str| l.get(..4).is_some_and(|w| w.eq_ignore_ascii_case("next"));
        let step = notes.lines().find(step).or(notes.lines().next());
        let step = step.unwrap_or("no next step recorded");
        let step = step
            .split_once(':')
            .filter(|(w, _)| w.len() == 4)
            .map_or(step, |(_, t)| t);
        rows.push(front_row("intent", k, step.trim(), &i["amended_at"]));
    }
    let open = vec![eq("state", "open"), eq("to", "user")];
    let mut questions = list(s, store, "question", "questions", open)?;
    questions.sort_by_key(|(k, q)| (text(&q["asked_at"]).to_owned(), k.clone()));
    for (k, q) in &questions {
        let said = format!("question: {}", text(&q["text"]));
        rows.push(front_row("owner", k, &said, &q["asked_at"]));
    }
    let (mut findings, hidden): (Vec<_>, Vec<_>) = open_findings(s, store)?
        .into_iter()
        .partition(|(_, f)| severe(f));
    sort_findings(&mut findings);
    for (k, f) in &findings {
        rows.push(front_row(
            "broken",
            k,
            text(&f["summary"]),
            &f["last_seen_at"],
        ));
    }
    let mut holds = active_holds(s, store)?;
    sort_holds(&mut holds);
    for (k, h) in &holds {
        rows.push(front_row("hold", k, text(&h["effect"]), &h["set_at"]));
    }
    if !drafts.is_empty() {
        rows.push(more_row("draft", &format!("{} not shown", drafts.len())));
    }
    add_unit_rows(s, store, &mut rows)?;
    let reqs = vec![eq("status", "current"), eq("route", "unrouted")];
    let unrouted = list(s, store, "request", "requests", reqs)?.len();
    if unrouted > 0 {
        rows.push(more_row("request", &format!("{unrouted} unrouted")));
    }
    if !hidden.is_empty() {
        rows.push(more_row("finding", &format!("{} not shown", hidden.len())));
    }
    rows.push(more_row(
        "not read",
        "merges and installs (no sql_front_door)",
    ));
    Ok(rows)
}

pub fn execute(s: &mut impl System, store: Option<&str>, call: &Call) -> Result<Value, Failure> {
    match call {
        Call::Overview => overview(s, store),
        Call::Key(key) => keyed(s, store, key, false, false),
        Call::KeyAll(key) => keyed(s, store, key, true, false),
        Call::KeyFull(key) => keyed(s, store, key, false, true),
        Call::WaitPr {
            pull_request,
            repository,
            installed,
            timeout,
        } => wait_pr(
            s,
            store,
            *pull_request,
            repository.as_deref(),
            *installed,
            *timeout,
        ),
        Call::Brief(intent) => brief(s, store, intent),
        Call::Open(directory) => front_door(s, store, directory.as_deref()),
        Call::Wait(intent, timeout) => wait(s, store, intent, *timeout, None),
        Call::WaitSinceSeq(intent, timeout, since_seq) => {
            wait(s, store, intent, *timeout, Some(*since_seq))
        }
        Call::Indicators(intent) => indicators(s, store, intent.as_deref()),
        Call::SqlBrief => sql_brief(s, store),
    }
}

/// Maximum number of overlapping unit pairs reported by `--sql-brief`.
const OVERLAP_LIMIT: usize = 50;
/// Maximum number of intents reported by `--sql-brief`.
const INTENT_LIMIT: usize = 6;
/// Maximum number of credit-pool routes reported by `--sql-brief`.
const ROUTE_LIMIT: usize = 3;
/// Maximum number of unhealthy services reported by `--sql-brief`.
const SERVICE_LIMIT: usize = 6;
/// Maximum number of lines emitted by `--sql-brief --text`.
const TEXT_MAX_LINES: usize = 40;

/// Cap `sql_work_brief` rows to `INTENT_LIMIT`, preferring rows with `units_draft > 0` or
/// `units_owing_use > 0` while preserving relative SQL order. Returns `(capped_rows, total)`.
fn cap_intents(raw: Value) -> (Value, usize) {
    let Some(rows) = raw.as_array() else {
        return (raw, 0);
    };
    let total = rows.len();
    if total <= INTENT_LIMIT {
        return (raw, total);
    }
    let is_active = |row: &Value| {
        row["units_draft"].as_u64().unwrap_or(0) > 0
            || row["units_owing_use"].as_u64().unwrap_or(0) > 0
    };
    let (mut active, rest): (Vec<Value>, Vec<Value>) = rows.iter().cloned().partition(is_active);
    active.extend(rest);
    active.truncate(INTENT_LIMIT);
    (Value::Array(active), total)
}

/// Cap `sql_route_model` rows to `ROUTE_LIMIT`, keeping the top SQL order. Returns
/// `(capped_rows, total)`.
fn cap_routes(raw: Value) -> (Value, usize) {
    let Some(rows) = raw.as_array() else {
        return (raw, 0);
    };
    let total = rows.len();
    if total <= ROUTE_LIMIT {
        return (raw, total);
    }
    (Value::Array(rows[..ROUTE_LIMIT].to_vec()), total)
}

/// True when a `sql_service_health` row reports a non-ok outcome or silent service.
fn is_unhealthy_service(row: &Value) -> bool {
    row["last_outcome"].as_str().is_some_and(|s| s != "ok") || row["silent"].as_bool() == Some(true)
}

/// Keep only unhealthy `sql_service_health` rows whose systemd unit is still installed, marking
/// `service_degraded: true`, capped to `SERVICE_LIMIT`, preserving SQL order. Returns
/// `(capped_unhealthy, services_total, services_unhealthy)`.
fn cap_services(s: &impl System, raw: Value) -> (Value, Value, Value) {
    let Some(rows) = raw.as_array() else {
        return (raw, Value::Null, Value::Null);
    };
    let installed: Vec<&Value> = rows
        .iter()
        .filter(|r| r["service"].as_str().is_some_and(|n| s.unit_installed(n)))
        .collect();
    let total = installed.len();
    let mut unhealthy: Vec<Value> = installed
        .into_iter()
        .filter(|r| is_unhealthy_service(r))
        .map(|r| {
            let mut row = r.clone();
            if let Some(obj) = row.as_object_mut() {
                obj.insert("service_degraded".to_owned(), json!(true));
            }
            row
        })
        .collect();
    let unhealthy_total = unhealthy.len();
    unhealthy.truncate(SERVICE_LIMIT);
    (
        Value::Array(unhealthy),
        json!(total),
        json!(unhealthy_total),
    )
}

/// Keep the first row for each `(unit, other_unit)` pair (the first shared pattern in SQL order),
/// whole (so `state` and `other_state` stay), capped at `OVERLAP_LIMIT` pairs. The function itself
/// returns at most 50 rows before this keeps one per pair, so rows past 50 are not listed.
fn first_overlaps(raw: Value) -> Value {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for row in raw.as_array().into_iter().flatten() {
        let (Some(unit), Some(other)) = (row["unit"].as_str(), row["other_unit"].as_str()) else {
            continue;
        };
        if seen.insert((unit.to_owned(), other.to_owned())) {
            out.push(row.clone());
            if out.len() == OVERLAP_LIMIT {
                break;
            }
        }
    }
    Value::Array(out)
}

/// The rows of `sql_write_set_overlap` whose shared pattern is not a shared documentation file the
/// host's policy declares (`repositories.<name>.shared_docs`, `specs/ap/policy.md` R24): the rows name
/// no repository, so a path any repository declares is left out (R58). A policy that cannot be read
/// leaves every row.
fn without_shared_docs(s: &impl System, rows: Value) -> Value {
    let policy = crate::policy::policy(s).ok().flatten().unwrap_or_default();
    let all = policy.get("repositories").and_then(Value::as_object);
    let mut shared: Vec<String> = vec![];
    for (name, entry) in all.into_iter().flatten() {
        if let Ok(r) = crate::policy::resolvable(name, entry) {
            shared.extend(r.shared_docs);
        }
    }
    match rows {
        Value::Array(rows) if !shared.is_empty() => Value::Array(
            rows.into_iter()
                .filter(|r| {
                    !r["pattern"]
                        .as_str()
                        .is_some_and(|p| shared.iter().any(|d| d == p))
                })
                .collect(),
        ),
        rows => rows,
    }
}

/// The queue of ready units of `sql_next_units` (schema version 43), or null when the store's
/// schema has no such function yet (`unknown_function`); any other refusal passes on (R58).
fn next_units(s: &mut impl System, store: Option<&str>) -> Result<Value, Failure> {
    match store::function_with_default_role(s, store, "sql_next_units", &json!({}), "watch") {
        Err(f) if store::code(&f) == "unknown_function" => Ok(Value::Null),
        answer => answer,
    }
}

/// Service health summary of `sql_service_health` (schema version 52), or null when the store's
/// schema has no such function yet (`unknown_function`); any other refusal passes on (R58).
fn service_health(s: &mut impl System, store: Option<&str>) -> Result<Value, Failure> {
    match store::function_with_default_role(s, store, "sql_service_health", &json!({}), "watch") {
        Err(f) if store::code(&f) == "unknown_function" => Ok(Value::Null),
        answer => answer,
    }
}

/// Executes all five read-only `sql_brief` functions in one `ont read` snapshot (`R70`).
/// Returns `None` when the door service is active or when the batch call itself fails or has an
/// unexpected top-level shape so the caller falls back to the five single `ont fn` calls.
fn sql_brief_batch(
    s: &mut impl System,
    store: Option<&str>,
) -> Option<Result<[Value; 5], Failure>> {
    let has_role = s
        .environment()
        .iter()
        .any(|(k, v)| k == "ONT_ROLE" && !v.is_empty());
    // `store::answer_in` cannot default `ONT_ROLE` to `watch`, so skip batching when unset
    // to preserve exact `store::function_with_default_role` parity (R58, R70).
    if !has_role || store::service_socket(s).is_some() {
        return None;
    }
    let body = json!({
        "domain": "work",
        "reads": [
            {"op": "fn", "name": "sql_work_brief", "request": {"parameters": {}}},
            {"op": "fn", "name": "sql_route_model", "request": {"parameters": {"risk_tier": "high"}}},
            {"op": "fn", "name": "sql_write_set_overlap", "request": {"parameters": {}}},
            {"op": "fn", "name": "sql_next_units", "request": {"parameters": {}}},
            {"op": "fn", "name": "sql_service_health", "request": {"parameters": {}}},
        ],
    });
    let v = store::answer_in(s, store, &["read"], &body, (0, 10_000)).ok()?;
    let answers = v["answers"].as_array().filter(|a| a.len() == 5)?;
    let names = [
        "sql_work_brief",
        "sql_route_model",
        "sql_write_set_overlap",
        "sql_next_units",
        "sql_service_health",
    ];
    let mut out = [
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
    ];
    for (i, (entry, name)) in answers.iter().zip(names).enumerate() {
        let exit = entry["exit"].as_u64()?;
        let ans = &entry["answer"];
        if exit == 0 {
            if ans["function"] != name {
                return None;
            }
            out[i] = ans.get("answer")?.clone();
        } else if ans["code"] == "unknown_function" && i >= 3 {
            out[i] = Value::Null;
        } else if ans["code"] == "read_list_timeout" {
            return None;
        } else if ans["status"] == "refused" && ans["code"].is_string() {
            return Some(Err(crate::host::fail("refused", "fn", ans.clone())));
        } else {
            return None;
        }
    }
    Some(Ok(out))
}

/// Deterministic fast pre-turn context packet (R58, R70): one `ont read` batch when parallel and
/// outside the door service, falling back to five SQL function calls; zero writes.
fn sql_brief(s: &mut impl System, store: Option<&str>) -> Result<Value, Failure> {
    let [intents, routes, overlaps, next_units, raw_services] = if s.parallel_quota_probes()
        && let Some(res) = sql_brief_batch(s, store)
    {
        res?
    } else {
        [
            store::function_with_default_role(s, store, "sql_work_brief", &json!({}), "watch")?,
            store::function_with_default_role(
                s,
                store,
                "sql_route_model",
                &json!({"risk_tier": "high"}),
                "watch",
            )?,
            store::function_with_default_role(
                s,
                store,
                "sql_write_set_overlap",
                &json!({}),
                "watch",
            )?,
            next_units(s, store)?,
            service_health(s, store)?,
        ]
    };
    let (services, services_total, services_unhealthy) = cap_services(s, raw_services);
    let first_intent = intents.as_array().and_then(|rows| rows.first());
    let active_holds = first_intent
        .and_then(|row| row["active_holds"].as_u64())
        .unwrap_or(0);
    let open_findings = first_intent
        .and_then(|row| row["open_findings"].as_u64())
        .unwrap_or(0);
    let top_pool = routes
        .as_array()
        .and_then(|rows| rows.first())
        .cloned()
        .unwrap_or(Value::Null);
    let write_set_overlaps = first_overlaps(without_shared_docs(s, overlaps));
    let (intents, intents_total) = cap_intents(intents);
    let (routes, routes_total) = cap_routes(routes);
    Ok(json!({
        "intents": intents,
        "intents_total": intents_total,
        "active_holds": active_holds,
        "open_findings": open_findings,
        "top_pool": top_pool,
        "routes": routes,
        "routes_total": routes_total,
        "write_set_overlaps": write_set_overlaps,
        "next_units": next_units,
        "services": services,
        "services_total": services_total,
        "services_unhealthy": services_unhealthy,
    }))
}

/// The sum of one token member over the runs of a role, null where every run has none.
fn token_sum(runs: &[&Found], member: &str) -> Value {
    let mut all = runs.iter().filter_map(|r| r.1[member].as_u64()).peekable();
    match all.peek() {
        Some(_) => json!(all.sum::<u64>()),
        None => Value::Null,
    }
}
/// The median of the values (the mean of the two middle ones for an even count), null for none.
fn median(mut v: Vec<u64>) -> Value {
    v.sort_unstable();
    match (v.len(), v.len() / 2) {
        (0, _) => Value::Null,
        (n, m) if !n.is_multiple_of(2) => json!(v[m]),
        (_, m) if (v[m - 1] + v[m]).is_multiple_of(2) => json!((v[m - 1] + v[m]) / 2),
        (_, m) => json!((v[m - 1] + v[m]) as f64 / 2.0),
    }
}
/// The rows of an action log grouped by unit key, oldest first (the log answers newest first).
fn index_log(l: &store::Logged) -> BTreeMap<&str, Vec<&Value>> {
    let mut by_unit: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for r in l.rows.iter().rev() {
        if let Some(u) = r["parameters"]["unit"]["native_key"].as_str() {
            by_unit.entry(u).or_default().push(r);
        }
    }
    by_unit
}
/// The time of the first logged row that names the unit; none where the engine withheld rows.
fn first_at<'a>(
    by_unit: &BTreeMap<&str, Vec<&'a Value>>,
    withheld: u64,
    unit: &str,
) -> Option<&'a str> {
    if withheld != 0 {
        return None;
    }
    by_unit
        .get(unit)
        .and_then(|rows| rows.first())
        .and_then(|r| r["submitted_at"].as_str())
}
/// The messages a run counts: the sum of its `days`' `messages`, 0 for a run without days (R35).
fn messages_of(run: &Value) -> u64 {
    let days = run["days"].as_array().into_iter().flatten();
    days.filter_map(|d| d["messages"].as_u64()).sum()
}
/// Who ran a unit's implementer work (R35): `{runtime, model}` of its run of role `implementer` with the most
/// messages, then the latest `started_at`, then the smallest key; the model is `served_by` when the run has one.
/// Null when the unit has no such run.
fn ran_of(runs: &[Found]) -> Value {
    let order = |a: &&Found, b: &&Found| {
        messages_of(&a.1)
            .cmp(&messages_of(&b.1))
            .then_with(|| text(&a.1["started_at"]).cmp(text(&b.1["started_at"])))
            .then_with(|| b.0.cmp(&a.0))
    };
    let implementer = runs.iter().filter(|r| r.1["role"] == "implementer");
    match implementer.max_by(order) {
        Some((_, r)) => {
            let model = match text(&r["served_by"]) {
                "" => r["model"].clone(),
                served => json!(served),
            };
            json!({"runtime": r["runtime"], "model": model})
        }
        None => Value::Null,
    }
}
/// Pre-indexed logs for `indicator`: `(rows_by_unit, withheld)` for `start_unit`, `merge_unit`, `stop_unit`.
struct IndexedLogs<'a> {
    began: (BTreeMap<&'a str, Vec<&'a Value>>, u64),
    merged: (BTreeMap<&'a str, Vec<&'a Value>>, u64),
    stopped: (BTreeMap<&'a str, Vec<&'a Value>>, u64),
}
/// Where the cause of a stop lies (R36): the top-level string member `scope` of its detail when the detail
/// is a JSON object that holds one (those of the driver's retired local check), else a fixed table of causes;
/// `lead_rejected`, the Lead's act and not a stop of the run, has none.
fn stop_scope(stop: &Value) -> Value {
    let detail = serde_json::from_str::<Value>(text(&stop["detail"])).unwrap_or_default();
    if let Some(scope) = detail.get("scope").filter(|s| s.is_string()) {
        return scope.clone();
    }
    let scope = match text(&stop["cause"]) {
        "lead_rejected" => return Value::Null,
        // A failed local check that no rerun read is counted as the diff's, a departure from I2.
        "check_failed"
        | "acceptance_failed"
        | "secret_in_diff"
        | "path_outside_write_set"
        | "protected_path_changed"
        | "repair_limit"
        | "unresolved_threads" => "diff",
        "base_check_failed" | "merge_conflict" => "base",
        "page_cannot_hold" | "acceptance_not_runnable" => "page",
        _ => "platform",
    };
    json!(scope)
}
/// The indicators of one merged unit, read from its pre-indexed log rows, reviews and runs (README "The status").
fn indicator((key, u): &Found, reviews: &[Found], runs: &[Found], logs: &IndexedLogs<'_>) -> Value {
    let mut reviews: Vec<&Found> = reviews
        .iter()
        .filter(|(_, r)| {
            let said = ["accept", "repair"].iter().any(|v| r["verdict"] == *v);
            r["kind"] == "packet" && r["status"] == "closed" && said
        })
        .collect();
    reviews.sort_by_key(|(k, r)| (text(&r["closed_at"]).to_owned(), k.clone()));
    // A review `carry_review` made is a verdict but not a round: it is left out of the count alone.
    let rounds = reviews
        .iter()
        .filter(|(_, r)| r["carried_from"].is_null())
        .count();
    let mut tokens = serde_json::Map::new();
    for role in runs
        .iter()
        .map(|r| text(&r.1["role"]))
        .collect::<BTreeSet<_>>()
    {
        let mine: Vec<&Found> = runs.iter().filter(|r| r.1["role"] == role).collect();
        tokens.insert(role.to_owned(), json!({"input": token_sum(&mine, "input_tokens"),
            "cache_read": token_sum(&mine, "cache_read_tokens"), "cache_write": token_sum(&mine, "cache_write_tokens"),
            "output": token_sum(&mine, "output_tokens")}));
    }
    // A log the engine withheld rows of reads nothing; a missing row is a member that is null.
    let started_at = first_at(&logs.began.0, logs.began.1, key);
    let merged_at = first_at(&logs.merged.0, logs.merged.1, key);
    let minutes = (epoch(started_at.unwrap_or_default()))
        .zip(epoch(merged_at.unwrap_or_default()))
        .and_then(|(from, to)| to.checked_sub(from))
        .map(|secs| secs / 60);
    let stopped =
        (logs.stopped.1 == 0).then(|| logs.stopped.0.get(key.as_str()).into_iter().flatten());
    let stops = stopped.clone().map(|rows| {
        rows.map(|r| r["parameters"]["cause"].clone())
            .collect::<Vec<_>>()
    });
    let stop_scopes = stopped.map(|rows| {
        rows.map(|r| stop_scope(&r["parameters"]))
            .collect::<Vec<_>>()
    });
    let mut row = json!({"unit": key, "intent": key_of(&u["intent"]), "class": u["class"],
        "implementer": match u["implementer"].is_object() {
            true => json!({"runtime": u["implementer"]["runtime"], "model": u["implementer"]["model"], "effort": u["implementer"]["effort"]}),
            false => Value::Null },
        "ran": ran_of(runs), "kind": u["kind"].clone(),
        "started_at": started_at, "merged_at": merged_at, "minutes": minutes, "rounds": rounds,
        "repairs": runs.iter().filter(|r| r.1["role"] == "fixer").count(),
        "first_verdict": reviews.first().map(|r| r.1["verdict"].clone()), "stops": stops,
        "stop_scopes": stop_scopes, "tokens": tokens});
    let cut = [logs.began.1, logs.merged.1, logs.stopped.1]
        .iter()
        .any(|w| *w > 0);
    if cut || started_at.is_none() || merged_at.is_none() {
        row["log_cut"] = json!(true);
    }
    row
}
/// Minimal `select` projections covering every field read by `indicator()` (`R70`).
const INDICATOR_UNIT_FIELDS: &[&str] = &["intent", "class", "implementer", "kind"];
const INDICATOR_REVIEW_FIELDS: &[&str] = &[
    "unit",
    "kind",
    "status",
    "verdict",
    "closed_at",
    "carried_from",
];
const INDICATOR_RUN_FIELDS: &[&str] = &[
    "unit",
    "role",
    "runtime",
    "model",
    "served_by",
    "days",
    "started_at",
    "input_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "output_tokens",
];

/// Paged `ont search` with `select` projection that also records the first envelope's `now` (`R70`).
fn search_selected_seen(
    s: &mut impl System,
    store: Option<&str>,
    kind: &str,
    all: Vec<Value>,
    select: &[&str],
    seen: &mut Seen,
) -> Result<Vec<Found>, Failure> {
    let mut limit = store::BULK_PAGE;
    let mut q =
        json!({"object_type": kind, "where": {"all": all}, "select": select, "limit": limit});
    let mut found = vec![];
    loop {
        q["limit"] = json!(limit);
        let v = match store::call(s, store, &["search"], &q) {
            Err(f) if store::halves(&f, false) && limit > 1 => {
                limit = (limit / 2).max(1);
                continue;
            }
            other => other?,
        };
        if seen.now.is_none() {
            (seen.now, seen.schema) = (v["now"].as_u64(), v["schema"]["work"]["version"].as_u64());
        }
        let r = &v["result"];
        if r["basis"]["qualified"] != true {
            return Err(crate::host::fail(
                "store_answer_unqualified",
                kind,
                r["basis"].clone(),
            ));
        }
        for o in r["objects"]
            .as_array()
            .ok_or_else(|| error("store_answer_unreadable", kind))?
        {
            let key = o["id"]["native_key"].as_str();
            let fields = o["head"]["fields"].as_object();
            let (Some(key), Some(fields)) = (key, fields) else {
                return Err(error("store_answer_unreadable", kind));
            };
            found.push((key.to_owned(), store::values(fields)));
        }
        match &r["continuation"] {
            Value::Null => return Ok(found),
            c if c == &q["continuation"] => return Err(error("store_answer_unreadable", kind)),
            c => q["continuation"] = c.clone(),
        }
    }
}

type IndicatorFetch = ([store::Logged; 3], Vec<Found>, Vec<Found>);

/// Fetches the three action logs (`limit=100`, R38) and projected `review`/`run` bulk searches.
/// Runs concurrently via `std::thread::scope` strictly when `parallel` is true (`Host`),
/// joining every thread before returning any error in deterministic order (`R70`).
fn fetch_indicator_data<S: System, F: Fn() -> S + Sync>(
    s: &mut impl System,
    parallel: bool,
    make_sys: F,
    store: Option<&str>,
) -> Result<IndicatorFetch, Failure> {
    if parallel {
        let (r_start, r_merge, r_stop, r_revs, r_runs) = std::thread::scope(|scope| {
            let h_merge = scope.spawn(|| {
                let mut sys = make_sys();
                at(store::logged(&mut sys, store, "merge_unit"), "log")
            });
            let h_stop = scope.spawn(|| {
                let mut sys = make_sys();
                at(store::logged(&mut sys, store, "stop_unit"), "log")
            });
            let h_revs = scope.spawn(|| {
                let mut sys = make_sys();
                at(
                    store::search_selected(
                        &mut sys,
                        store,
                        "review",
                        vec![eq("kind", "packet"), eq("status", "closed")],
                        INDICATOR_REVIEW_FIELDS,
                        store::BULK_PAGE,
                    ),
                    "reviews",
                )
            });
            let h_runs = scope.spawn(|| {
                let mut sys = make_sys();
                at(
                    store::search_selected(
                        &mut sys,
                        store,
                        "run",
                        vec![any("status", &["running", "closed"])],
                        INDICATOR_RUN_FIELDS,
                        store::BULK_PAGE,
                    ),
                    "runs",
                )
            });
            let r_start = at(store::logged(s, store, "start_unit"), "log");
            let r_merge = h_merge
                .join()
                .unwrap_or_else(|_| Err(error("process_failed", "log")));
            let r_stop = h_stop
                .join()
                .unwrap_or_else(|_| Err(error("process_failed", "log")));
            let r_revs = h_revs
                .join()
                .unwrap_or_else(|_| Err(error("process_failed", "reviews")));
            let r_runs = h_runs
                .join()
                .unwrap_or_else(|_| Err(error("process_failed", "runs")));
            (r_start, r_merge, r_stop, r_revs, r_runs)
        });
        Ok(([r_start?, r_merge?, r_stop?], r_revs?, r_runs?))
    } else {
        let start = at(store::logged(s, store, "start_unit"), "log")?;
        let merge = at(store::logged(s, store, "merge_unit"), "log")?;
        let stop = at(store::logged(s, store, "stop_unit"), "log")?;
        let revs = at(
            store::search_selected(
                s,
                store,
                "review",
                vec![eq("kind", "packet"), eq("status", "closed")],
                INDICATOR_REVIEW_FIELDS,
                store::BULK_PAGE,
            ),
            "reviews",
        )?;
        let runs = at(
            store::search_selected(
                s,
                store,
                "run",
                vec![any("status", &["running", "closed"])],
                INDICATOR_RUN_FIELDS,
                store::BULK_PAGE,
            ),
            "runs",
        )?;
        Ok(([start, merge, stop], revs, runs))
    }
}

/// `ap status --indicators`: one row for each merged unit (of the intent when one is named), from the log
/// of `start_unit`, `merge_unit` and `stop_unit`, and projected bulk reads of packet reviews and runs; it writes nothing.
fn indicators(
    s: &mut impl System,
    store: Option<&str>,
    intent: Option<&str>,
) -> Result<Value, Failure> {
    let mut seen = Seen::default();
    if let Some(i) = intent {
        match at(store::head_now(s, store, "intent", i), "intent")? {
            Some((_, _, now)) => seen.now = now,
            None => return Err(error("unknown_intent", "intent")),
        }
    }
    let merged = vec![eq("state", "merged")];
    let mut units = at(
        search_selected_seen(s, store, "unit", merged, INDICATOR_UNIT_FIELDS, &mut seen),
        "units",
    )?;
    let now = seen
        .now
        .ok_or_else(|| error("store_answer_unreadable", "now"))?;
    units.retain(|(_, u)| intent.is_none_or(|i| u["intent"]["native_key"] == i));
    units.sort_by_key(|(k, _)| k.clone());
    let mut logs = [
        store::Logged::default(),
        store::Logged::default(),
        store::Logged::default(),
    ];
    let mut reviews_by_unit: BTreeMap<String, Vec<Found>> = BTreeMap::new();
    let mut runs_by_unit: BTreeMap<String, Vec<Found>> = BTreeMap::new();
    if !units.is_empty() {
        let (fetched_logs, all_reviews, all_runs) =
            fetch_indicator_data(s, s.parallel_quota_probes(), || Host, store)?;
        logs = fetched_logs;
        let wanted: BTreeSet<&str> = units.iter().map(|(k, _)| k.as_str()).collect();
        for review in all_reviews {
            if let Some(uk) = review.1["unit"]["native_key"].as_str()
                && wanted.contains(uk)
            {
                reviews_by_unit
                    .entry(uk.to_owned())
                    .or_default()
                    .push(review);
            }
        }
        for run in all_runs {
            if let Some(uk) = run.1["unit"]["native_key"].as_str()
                && wanted.contains(uk)
            {
                runs_by_unit.entry(uk.to_owned()).or_default().push(run);
            }
        }
    }
    let [began, merged_log, stopped] = &logs;
    let indexed = IndexedLogs {
        began: (index_log(began), began.withheld),
        merged: (index_log(merged_log), merged_log.withheld),
        stopped: (index_log(stopped), stopped.withheld),
    };
    let empty: [Found; 0] = [];
    let mut rows = Vec::with_capacity(units.len());
    for unit in &units {
        let revs = reviews_by_unit
            .get(&unit.0)
            .map_or(&empty[..], Vec::as_slice);
        let runs = runs_by_unit.get(&unit.0).map_or(&empty[..], Vec::as_slice);
        rows.push(indicator(unit, revs, runs, &indexed));
    }
    let summary = summarize(&rows.iter().collect::<Vec<_>>());
    Ok(json!({"at": utc(now), "units": rows, "summary": summary}))
}
/// The summary of rows of the indicators (R40): their count, the medians and the first-accept share.
fn summarize(rows: &[&Value]) -> Value {
    let numbers = |m: &str| {
        rows.iter()
            .filter_map(|r| r[m].as_u64())
            .collect::<Vec<_>>()
    };
    let verdicts: Vec<&Value> = rows
        .iter()
        .map(|r| &r["first_verdict"])
        .filter(|v| v.is_string())
        .collect();
    let share = (!verdicts.is_empty()).then(|| {
        let accepted = verdicts.iter().filter(|v| **v == "accept").count();
        (accepted as f64 / verdicts.len() as f64 * 1000.0).round() / 1000.0
    });
    // The scopes of the rows whose stops were read (R40): a null list is no unit of the measure.
    let scoped: Vec<&Vec<Value>> = rows
        .iter()
        .filter_map(|r| r["stop_scopes"].as_array())
        .collect();
    let scopes = || scoped.iter().copied().flatten();
    let outside = scopes().filter(|s| s.is_string() && **s != "diff").count();
    let outside = (!scoped.is_empty())
        .then(|| (outside as f64 / scoped.len() as f64 * 1000.0).round() / 1000.0);
    json!({"count": rows.len(), "median_minutes": median(numbers("minutes")),
        "median_rounds": median(numbers("rounds")), "median_repairs": median(numbers("repairs")),
        "first_accept_share": share, "stops_outside_diff_per_unit": outside,
        "page_stops": scopes().filter(|s| *s == "page").count(),
        "unscoped": scopes().filter(|s| s.is_null()).count()})
}

/// `urgent` findings and merges of the intent.
#[derive(Clone)]
struct Reading {
    at: u64,
    units: Vec<Found>,
    /// The open findings of any intent whose severity is not `info`.
    findings: BTreeSet<String>,
    /// Those of them a new key of which wakes the wait (R28): `urgent`, or `act` about the intent or the host.
    wakes: BTreeSet<String>,
    merges: Vec<Found>,
}
fn reading(s: &mut impl System, store: Option<&str>, intent: &str) -> Result<Reading, Failure> {
    let Some((_, _, now)) = at(store::head_now(s, store, "intent", intent), "intent")? else {
        return Err(error("unknown_intent", "intent"));
    };
    let at = now.ok_or_else(|| error("store_answer_unreadable", "now"))?;
    let mut units = all_units(s, store)?;
    units.retain(|(_, u)| u["intent"]["native_key"] == intent);
    units.sort_by_key(|(k, _)| k.clone());
    let unit_keys: BTreeSet<&str> = units.iter().map(|(k, _)| k.as_str()).collect();
    let severe = |f: &Found| f.1["state"] == "open" && f.1["severity"] != "info";
    let (mut findings, mut wakes) = (BTreeSet::new(), BTreeSet::new());
    for (k, f) in open_findings(s, store)?.into_iter().filter(severe) {
        if wakes_wait(&f, intent, |u| unit_keys.contains(u)) {
            wakes.insert(k.clone());
        }
        findings.insert(k);
    }
    let mut merges = all_merges(s, store)?;
    merges.retain(|(_, m)| {
        m["intent"]["native_key"] == intent
            || (m["intent"].is_null()
                && m["unit"]["native_key"]
                    .as_str()
                    .is_some_and(|uk| unit_keys.contains(uk)))
    });
    merges.sort_by_key(|(k, _)| k.clone());
    Ok(Reading {
        at,
        units,
        findings,
        wakes,
        merges,
    })
}
fn answer(reason: &str, unit: Option<&String>, finding: Option<&String>, at: u64) -> Value {
    json!({"reason": reason, "unit": unit, "finding": finding, "at": utc(at)})
}
fn seq_answer(seq_from: u64, seq_to: u64, at: u64) -> Value {
    json!({
        "reason": "seq_advanced",
        "unit": Value::Null,
        "finding": Value::Null,
        "seq_from": seq_from,
        "seq_to": seq_to,
        "at": utc(at),
    })
}
fn merge_answer(reason: &str, unit: Value, merge: &str, outcome: &Value, at: u64) -> Value {
    json!({
        "reason": reason,
        "unit": unit,
        "finding": Value::Null,
        "merge": merge,
        "outcome": outcome,
        "at": utc(at),
    })
}
/// The first reason that holds at `r` (the order of the specification) against the first reading `b`.
fn reason(r: &Reading, b: &Reading) -> Option<Value> {
    let was = |k: &String, state: &str, m: &str| {
        (b.units.iter().find(|u| u.0 == *k && u.1["state"] == state)).map(|u| u.1[m].clone())
    };
    let was_merge = |k: &str| b.merges.iter().find(|m| m.0 == k).map(|m| &m.1);
    let waits = |f: &Value| {
        ["contract", "effect"].iter().any(|c| f["class"] == *c) && f["approved_head"] != f["head"]
    };
    let unit = |state: &str, new: &dyn Fn(&Found) -> bool| {
        (r.units.iter().find(|u| u.1["state"] == state && new(u))).map(|u| &u.0)
    };
    let merge = |new: &dyn Fn(&Found) -> bool| r.merges.iter().find(|m| new(m));
    let say =
        |why, unit: Option<&String>, finding: Option<&String>| answer(why, unit, finding, r.at);
    let say_merge =
        |why, (k, f): &Found| merge_answer(why, key_of(&f["unit"]), k, &f["outcome"], r.at);
    let ended = |u: &Found| {
        ["merged", "done", "dropped"]
            .iter()
            .any(|e| u.1["state"] == *e)
    };
    let merge_pending = |m: &Found| {
        matches!(m.1["status"].as_str(), Some("queued" | "started"))
            || (m.1["status"] == "closed"
                && m.1["outcome"] == "landed"
                && m.1["installed_at"].is_null())
    };
    [
        unit("accepted", &|(k, f)| {
            waits(f) && was(k, "accepted", "head").as_ref() != Some(&f["head"])
        })
        .map(|k| say("unit_accepted", Some(k), None)),
        unit("stopped", &|(k, f)| {
            was(k, "stopped", "ended_at").as_ref() != Some(&f["ended_at"])
        })
        .map(|k| say("unit_stopped", Some(k), None)),
        (r.wakes.difference(&b.findings).next()).map(|f| say("finding", None, Some(f))),
        merge(&|(k, f)| {
            f["status"] == "closed"
                && !f["installed_at"].is_null()
                && was_merge(k)
                    .and_then(|bm| (!bm["installed_at"].is_null()).then_some(&bm["installed_at"]))
                    != Some(&f["installed_at"])
        })
        .map(|m| say_merge("merge_installed", m)),
        merge(&|(k, f)| {
            f["status"] == "closed"
                && was_merge(k)
                    .filter(|bm| bm["status"] == "closed")
                    .map(|bm| &bm["closed_at"])
                    != Some(&f["closed_at"])
        })
        .map(|m| say_merge("merge_closed", m)),
        (r.units.iter().all(ended) && !r.merges.iter().any(merge_pending))
            .then(|| say("all_ended", None, None)),
    ]
    .into_iter()
    .flatten()
    .next()
}
/// `ap status --wait`: without `--since-seq`, reads every 30 seconds until a reason holds or the
/// timeout passes. With `--since-seq <seq>` (`MF-05`), polls every 5 seconds: verifies the intent
/// exists (`unknown_intent` exit 2) and checks `head_seq` before the first pause (`reason:
/// "seq_advanced"`, `seq_from`, `seq_to` when `head_seq > since_seq`), falls back to `reading()`
/// when `head_seq` is `null`, and keeps the 3-error stop.
fn wait(
    s: &mut impl System,
    store: Option<&str>,
    intent: &str,
    timeout: u64,
    since_seq: Option<u64>,
) -> Result<Value, Failure> {
    let Some(seq_from) = since_seq else {
        let began = s.now();
        let (mut first, mut failed, mut last_at, mut last) = (None, 0, None, None);
        loop {
            match reading(s, store, intent) {
                Err(f) if f.code == "unknown_intent" || failed == 2 => return Err(f),
                Err(f) => (failed, last) = (failed + 1, Some(f)),
                Ok(r) => {
                    failed = 0;
                    last_at = Some(r.at);
                    let b = first.get_or_insert_with(|| r.clone());
                    if let Some(v) = reason(&r, b) {
                        return Ok(v);
                    }
                }
            }
            if s.now().duration_since(began) >= Duration::from_secs(timeout) {
                let last = || last.unwrap_or_else(|| error("store_answer_unreadable", "now"));
                return last_at
                    .map(|at| answer("timeout", None, None, at))
                    .ok_or_else(last);
            }
            s.pause(Duration::from_secs(30));
        }
    };

    const POLL_SECS: u64 = 5;
    let began = s.now();
    let (mut first, mut failed, mut last_at, mut last) = (None, 0u8, None, None);
    let mut head_seq_supported = true;

    loop {
        let mut tick_err: Option<Failure> = None;

        if head_seq_supported {
            if first.is_none() {
                match at(store::head_now(s, store, "intent", intent), "intent") {
                    Ok(None) => return Err(error("unknown_intent", "intent")),
                    Err(f) => tick_err = Some(f),
                    Ok(Some((_, _, None))) => {
                        tick_err = Some(error("store_answer_unreadable", "now"));
                    }
                    Ok(Some((_, _, Some(intent_at)))) => match store::log_head_seq(s, store) {
                        Err(f) => tick_err = Some(f),
                        Ok((Some(seq_to), log_at)) => {
                            let at_ts = log_at.unwrap_or(intent_at);
                            last_at = Some(at_ts);
                            if seq_to > seq_from {
                                return Ok(seq_answer(seq_from, seq_to, at_ts));
                            }
                            match reading(s, store, intent) {
                                Err(f) if f.code == "unknown_intent" => return Err(f),
                                Err(f) => tick_err = Some(f),
                                Ok(r) => {
                                    failed = 0;
                                    last_at = Some(r.at);
                                    let b = first.get_or_insert_with(|| r.clone());
                                    if let Some(v) = reason(&r, b) {
                                        return Ok(v);
                                    }
                                }
                            }
                        }
                        Ok((None, _)) => {
                            head_seq_supported = false;
                        }
                    },
                }
            } else {
                match store::log_head_seq(s, store) {
                    Err(f) => tick_err = Some(f),
                    Ok((Some(seq_to), log_at)) => {
                        if let Some(at_ts) = log_at {
                            last_at = Some(at_ts);
                        }
                        if seq_to > seq_from {
                            let at_ts = log_at
                                .or(last_at)
                                .ok_or_else(|| error("store_answer_unreadable", "now"))?;
                            return Ok(seq_answer(seq_from, seq_to, at_ts));
                        }
                        failed = 0;
                    }
                    Ok((None, _)) => {
                        head_seq_supported = false;
                    }
                }
            }
        }

        if !head_seq_supported && tick_err.is_none() {
            match reading(s, store, intent) {
                Err(f) if f.code == "unknown_intent" => return Err(f),
                Err(f) => tick_err = Some(f),
                Ok(r) => {
                    failed = 0;
                    last_at = Some(r.at);
                    let b = first.get_or_insert_with(|| r.clone());
                    if let Some(v) = reason(&r, b) {
                        return Ok(v);
                    }
                }
            }
        }

        if let Some(f) = tick_err {
            if f.code == "unknown_intent" || failed == 2 {
                return Err(f);
            }
            failed += 1;
            last = Some(f);
        }

        if s.now().duration_since(began) >= Duration::from_secs(timeout) {
            let last = || last.unwrap_or_else(|| error("store_answer_unreadable", "now"));
            return last_at
                .map(|at| answer("timeout", None, None, at))
                .ok_or_else(last);
        }
        s.pause(Duration::from_secs(POLL_SECS));
    }
}

/// The newest merge of the pull request (by `queued_at`, then key) and the store's clock. With no
/// repository named, merges of two repositories under one number are `ambiguous_repository`.
fn newest_merge(
    s: &mut impl System,
    store: Option<&str>,
    pull_request: u64,
    repository: Option<&str>,
) -> Result<(u64, Found), Failure> {
    let mut seen = Seen::default();
    let same = vec![json!({"eq": ["pull_request", pull_request]})];
    let mut merges = at(
        store::search_limit(s, store, "merge", same, store::STATUS_PAGE, &mut seen),
        "merges",
    )?;
    if let Some(named) = repository {
        merges.retain(|(_, m)| {
            let full = text(&m["repository"]);
            full == named || full.rsplit('/').next() == Some(named)
        });
    }
    let repositories: BTreeSet<&str> = merges.iter().map(|m| text(&m.1["repository"])).collect();
    if repositories.len() > 1 {
        return Err(fail(
            "ambiguous_repository",
            "repo",
            json!({"repositories": repositories}),
        ));
    }
    merges.sort_by_key(|(k, m)| (text(&m["queued_at"]).to_owned(), k.clone()));
    let now = seen
        .now
        .ok_or_else(|| error("store_answer_unreadable", "now"))?;
    let newest = merges.pop();
    Ok((
        now,
        newest.ok_or_else(|| error("unknown_pull_request", "pr"))?,
    ))
}
/// Why a wait on a pull request ends at this merge, if it does: a merge closed without landing is
/// `refused`; a landed one is `installed` once it says when, else `landed` unless the wait is for the install.
fn ends(m: &Value, installed: bool) -> Option<&'static str> {
    match (m["status"].as_str(), m["outcome"].as_str()) {
        (Some("closed"), Some("landed")) if !m["installed_at"].is_null() => Some("installed"),
        (Some("closed"), Some("landed")) => (!installed).then_some("landed"),
        (Some("closed"), _) => Some("refused"),
        _ => None,
    }
}
fn pr_answer(reason: &str, (key, m): &Found, now: u64) -> Value {
    json!({"reason": reason, "repository": m["repository"], "pull_request": m["pull_request"],
        "merge": key, "status": m["status"], "outcome": m["outcome"],
        "detail": m["detail"].as_str().map(|d| cut(d, 200).0), "check": m["check_conclusion"],
        "merged_commit": m["merged_commit"], "closed_at": m["closed_at"],
        "installed_at": m["installed_at"], "at": utc(now)})
}
/// `ap status --wait --pr <n>`: answers at once when the newest merge already ended, else reads it every
/// 15 seconds until it does or the timeout passes. The third failed reading in a row ends the wait.
fn wait_pr(
    s: &mut impl System,
    store: Option<&str>,
    pull_request: u64,
    repository: Option<&str>,
    installed: bool,
    timeout: u64,
) -> Result<Value, Failure> {
    let began = s.now();
    let (mut failed, mut seen, mut last) = (0, None, None);
    loop {
        match newest_merge(s, store, pull_request, repository) {
            Err(f)
                if matches!(f.code, "unknown_pull_request" | "ambiguous_repository")
                    || failed == 2 =>
            {
                return Err(f);
            }
            Err(f) => (failed, last) = (failed + 1, Some(f)),
            Ok((now, merge)) => {
                failed = 0;
                if let Some(reason) = ends(&merge.1, installed) {
                    return Ok(pr_answer(reason, &merge, now));
                }
                seen = Some(pr_answer("timeout", &merge, now));
            }
        }
        if s.now().duration_since(began) >= Duration::from_secs(timeout) {
            let last = || last.unwrap_or_else(|| error("store_answer_unreadable", "now"));
            return seen.ok_or_else(last);
        }
        s.pause(Duration::from_secs(15));
    }
}

/// A stored value on one line: line breaks and other control characters are spaces.
pub(crate) fn one(t: &str) -> String {
    t.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
fn count(v: &Value) -> usize {
    v.as_array().map_or(0, Vec::len)
}
fn section(out: &mut Vec<String>, heading: &str, entries: Vec<String>) {
    out.push(heading.to_owned());
    if entries.is_empty() {
        out.push("none".to_owned());
    }
    let more = entries.len().saturating_sub(ENTRIES);
    out.extend(entries.into_iter().take(ENTRIES));
    if more > 0 {
        out.push(format!("(+{more} more)"));
    }
}
fn overview_text(v: &Value) -> String {
    let g = |x: &Value, k: &str| one(x[k].as_str().unwrap_or("-"));
    let each = |k: &str, f: &dyn Fn(&Value) -> String| -> Vec<String> {
        v[k].as_array().into_iter().flatten().map(f).collect()
    };
    let mut out = vec![format!("status {} schema work@{}", g(v, "at"), v["schema"])];
    section(
        &mut out,
        "NEEDS THE LEAD",
        each("needs_lead", &|n| {
            format!("{} {}: {}", g(n, "kind"), g(n, "key"), g(n, "why"))
        }),
    );
    section(
        &mut out,
        "INTENTS",
        each("intents", &|i| {
            let by = match (i["status"].as_str(), i["confirmed"] == "by delegation") {
                (_, true) => " (by delegation)",
                (Some("assumed"), _) => " (assumed)",
                _ => "",
            };
            let c = |k: &str| i["criteria"][k].to_string();
            let units: Vec<String> = i["units"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, n)| format!("{k}={n}"))
                .collect();
            format!(
                "{} {}{by} criteria {}/{}/{} units {}",
                g(i, "intent"),
                g(i, "status"),
                c("pass"),
                c("fail"),
                c("open"),
                if units.is_empty() {
                    "none".into()
                } else {
                    units.join(" ")
                }
            )
        }),
    );
    section(
        &mut out,
        "UNITS",
        each("units", &|u| {
            let at = match u["pull_request"].as_u64() {
                Some(n) => format!("{}#{n}", g(u, "repository")),
                None => g(u, "repository"),
            };
            let more = match (
                u["state"].as_str(),
                u["waits_on"].as_str(),
                u["stop_cause"].as_str(),
            ) {
                (Some("ready"), Some(w), _) => format!(" waits on {}", one(w)),
                (Some("stopped"), _, Some(c)) => format!(" stopped: {}", one(c)),
                _ => String::new(),
            };
            format!(
                "{} {} {}{} {at}{more}",
                g(u, "unit"),
                g(u, "state"),
                g(u, "class"),
                wave(&u["wave"])
            )
        }),
    );
    section(
        &mut out,
        "RUNNING",
        each("runs", &|r| {
            let on = r["unit"].as_str().or(r["intent"].as_str()).unwrap_or("-");
            format!(
                "{} {} {} since {} ({})",
                g(r, "role"),
                g(r, "model"),
                one(on),
                g(r, "started_at"),
                g(r, "run")
            )
        }),
    );
    section(
        &mut out,
        "FINDINGS",
        each("findings", &|f| {
            format!(
                "{} {} {} {}: {}",
                g(f, "severity"),
                g(f, "kind"),
                g(f, "state"),
                g(f, "finding"),
                g(f, "summary")
            )
        }),
    );
    let parked_rows: Vec<String> = v["parked_findings"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| {
            let (sev, kind, key) = (g(f, "severity"), g(f, "kind"), g(f, "finding"));
            let (ik, st, sum) = (g(f, "intent"), g(f, "intent_status"), g(f, "summary"));
            format!("{sev} {kind} {key} ({ik} {st}): {sum}")
        })
        .collect();
    section(&mut out, "PARKED FINDINGS", parked_rows);
    let excluded = v["parked_findings"]["excluded"].as_u64().unwrap_or(0);
    if excluded > 0 {
        out.push(format!("{excluded} lessons/academy/phone counted apart"));
    }
    section(
        &mut out,
        "HOLDS",
        each("holds", &|h| {
            let subject = match (h["subject"]["type"].as_str(), h["subject"]["key"].as_str()) {
                (Some(t), Some(k)) => format!(" {t} {}", one(k)),
                _ => String::new(),
            };
            format!("{} until {}{}", g(h, "effect"), g(h, "until"), subject)
        }),
    );
    let n = v["requests_unrouted"]["count"].as_u64().unwrap_or(0) as usize;
    out.push("REQUESTS NOT ROUTED".into());
    out.push(if n == 0 {
        "none".into()
    } else {
        format!("{n} unrouted, the oldest first")
    });
    for r in v["requests_unrouted"]["oldest"]
        .as_array()
        .into_iter()
        .flatten()
        .take(OLDEST)
    {
        out.push(format!(
            "{} {} {} {}",
            g(r, "said_at"),
            g(r, "kind"),
            g(r, "topic"),
            g(r, "request")
        ));
    }
    if n > OLDEST {
        out.push(format!("(+{} more)", n - OLDEST));
    }
    out.push("DELIVERY".into());
    out.push(match v["delivery"].is_object() {
        true => format!(
            "{} {} tip {} target {}",
            g(&v["delivery"], "at"),
            g(&v["delivery"], "end"),
            g(&v["delivery"], "tip"),
            g(&v["delivery"], "target")
        ),
        false => "unreadable".into(),
    });
    out.join("\n") + "\n"
}
/// A stored text for the block form: a control character but the line break is `?`.
fn block(t: &str) -> String {
    t.chars()
        .map(|c| if c.is_control() && c != '\n' { '?' } else { c })
        .collect()
}
/// Every member as a labelled line; a text with a line break is its label and its lines after two spaces.
fn labelled(v: &Value, depth: usize, out: &mut String) {
    let pad = "  ".repeat(depth);
    let scalar = |x: &Value| match x {
        Value::Null => Some("-".to_owned()),
        Value::String(t) if !t.contains('\n') => Some(block(t)),
        Value::Object(o) if o.contains_key("object_type") && o.contains_key("native_key") => {
            Some(format!(
                "{} {}",
                text(&x["object_type"]),
                block(text(&x["native_key"]))
            ))
        }
        Value::String(_) | Value::Array(_) | Value::Object(_) => None,
        other => Some(other.to_string()),
    };
    let members: Vec<(String, &Value)> = match v {
        Value::Object(o) => o.iter().map(|(k, x)| (k.clone(), x)).collect(),
        _ => v
            .as_array()
            .into_iter()
            .flatten()
            .map(|x| ("-".to_owned(), x))
            .collect(),
    };
    for (k, x) in members {
        let label = if v.is_array() {
            "-".to_owned()
        } else {
            format!("{k}:")
        };
        match (scalar(x), x) {
            (Some(t), _) => out.push_str(&format!("{pad}{label} {t}\n")),
            (None, Value::String(t)) => {
                out.push_str(&format!("{pad}{label}\n"));
                t.split('\n')
                    .for_each(|l| out.push_str(&format!("{pad}  {}\n", block(l))));
            }
            (None, x) if count(x) == 0 && x.is_array() => {
                out.push_str(&format!("{pad}{label} none\n"))
            }
            (None, x) => {
                out.push_str(&format!("{pad}{label}\n"));
                labelled(x, depth + 1, out);
            }
        }
    }
}
/// A value on one line: a null is `-`, a string with its control characters as spaces, anything else as its
/// JSON writes it.
fn cell(x: &Value) -> String {
    match x {
        Value::Null => "-".to_owned(),
        Value::String(t) => one(t),
        other => other.to_string(),
    }
}
/// The summary of R41 from `median minutes` to the end, a null member `-`.
fn median_tail(m: &Value) -> String {
    format!(
        "median minutes {} rounds {} repairs {} first accepted {}",
        cell(&m["median_minutes"]),
        cell(&m["median_rounds"]),
        cell(&m["median_repairs"]),
        cell(&m["first_accept_share"]),
    )
}
/// One line a row of the indicators and a last line of the summary, a null member `-`.
fn indicators_text(v: &Value) -> String {
    let g = cell;
    let mut out = String::new();
    for r in v["units"].as_array().into_iter().flatten() {
        let who = &r["implementer"];
        let who = match who.is_object() {
            true => ["runtime", "model", "effort"].map(|m| g(&who[m])).join("/"),
            false => "-".to_owned(),
        };
        let stops = match r["stops"].as_array() {
            Some(s) if s.is_empty() => "none".to_owned(),
            Some(s) => (s.iter().enumerate())
                .map(|(i, cause)| match &r["stop_scopes"][i] {
                    Value::Null => g(cause),
                    scope => format!("{}:{}", g(cause), g(scope)),
                })
                .collect::<Vec<_>>()
                .join(","),
            None => "-".to_owned(),
        };
        let tokens: Vec<String> = (r["tokens"].as_object().into_iter().flatten())
            .map(|(role, t)| {
                let n = ["input", "cache_read", "cache_write", "output"].map(|m| g(&t[m]));
                format!("{}:{}", one(role), n.join("/"))
            })
            .collect();
        let tokens = if tokens.is_empty() {
            "-".to_owned()
        } else {
            tokens.join(",")
        };
        let cut = if r["log_cut"] == true { " log_cut" } else { "" };
        out += &format!(
            "{} {} {} {who} {} {} {} {} {} {} {stops} {tokens}{cut}\n",
            g(&r["unit"]),
            g(&r["intent"]),
            g(&r["class"]),
            g(&r["started_at"]),
            g(&r["merged_at"]),
            g(&r["minutes"]),
            g(&r["rounds"]),
            g(&r["repairs"]),
            g(&r["first_verdict"]),
        );
    }
    let m = &v["summary"];
    out + &format!(
        "summary {} units {} outside_diff={} page_stops={} unscoped={}\n",
        g(&m["count"]),
        median_tail(m),
        g(&m["stops_outside_diff_per_unit"]),
        g(&m["page_stops"]),
        g(&m["unscoped"]),
    )
}
/// Compact deterministic plain-text pre-turn context packet for `--sql-brief --text` (R58).
fn sql_brief_text(v: &Value) -> String {
    let intents = v["intents"].as_array().map_or(&[][..], Vec::as_slice);
    let intents_total = v["intents_total"]
        .as_u64()
        .map_or(intents.len(), |n| n as usize);
    let routes = v["routes"].as_array().map_or(&[][..], Vec::as_slice);
    let routes_total = v["routes_total"]
        .as_u64()
        .map_or(routes.len(), |n| n as usize);
    let overlaps = v["write_set_overlaps"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let next_rows = v["next_units"].as_array().map(Vec::as_slice);
    let next_label = match next_rows {
        Some(rows) => rows.len().to_string(),
        None => "unreadable".to_owned(),
    };
    let service_rows = v["services"].as_array().map(Vec::as_slice);
    let services_total = v["services_total"].as_u64();
    let services_unhealthy = v["services_unhealthy"]
        .as_u64()
        .or_else(|| service_rows.map(|rows| rows.len() as u64));
    let services_label = match (service_rows, services_total, services_unhealthy) {
        (Some(_), Some(total), Some(bad)) => format!("{bad}/{total}"),
        (Some(rows), None, Some(bad)) => format!("{bad}/{}", rows.len()),
        _ => "unreadable".to_owned(),
    };
    let top_pool = if v["top_pool"].is_object() {
        format!(
            "{} ({}, {}%)",
            one(text(&v["top_pool"]["pool_key"])),
            one(text(&v["top_pool"]["recommended_tier"])),
            cell(&v["top_pool"]["remaining_pct"])
        )
    } else {
        "none".to_owned()
    };
    let mut lines = Vec::new();
    lines.push(format!(
        "sql-brief intents={} active_holds={} open_findings={} top_pool={top_pool} overlaps={} next={next_label} services={services_label}",
        intents.len(),
        cell(&v["active_holds"]),
        cell(&v["open_findings"]),
        overlaps.len(),
    ));
    if let Some(rows) = service_rows {
        let shown = &rows[..rows.len().min(SERVICE_LIMIT)];
        for svc in shown {
            let outcome = match svc["last_outcome"].as_str() {
                Some(s) if !s.is_empty() => one(s),
                _ => "unknown".to_owned(),
            };
            let silent = if svc["silent"].as_bool() == Some(true) {
                " silent"
            } else {
                ""
            };
            let reasons = match svc["failed_reasons"].as_str() {
                Some(s) if !s.is_empty() => format!(" reasons={}", one(s)),
                _ => String::new(),
            };
            let repeated = match svc["repeated_failed_reasons"].as_str() {
                Some(s) if !s.is_empty() => format!(" repeated={}", one(s)),
                _ => String::new(),
            };
            let last_ended = match svc["last_ended_at"].as_str() {
                Some(s) if !s.is_empty() => format!(" ended={}", one(s)),
                _ => String::new(),
            };
            lines.push(format!(
                "service {} {outcome}{silent}{reasons}{repeated}{last_ended}",
                one(text(&svc["service"])),
            ));
        }
        let unhealthy_total = services_unhealthy.unwrap_or(rows.len() as u64) as usize;
        if unhealthy_total > shown.len() {
            lines.push(format!(
                "services (+{} more)",
                unhealthy_total - shown.len()
            ));
        }
    }
    let shown_intents = &intents[..intents.len().min(INTENT_LIMIT)];
    for row in shown_intents {
        lines.push(format!(
            "intent {} [{}] merged={} draft={} owing_use={}: {}",
            one(text(&row["intent_key"])),
            one(text(&row["status"])),
            cell(&row["units_merged"]),
            cell(&row["units_draft"]),
            cell(&row["units_owing_use"]),
            one(text(&row["outcome"])),
        ));
    }
    if intents_total > shown_intents.len() {
        lines.push(format!(
            "intents (+{} more)",
            intents_total - shown_intents.len()
        ));
    }
    let shown_routes = &routes[..routes.len().min(ROUTE_LIMIT)];
    for route in shown_routes {
        lines.push(format!(
            "route {} rank={} tier={} pct={} reason={}",
            one(text(&route["pool_key"])),
            cell(&route["tier_rank"]),
            one(text(&route["recommended_tier"])),
            cell(&route["remaining_pct"]),
            one(text(&route["route_reason"])),
        ));
    }
    if routes_total > shown_routes.len() {
        lines.push(format!(
            "routes (+{} more)",
            routes_total - shown_routes.len()
        ));
    }
    let mut hints = Vec::new();
    if let Some(rows) = next_rows
        && !rows.is_empty()
    {
        let waiting = rows
            .iter()
            .filter(|r| r["decision"].as_str() == Some("wait"))
            .count();
        let start_now = rows
            .iter()
            .filter(|r| r["decision"].as_str() == Some("start_now"))
            .count();
        hints.push(format!("wait: {waiting} waiting, {start_now} start_now"));
    }
    let owing_use: u64 = intents
        .iter()
        .map(|r| r["units_owing_use"].as_u64().unwrap_or(0))
        .sum();
    if owing_use > 0 {
        hints.push(format!("owed: {owing_use} units_owing_use"));
    }
    if !hints.is_empty() {
        lines.push(hints.join("; "));
    }
    let next_needed = next_rows.map_or(1, |rows| rows.len());
    let remaining = TEXT_MAX_LINES.saturating_sub(lines.len());
    let overlap_budget = if overlaps.len() + next_needed <= remaining {
        overlaps.len()
    } else {
        remaining.saturating_sub(next_needed.min(remaining / 2))
    };
    let overlap_show = if overlaps.len() > overlap_budget {
        overlap_budget.saturating_sub(1)
    } else {
        overlaps.len()
    };
    for overlap in &overlaps[..overlap_show] {
        let state = |key: &str| match overlap[key].as_str() {
            Some(s) if !s.is_empty() => format!(" ({})", one(s)),
            _ => String::new(),
        };
        lines.push(format!(
            "overlap {} [{}]{} <-> {} [{}]{}: {}",
            one(text(&overlap["unit"])),
            one(text(&overlap["intent"])),
            state("state"),
            one(text(&overlap["other_unit"])),
            one(text(&overlap["other_intent"])),
            state("other_state"),
            one(text(&overlap["pattern"])),
        ));
    }
    if overlaps.len() > overlap_show {
        lines.push(format!(
            "overlaps (+{} more)",
            overlaps.len() - overlap_show
        ));
    }
    let next_budget = TEXT_MAX_LINES.saturating_sub(lines.len());
    match next_rows {
        None => lines.push("next unreadable".to_owned()),
        Some(rows) => {
            let next_show = if rows.len() > next_budget {
                next_budget.saturating_sub(1)
            } else {
                rows.len()
            };
            for row in &rows[..next_show] {
                let wait = match row["decision"].as_str() {
                    Some("wait") => format!(
                        " {} on {}",
                        one(text(&row["constraint"])),
                        one(text(&row["blocker"]))
                    ),
                    _ => String::new(),
                };
                lines.push(format!(
                    "next {} {} [{}] {}{wait} ready {}",
                    cell(&row["queue_pos"]),
                    one(text(&row["unit"])),
                    one(text(&row["intent"])),
                    one(text(&row["decision"])),
                    one(text(&row["ready_at"])),
                ));
            }
            if rows.len() > next_show {
                lines.push(format!("next (+{} more)", rows.len() - next_show));
            }
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}
/// The plain lines of an answer.
pub fn text_of(call: &Call, v: &Value) -> String {
    match call {
        Call::Indicators(_) => indicators_text(v),
        Call::Overview => overview_text(v),
        Call::Wait(..) | Call::WaitSinceSeq(..) | Call::WaitPr { .. } => format!("{v}\n"),
        Call::Brief(_) | Call::Open(_) => {
            let lines = v["brief"].as_array().into_iter().flatten();
            lines.map(|l| format!("{}\n", text(l))).collect()
        }
        Call::SqlBrief => sql_brief_text(v),
        Call::Key(_) | Call::KeyAll(_) | Call::KeyFull(_) => {
            let mut out = String::new();
            labelled(v, 0, &mut out);
            out
        }
    }
}

/// The exit status of a refusal: 3 for a wait's error except `unknown_intent`,
/// `unknown_pull_request`, and `ambiguous_repository`, else 2.
pub fn exit_code(waiting: bool, f: &Failure) -> u8 {
    let asked = matches!(
        f.code,
        "unknown_intent" | "unknown_pull_request" | "ambiguous_repository"
    );
    2 + u8::from(waiting && !asked)
}

pub fn cli(argv: &[OsString]) -> ExitCode {
    if argv == ["--quota"] || argv == ["--quota", "--text"] {
        return quota::cli(argv.len() == 2);
    }
    let parsed = parse(argv);
    let waiting = parsed.as_ref().is_ok_and(|a| {
        matches!(
            a.call,
            Call::Wait(..) | Call::WaitSinceSeq(..) | Call::WaitPr { .. }
        )
    });
    let result = parsed.and_then(|a| {
        let v = execute(&mut Host, a.store.as_deref(), &a.call)?;
        Ok(
            if a.text || matches!(a.call, Call::Brief(_) | Call::Open(_)) {
                text_of(&a.call, &v)
            } else {
                format!("{v}\n")
            },
        )
    });
    let (written, status) = match result {
        Ok(out) => (std::io::stdout().write_all(out.as_bytes()), 0),
        Err(f) => {
            let v =
                json!({"error": {"code": store::code(&f), "field": f.field, "detail": f.detail}});
            (crate::host::say_refusal(v), exit_code(waiting, &f))
        }
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{Answer, Reply};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[derive(Clone, Default)]
    struct MockFrontDoor {
        fail_fn: BTreeMap<String, String>,
        fail_search: BTreeMap<String, String>,
        in_flight: Option<Arc<(AtomicUsize, AtomicUsize)>>,
    }

    impl MockFrontDoor {
        fn reply_json(ok: bool, exit: i32, mut body: Value) -> Answer {
            body["status"] = json!(if ok { "ok" } else { "refused" });
            let bytes = serde_json::to_vec(&body).unwrap();
            Ok(Reply {
                success: ok,
                exit: Some(exit),
                bytes: bytes.clone(),
                stdout: bytes,
            })
        }
        fn note_enter(&self) {
            if let Some(pair) = &self.in_flight {
                let cur = pair.0.fetch_add(1, Ordering::SeqCst) + 1;
                pair.1.fetch_max(cur, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(40));
            }
        }
        fn note_exit(&self) {
            if let Some(pair) = &self.in_flight {
                pair.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    impl System for MockFrontDoor {
        fn call(&mut self, _program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
            self.note_enter();
            let ans = match args[0].as_str() {
                "fn" => {
                    let name = args.get(1).map_or("", String::as_str);
                    if let Some(code) = self.fail_fn.get(name) {
                        Self::reply_json(false, 2, json!({"code": code, "function": name}))
                    } else if name == "sql_front_door" {
                        Self::reply_json(
                            true,
                            0,
                            json!({
                                "function": name,
                                "domain": "work",
                                "answer": [
                                    {"section": "intent", "key": "alpha", "text": "next step", "at": "2026-12-28T00:00:00Z"}
                                ],
                                "elapsed_ms": 1
                            }),
                        )
                    } else if name == "sql_builder_outcomes" {
                        Self::reply_json(
                            true,
                            0,
                            json!({
                                "function": name,
                                "domain": "work",
                                "answer": [
                                    {"model": "opus", "effort": "high", "repair": 1, "first_looks": 6}
                                ],
                                "elapsed_ms": 1
                            }),
                        )
                    } else {
                        Self::reply_json(
                            false,
                            2,
                            json!({"code": "unknown_function", "function": name}),
                        )
                    }
                }
                "search" => {
                    let kind = input["object_type"].as_str().unwrap_or("");
                    if let Some(code) = self.fail_search.get(kind) {
                        Self::reply_json(false, 2, json!({"code": code}))
                    } else {
                        let objects = match kind {
                            "principle" => json!([{
                                "id": {"object_type": "principle", "native_key": "p-one"},
                                "head": {"fields": {
                                    "order_key": {"kind": "value", "value": "00.01"},
                                    "statement": {"kind": "value", "value": "One rule."}
                                }}
                            }]),
                            "intent" => json!([{
                                "id": {"object_type": "intent", "native_key": "old-intent"},
                                "head": {"fields": {"status": {"kind": "value", "value": "retired"}}}
                            }]),
                            "finding" => json!([{
                                "id": {"object_type": "finding", "native_key": "f-one"},
                                "head": {"fields": {
                                    "severity": {"kind": "value", "value": "act"},
                                    "intent": {"kind": "value", "value": {"object_type": "intent", "native_key": "old-intent"}}
                                }}
                            }]),
                            _ => json!([]),
                        };
                        Self::reply_json(
                            true,
                            0,
                            json!({
                                "domain": "work",
                                "result": {
                                    "basis": {"qualified": true},
                                    "objects": objects,
                                    "continuation": null
                                }
                            }),
                        )
                    }
                }
                other => panic!("unexpected store call: {other}"),
            };
            self.note_exit();
            ans
        }
    }

    #[test]
    fn parallel_front_door_matches_serial_and_runs_concurrently() {
        let mut serial_sys = MockFrontDoor::default();
        let serial = run_front_door_queries(
            &mut serial_sys,
            false,
            MockFrontDoor::default,
            None,
            "/tmp/dir",
            1_766_900_000,
        );
        let pair = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)));
        let make = {
            let pair = Arc::clone(&pair);
            move || MockFrontDoor {
                in_flight: Some(Arc::clone(&pair)),
                ..MockFrontDoor::default()
            }
        };
        let mut par_sys = make();
        let parallel =
            run_front_door_queries(&mut par_sys, true, make, None, "/tmp/dir", 1_766_900_000);
        assert!(
            pair.1.load(Ordering::SeqCst) >= 2,
            "expected concurrent calls"
        );
        assert_eq!(parallel.0.unwrap(), serial.0.unwrap());
        assert_eq!(parallel.1.unwrap(), serial.1.unwrap());
        assert_eq!(parallel.2.unwrap(), serial.2.unwrap());
        assert_eq!(parallel.3, serial.3);
    }

    #[test]
    fn parallel_front_door_preserves_error_precedence() {
        let base = MockFrontDoor {
            fail_fn: BTreeMap::from([("sql_front_door".into(), "err_rows".into())]),
            fail_search: BTreeMap::from([
                ("principle".into(), "err_rules".into()),
                ("intent".into(), "err_parked".into()),
            ]),
            in_flight: None,
        };
        let mut sys = base.clone();
        let res = run_front_door_queries(
            &mut sys,
            true,
            || base.clone(),
            None,
            "/tmp/dir",
            1_766_900_000,
        );
        assert_eq!(store::code(&res.0.unwrap_err()), "err_rows");
        assert_eq!(store::code(&res.1.unwrap_err()), "err_rules");
        assert_eq!(store::code(&res.2.unwrap_err()), "err_parked");

        let only_builders = MockFrontDoor {
            fail_fn: BTreeMap::from([("sql_builder_outcomes".into(), "err_builders".into())]),
            ..MockFrontDoor::default()
        };
        let mut sys2 = only_builders.clone();
        let res2 = run_front_door_queries(
            &mut sys2,
            true,
            || only_builders.clone(),
            None,
            "/tmp/dir",
            1_766_900_000,
        );
        assert!(res2.0.is_ok());
        assert!(res2.1.is_ok());
        assert!(res2.2.is_ok());
        assert_eq!(res2.3, (None, Some("err_builders".to_owned())));
    }

    // spec: specs/ap/status.md#R70
    #[test]
    fn r70_sql_brief_batches_five_functions_in_one_ont_read_when_parallel() {
        struct BatchFake {
            calls: Vec<(Vec<String>, Value)>,
        }
        impl System for BatchFake {
            fn call(&mut self, _program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
                self.calls.push((args.to_vec(), input.clone()));
                let body = if args.first().map(String::as_str) == Some("read") {
                    json!({
                        "status": "ok",
                        "answers": [
                            {"exit": 0, "answer": {"function": "sql_work_brief", "domain": "work", "answer": [{"intent":"i1","active_holds":1,"open_findings":2}], "elapsed_ms": 1}},
                            {"exit": 0, "answer": {"function": "sql_route_model", "domain": "work", "answer": [{"pool":"p1"}], "elapsed_ms": 1}},
                            {"exit": 0, "answer": {"function": "sql_write_set_overlap", "domain": "work", "answer": [], "elapsed_ms": 1}},
                            {"exit": 0, "answer": {"function": "sql_next_units", "domain": "work", "answer": [], "elapsed_ms": 1}},
                            {"exit": 0, "answer": {"function": "sql_service_health", "domain": "work", "answer": [{"service":"s1","last_outcome":"ok","silent":false}], "elapsed_ms": 1}},
                        ]
                    })
                } else {
                    json!({"function": args.get(1).cloned().unwrap_or_default(), "domain": "work", "answer": [], "elapsed_ms": 1})
                };
                let bytes = serde_json::to_vec(&body).unwrap();
                Ok(Reply {
                    success: true,
                    exit: Some(0),
                    stdout: bytes.clone(),
                    bytes,
                })
            }
            fn parallel_quota_probes(&self) -> bool {
                true
            }
            fn environment(&self) -> Vec<(String, String)> {
                vec![("ONT_ROLE".into(), "watch".into())]
            }
        }
        let mut fake = BatchFake { calls: vec![] };
        let out = sql_brief(&mut fake, None).unwrap();
        assert_eq!(
            fake.calls.len(),
            1,
            "expected single ont read batch, got {:?}",
            fake.calls
        );
        assert_eq!(fake.calls[0].0[0], "read");
        assert_eq!(out["services"], json!([]));
        assert_eq!(out["services_total"], json!(1));
        assert_eq!(out["services_unhealthy"], json!(0));
        assert_eq!(out["active_holds"], json!(1));
        assert_eq!(out["open_findings"], json!(2));

        // When ONT_ROLE is unset, skip ont read batching to preserve default `watch` role parity.
        struct NoRoleFake {
            calls: Vec<Vec<String>>,
        }
        impl System for NoRoleFake {
            fn call(
                &mut self,
                _program: &str,
                args: &[String],
                _input: &Value,
                _ms: u64,
            ) -> Answer {
                self.calls.push(args.to_vec());
                let body = json!({"function": args.get(1).cloned().unwrap_or_default(), "domain": "work", "answer": [], "elapsed_ms": 1});
                let bytes = serde_json::to_vec(&body).unwrap();
                Ok(Reply {
                    success: true,
                    exit: Some(0),
                    stdout: bytes.clone(),
                    bytes,
                })
            }
            fn parallel_quota_probes(&self) -> bool {
                true
            }
        }
        let mut nr = NoRoleFake { calls: vec![] };
        let _ = sql_brief(&mut nr, None).unwrap();
        assert_eq!(nr.calls.len(), 5);
        assert!(
            nr.calls
                .iter()
                .all(|a| a.first().map(String::as_str) == Some("fn"))
        );
    }

    // spec: specs/ap/status.md#R70
    #[test]
    fn r70_indicators_uses_select_projections_and_keeps_limit_100() {
        fn wrap_fields(v: Value) -> Value {
            let Value::Object(map) = v else { return v };
            Value::Object(
                map.into_iter()
                    .map(|(k, val)| (k, json!({"kind": "value", "value": val})))
                    .collect(),
            )
        }
        struct IndFake {
            searches: Vec<Value>,
            logs: Vec<Value>,
        }
        impl System for IndFake {
            fn call(&mut self, _program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
                let body = match args.first().map(String::as_str) {
                    Some("search") => {
                        self.searches.push(input.clone());
                        let ot = input["object_type"].as_str().unwrap_or_default();
                        let objects = match ot {
                            "unit" => {
                                json!([{"id":{"object_type":"unit","native_key":"u1"},"head":{"fields":wrap_fields(json!({"intent":{"object_type":"intent","native_key":"i1"},"class":"plain","implementer":{"runtime":"claude","model":"claude-opus-5-6","effort":"high"},"kind":"code"}))}}])
                            }
                            "review" => {
                                json!([{"id":{"object_type":"review","native_key":"r1"},"head":{"fields":wrap_fields(json!({"unit":{"object_type":"unit","native_key":"u1"},"kind":"packet","status":"closed","verdict":"accept","closed_at":"2026-12-29T00:10:00Z"}))}}])
                            }
                            "run" => {
                                json!([{"id":{"object_type":"run","native_key":"rn1"},"head":{"fields":wrap_fields(json!({"unit":{"object_type":"unit","native_key":"u1"},"role":"implementer","runtime":"claude","model":"claude-opus-5-6","days":[{"messages":3}],"started_at":"2026-12-29T00:00:00Z","input_tokens":10,"cache_read_tokens":20,"cache_write_tokens":30,"output_tokens":40}))}}])
                            }
                            _ => json!([]),
                        };
                        json!({"status":"ok","now":1_766_900_000,"result":{"basis":{"qualified":true},"continuation":null,"objects":objects}})
                    }
                    Some("log") => {
                        self.logs.push(input.clone());
                        let at = input["action_type"].as_str().unwrap_or_default();
                        let rows = match at {
                            "start_unit" => {
                                json!([{"submitted_at":"2026-12-29T00:00:00Z","parameters":{"unit":{"native_key":"u1"}}}])
                            }
                            "merge_unit" => {
                                json!([{"submitted_at":"2026-12-29T00:15:00Z","parameters":{"unit":{"native_key":"u1"}}}])
                            }
                            _ => json!([]),
                        };
                        json!({"status":"ok","now":1_766_900_000,"result":{"rows":rows,"withheld":0,"continuation":null}})
                    }
                    _ => json!({"status":"ok","now":1_766_900_000}),
                };
                let bytes = serde_json::to_vec(&body).unwrap();
                Ok(Reply {
                    success: true,
                    exit: Some(0),
                    stdout: bytes.clone(),
                    bytes,
                })
            }
        }
        let mut fake = IndFake {
            searches: vec![],
            logs: vec![],
        };
        let res = indicators(&mut fake, None, None).unwrap();
        assert_eq!(fake.searches.len(), 3);
        for q in &fake.searches {
            assert!(
                q["select"].is_array(),
                "expected select projection on {}",
                q["object_type"]
            );
        }
        assert!(
            fake.logs.iter().all(|l| l["limit"] == 100),
            "must keep limit=100"
        );
        assert_eq!(res["units"][0]["minutes"], json!(15));
        assert_eq!(res["units"][0]["rounds"], json!(1));
        assert_eq!(res["units"][0]["first_verdict"], json!("accept"));
        assert_eq!(
            res["units"][0]["ran"],
            json!({"runtime":"claude","model":"claude-opus-5-6"})
        );
    }

    // spec: specs/ap/status.md#R70
    #[test]
    fn r70_parallel_indicator_data_propagates_errors_deterministically() {
        #[derive(Clone)]
        struct ErrFake {
            fail_log: Option<&'static str>,
            fail_search: Option<&'static str>,
        }
        impl System for ErrFake {
            fn call(&mut self, _program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
                let body = match args.first().map(String::as_str) {
                    Some("log") if self.fail_log == input["action_type"].as_str() => {
                        json!({"status":"refused","code":"err_log","message":"boom"})
                    }
                    Some("log") => {
                        json!({"status":"ok","result":{"rows":[],"withheld":0,"continuation":null}})
                    }
                    Some("search") if self.fail_search == input["object_type"].as_str() => {
                        json!({"status":"refused","code":"err_search","message":"boom"})
                    }
                    Some("search") => {
                        json!({"status":"ok","result":{"basis":{"qualified":true},"continuation":null,"objects":[]}})
                    }
                    _ => json!({"status":"ok"}),
                };
                let bytes = serde_json::to_vec(&body).unwrap();
                Ok(Reply {
                    success: true,
                    exit: Some(0),
                    stdout: bytes.clone(),
                    bytes,
                })
            }
        }
        let mk = ErrFake {
            fail_log: Some("merge_unit"),
            fail_search: None,
        };
        let mut s = mk.clone();
        let err = fetch_indicator_data(&mut s, true, move || mk.clone(), None)
            .err()
            .unwrap();
        assert_eq!(store::code(&err), "err_log");

        let mk2 = ErrFake {
            fail_log: None,
            fail_search: Some("run"),
        };
        let mut s2 = mk2.clone();
        let err2 = fetch_indicator_data(&mut s2, true, move || mk2.clone(), None)
            .err()
            .unwrap();
        assert_eq!(store::code(&err2), "err_search");
    }
}
