//! The pass `ap measure catalog` (`specs/ap/measure.md` R31 and R32): the question catalog of the merged program
//! `evals/decision-cost/mine` of the installed checkout, run as a child (`python3 -I -B`), and at most three findings
//! of the detector `measure:catalog` for its costliest rows that no store call answers (`open_finding`). It applies
//! nothing else and calls no model.
use super::cost::DAY;
use super::sessions::{academy, day_start, default_accounts_of};
use crate::host::{Failure, System, digest, error, fail, id};
use crate::store::{self, Actor};
use crate::watch::utc;
use serde_json::{Value, json};
use std::{collections::BTreeMap, ffi::OsString, path::PathBuf, time::UNIX_EPOCH};

/// The detector of the findings this pass opens.
pub const DETECTOR: &str = "measure:catalog";
/// The beginning of the key of each finding of the detector.
const KEY_PREFIX: &str = "catalog-";
/// The answer of a row the program maps to no store call.
const NO_ANSWER: &str = "no store answer";
/// The findings one pass opens at most.
const MOST: usize = 3;
/// The days before today the catalog reads by default.
const DEFAULT_DAYS: u64 = 7;
/// The time bound of the program: it reads every session record since the day.
const MINE_MS: u64 = 1_800_000;
/// The bound of the program's answer: every row of the catalog (`--top 100000`).
const MINE_OUT: u64 = 64 * 1_048_576;

/// The options of the pass: `--since` and `--store` at most once each, `--records` any number of times (R31).
struct Options {
    since: Option<String>,
    records: Vec<String>,
    store: Option<String>,
}

fn options(argv: &[OsString]) -> Result<Options, Failure> {
    let usage = || error("usage", "args");
    let mut words = vec![];
    for a in argv {
        words.push(a.to_str().ok_or_else(usage)?.to_owned());
    }
    let mut o = Options {
        since: None,
        records: vec![],
        store: None,
    };
    let mut it = words.into_iter();
    while let Some(w) = it.next() {
        let value = match w.as_str() {
            "--since" | "--records" | "--store" => it.next().ok_or_else(usage)?,
            _ => return Err(usage()),
        };
        let slot = match w.as_str() {
            "--records" => {
                o.records.push(value);
                continue;
            }
            "--since" => &mut o.since,
            _ => &mut o.store,
        };
        if slot.replace(value).is_some() {
            return Err(usage());
        }
    }
    Ok(o)
}

/// The records directories by default: `projects` and `homes/<name>/projects` of each account under `$HOME`
/// (`.claude*`), a home of the Academy's skipped by its name (R31).
fn default_records(s: &impl System) -> Vec<String> {
    let mut dirs: Vec<PathBuf> = vec![];
    for account in default_accounts_of(s) {
        dirs.push(account.join("projects"));
        let mut homes: Vec<PathBuf> = std::fs::read_dir(account.join("homes"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| !academy(&e.file_name().to_string_lossy(), false))
            .map(|e| e.path().join("projects"))
            .filter(|p| p.is_dir())
            .collect();
        homes.sort();
        dirs.extend(homes);
    }
    dirs.into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// The longest beginning of `text` of at most `most` bytes, cut at a character's boundary.
fn cut(text: &str, most: usize) -> &str {
    let mut end = text.len().min(most);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The key of the finding of the row of `target` and `kind`.
fn row_key(target: &str, kind: &str) -> String {
    format!(
        "{KEY_PREFIX}{}",
        &digest(format!("{target}\n{kind}").as_bytes())[..16]
    )
}

/// The rows of the program's answer `out`, or `mine_failed` (field `mine`, detail `output`).
fn rows_of(out: &[u8]) -> Result<Vec<Value>, Failure> {
    let bad = || fail("mine_failed", "mine", json!("output"));
    let v: Value = serde_json::from_slice(out).map_err(|_| bad())?;
    v["questions"].as_array().cloned().ok_or_else(bad)
}

/// The pass (R31, R32): the answer line and its exit status.
pub(super) fn pass(s: &mut impl System, argv: &[OsString]) -> Result<(Value, u8), Failure> {
    let o = options(argv)?;
    if o.store.as_deref().is_some_and(|p| !p.starts_with('/')) {
        return Err(error("invalid_input", "store"));
    }
    if o.records.iter().any(|p| !p.starts_with('/')) {
        return Err(error("invalid_input", "records"));
    }
    let now = s
        .wall()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let today = utc(now)[..10].to_owned();
    let since = o
        .since
        .unwrap_or_else(|| utc(now.saturating_sub(DEFAULT_DAYS * DAY))[..10].to_owned());
    day_start(&since)
        .filter(|_| since <= today && since.len() == 10)
        .ok_or_else(|| error("invalid_input", "since"))?;
    let records = if o.records.is_empty() {
        default_records(s)
    } else {
        o.records
    };
    // No records directory: an empty catalog, and the program is not run (R31).
    let rows = if records.is_empty() {
        vec![]
    } else {
        let program = s
            .platforms_root()
            .join("lifecycle-platform/evals/decision-cost/mine")
            .to_string_lossy()
            .into_owned();
        let mut args: Vec<String> = vec!["-I".into(), "-B".into(), program, "--records".into()];
        args.extend(records);
        args.extend(["--top", "100000", "--since", &since].map(String::from));
        let reply = s.call_limit("python3", &args, &Value::Null, MINE_MS, MINE_OUT)?;
        if !reply.success {
            return Err(fail("mine_failed", "mine", json!({"exit": reply.exit})));
        }
        rows_of(&reply.stdout)?
    };
    // The rows no store call answers, costliest first; the program's order breaks a tie (R32).
    let mut ranked: Vec<&Value> = rows.iter().filter(|r| r["answer"] == NO_ANSWER).collect();
    ranked.sort_by_key(|r| std::cmp::Reverse(r["context_tokens"].as_u64().unwrap_or(0)));
    let st = o.store.as_deref();
    let all = vec![json!({"eq": ["detector", DETECTOR]})];
    let found: BTreeMap<String, Value> =
        store::at(store::search(s, st, "finding", all), "findings")?
            .into_iter()
            .filter(|(k, f)| k.starts_with(KEY_PREFIX) && f["detector"] == DETECTOR)
            .collect();
    let held = found
        .values()
        .filter(|f| f["state"] == "open" || f["state"] == "planned")
        .count();
    let session = format!("measure-{now}");
    let actor = Actor {
        agent: "ap-measure",
        session: &session,
        role: "measure",
    };
    let (mut opened, mut skipped_open, mut failed) = (vec![], 0_u64, vec![]);
    for row in ranked {
        if opened.len() >= MOST {
            break;
        }
        let (target, kind) = (
            row["target"].as_str().unwrap_or_default(),
            row["kind"].as_str().unwrap_or_default(),
        );
        let key = row_key(target, kind);
        match found.get(&key).and_then(|f| f["state"].as_str()) {
            Some("open" | "planned") => {
                skipped_open += 1;
                continue;
            }
            // A closed or dismissed finding is the Lead's word on the row: it is not opened again.
            Some(_) => continue,
            None => {}
        }
        let n = |m: &str| row[m].as_u64().unwrap_or(0);
        let tail = format!(
            " ({kind}): {} calls, {} context tokens, {} sessions, {NO_ANSWER}",
            n("calls"),
            n("context_tokens"),
            n("sessions")
        );
        let summary = format!(
            "{}{tail}",
            cut(target, 600_usize.saturating_sub(tail.len()))
        );
        let evidence = format!(
            "ap measure catalog since {since}: {} seconds, area {} (evals/decision-cost/mine)",
            n("seconds"),
            row["area"].as_str().unwrap_or_default()
        );
        let p = json!({"finding": id("finding", &key), "kind": "bottleneck", "detector": DETECTOR,
            "summary": cut(&summary, 600), "evidence": cut(&evidence, 2000), "severity": "info"});
        match store::unit_action(s, st, &actor, "open_finding", format!("{key}-open"), p) {
            Ok(a) if a.outcome == "applied" => opened.push(key),
            Ok(_) => skipped_open += 1,
            Err(f) if store::code_of(&f) == "request_id_reused" => skipped_open += 1,
            Err(f) => failed.push(json!({"finding": key, "code": store::code_of(&f)})),
        }
    }
    let status = if failed.is_empty() { 0 } else { 3 };
    let catalog_findings = held + opened.len();
    let word = if failed.is_empty() { "ok" } else { "failed" };
    let mut line = json!({"status": word, "since": since, "rows": rows.len(), "opened": opened,
        "skipped_open": skipped_open, "catalog_findings": catalog_findings});
    if !failed.is_empty() {
        line["failed"] = json!(failed);
    }
    Ok((line, status))
}
