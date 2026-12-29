//! The pass `ap measure routing` (`specs/ap/routing.md` R9 to R12): once a day, with the policy's member `routing`,
//! the stop-and-repair rate of each tier on each kind of work over the bar's window, from the function `flow` by
//! tier over every confirmed intent, and the findings of the detector `ap-routing` that bar a tier (`open_finding`,
//! `see_finding_again`, `reopen_finding`, `close_finding`). It applies nothing else.
use super::cost::DAY;
use super::sessions::day_start;
use crate::host::{Failure, System, digest, error, id};
use crate::routing::{self, DETECTOR, KEY_PREFIX, bar_key};
use crate::store::{self, Actor};
use crate::watch::utc;
use serde_json::{Value, json};
use std::{collections::BTreeMap, ffi::OsString, time::UNIX_EPOCH};

/// The sums of one tier on one kind: merged units and those stopped or repaired.
#[derive(Default, Clone, Copy)]
struct Sum {
    merged: u64,
    stopped_or_repaired: u64,
}

/// The options of the pass: the day, the store, and optional `--dry-run`, each at most once (R9, R18).
fn options(argv: &[OsString]) -> Result<(Option<String>, Option<String>, bool), Failure> {
    let usage = || error("usage", "args");
    let mut words = vec![];
    for a in argv {
        words.push(a.to_str().ok_or_else(usage)?.to_owned());
    }
    let (mut day, mut store, mut dry_run) = (None, None, false);
    let mut it = words.into_iter();
    while let Some(w) = it.next() {
        match w.as_str() {
            "--dry-run" => {
                if dry_run {
                    return Err(usage());
                }
                dry_run = true;
            }
            "--day" => {
                let value = it.next().ok_or_else(usage)?;
                if day.replace(value).is_some() {
                    return Err(usage());
                }
            }
            "--store" => {
                let value = it.next().ok_or_else(usage)?;
                if store.replace(value).is_some() {
                    return Err(usage());
                }
            }
            _ => return Err(usage()),
        }
    }
    Ok((day, store, dry_run))
}

/// Decides the action and result key for a tier/kind whose merged count meets `min_merged` (R11, R18).
fn decide_action(above: bool, state: Option<&str>) -> Option<(&'static str, &'static str)> {
    match (above, state) {
        (true, None) => Some(("open_finding", "opened")),
        (true, Some("open" | "planned")) => Some(("see_finding_again", "seen")),
        (true, Some("closed")) => Some(("reopen_finding", "reopened")),
        (false, Some("open" | "planned")) => Some(("close_finding", "closed")),
        // A dismissed finding is the Lead's waiver; a closed one under the bar stays closed.
        _ => None,
    }
}

/// The pass (R9 to R12, R18): the answer line and its exit status.
pub(super) fn pass(s: &mut impl System, argv: &[OsString]) -> Result<(Value, u8), Failure> {
    let (day, store, dry_run) = options(argv)?;
    if store.as_deref().is_some_and(|p| !p.starts_with('/')) {
        return Err(error("invalid_input", "store"));
    }
    let now = s
        .wall()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let at = utc(now);
    let today = at[..10].to_owned();
    let day = day.unwrap_or_else(|| today.clone());
    let from = day_start(&day)
        .filter(|_| day <= today && day.len() == 10)
        .ok_or_else(|| error("invalid_input", "day"))?;
    // Without the member nothing is read of the store and nothing applied (R9).
    let Some(r) = routing::of_host(s)? else {
        return Ok((json!({"at": at, "day": day, "skipped": "no routing"}), 0));
    };
    let (since, until) = (
        utc(from.saturating_sub(r.bar.window_days * DAY))[..10].to_owned(),
        utc(from.saturating_sub(DAY))[..10].to_owned(),
    );
    let st = store.as_deref();
    // The reads come before any effect: a failed one ends the pass with nothing applied (R10).
    let mut intents = store::search_every(s, st, "intent", store::BULK_PAGE)?.0;
    intents.retain(|(_, f)| f["status"] == "confirmed");
    intents.sort_by(|a, b| a.0.cmp(&b.0));
    let mut sums: BTreeMap<(String, String, String), Sum> = BTreeMap::new();
    for (intent, _) in &intents {
        let p = json!({"intent": intent, "since": since, "until": until, "by": "tier"});
        let answer = super::flow::flow(s, st, &p)?;
        for g in answer["groups"].as_array().into_iter().flatten() {
            let (Some(runtime), Some(model), Some(kind)) = (
                g["runtime"].as_str(),
                g["model"].as_str(),
                g["kind"].as_str(),
            ) else {
                continue;
            };
            let sum = sums
                .entry((runtime.to_owned(), model.to_owned(), kind.to_owned()))
                .or_default();
            sum.merged += g["merged"].as_u64().unwrap_or(0);
            sum.stopped_or_repaired += g["stopped_or_repaired"].as_u64().unwrap_or(0);
        }
    }
    let all = vec![json!({"eq": ["detector", DETECTOR]})];
    let found: BTreeMap<String, Value> = store::search(s, st, "finding", all)?
        .into_iter()
        .filter(|(k, f)| k.starts_with(KEY_PREFIX) && f["detector"] == DETECTOR)
        .collect();
    if dry_run {
        let mut rows = vec![];
        for ((runtime, model, kind), sum) in &sums {
            let key = bar_key(runtime, model, kind);
            let state = found.get(&key).and_then(|f| f["state"].as_str());
            let (rate_val, status, would_action) = if sum.merged < r.bar.min_merged {
                (Value::Null, "insufficient_data", None)
            } else {
                let rate = sum.stopped_or_repaired as f64 / sum.merged as f64;
                let rounded = (rate * 1000.0).round() / 1000.0;
                let above = rate > r.bar.rate;
                let status = if above { "over_bar" } else { "under_bar" };
                let action = decide_action(above, state).map(|(a, _)| a);
                (json!(rounded), status, action)
            };
            rows.push(json!({
                "runtime": runtime,
                "model": model,
                "kind": kind,
                "finding": key,
                "state": state,
                "merged": sum.merged,
                "stopped_or_repaired": sum.stopped_or_repaired,
                "rate": rate_val,
                "bar_rate": r.bar.rate,
                "min_merged": r.bar.min_merged,
                "status": status,
                "would_action": would_action,
            }));
        }
        let overall = if rows.is_empty() {
            "insufficient_data"
        } else {
            "ok"
        };
        let line = json!({
            "at": at,
            "day": day,
            "since": since,
            "until": until,
            "dry_run": true,
            "bar": {
                "rate": r.bar.rate,
                "window_days": r.bar.window_days,
                "min_merged": r.bar.min_merged,
            },
            "status": overall,
            "rows": rows,
            "opened": [],
            "seen": [],
            "reopened": [],
            "closed": [],
            "unchanged": 0,
            "failed": [],
        });
        return Ok((line, 0));
    }
    let session = format!("measure-{now}");
    let actor = Actor {
        agent: "ap-measure",
        session: &session,
        role: "measure",
    };
    let window = format!("{since}..{until}");
    let mut done: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for k in ["opened", "seen", "reopened", "closed"] {
        done.insert(k, vec![]);
    }
    let (mut unchanged, mut failed) = (0, vec![]);
    for ((runtime, model, kind), sum) in &sums {
        if sum.merged < r.bar.min_merged {
            continue;
        }
        let key = bar_key(runtime, model, kind);
        let rate = sum.stopped_or_repaired as f64 / sum.merged as f64;
        let counts = format!(
            "{} stopped or repaired of {} merged, {window}",
            sum.stopped_or_repaired, sum.merged
        );
        let evidence = format!(
            "stop_repair_rate {rate:.3} over the bar {}: {counts} (ont fn flow by tier over the confirmed intents)",
            r.bar.rate
        );
        let state = found.get(&key).and_then(|f| f["state"].as_str());
        let finding = id("finding", &key);
        let above = rate > r.bar.rate;
        let Some((action, word)) = decide_action(above, state) else {
            continue;
        };
        let p = match action {
            "open_finding" => {
                let summary = format!(
                    "The tier {runtime} {model} stopped or was repaired on units of kind {kind} above the bar of the routing map: no unit of that kind starts on it until the Lead closes or dismisses this finding."
                );
                json!({"finding": finding, "kind": "incident", "detector": DETECTOR,
                    "summary": summary, "evidence": evidence, "severity": "act"})
            }
            "close_finding" => {
                let reason = format!(
                    "stop_repair_rate {rate:.3} at or under the bar {}: {counts}",
                    r.bar.rate
                );
                json!({"finding": finding, "reason": reason})
            }
            _ => json!({"finding": finding, "evidence": evidence}),
        };
        let rid = format!(
            "routing-{}-{word}-{}",
            day.replace('-', ""),
            &digest(format!("{runtime}\n{model}\n{kind}").as_bytes())[..16]
        );
        match store::unit_action(s, st, &actor, action, rid, p) {
            Ok(a) if a.outcome == "applied" => {
                if let Some(list) = done.get_mut(word) {
                    list.push(key);
                }
            }
            Ok(_) => unchanged += 1,
            Err(f) if store::code_of(&f) == "request_id_reused" => unchanged += 1,
            Err(f) => {
                failed.push(json!({"finding": key, "action": action, "code": store::code_of(&f)}))
            }
        }
    }
    let status = if failed.is_empty() { 0 } else { 3 };
    let line = json!({"at": at, "day": day, "since": since, "until": until,
        "opened": done["opened"], "seen": done["seen"], "reopened": done["reopened"],
        "closed": done["closed"], "unchanged": unchanged, "failed": failed});
    Ok((line, status))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "unit tests fail by panicking, matching integration test modules"
)]
mod tests {
    use super::*;
    use crate::host::{Answer, Reply};
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU32, Ordering},
        time::{Duration, SystemTime},
    };

    static NEXT: AtomicU32 = AtomicU32::new(0);

    struct DryRunFake {
        dir: PathBuf,
        policy: PathBuf,
        wall: u64,
        objects: BTreeMap<(String, String), Value>,
        log: Vec<Value>,
        actions_called: usize,
    }

    impl DryRunFake {
        fn new(objects: BTreeMap<(String, String), Value>, log: Vec<Value>) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "ap-routing-dryrun-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let policy = dir.join("policy.json");
            let doc = json!({
                "models": {
                    "allowed": ["gemini-helium-medium", "gemini-helium-high", "opus"],
                    "never": []
                },
                "accounts": {"agy": ["/scratch/a"], "claude": ["/scratch/c"]},
                "routing": {
                    "cross_family": false,
                    "order": [["agy", "gemini-helium-medium"], ["agy", "gemini-helium-high"], ["claude", "opus"]],
                    "large_lines": 500,
                    "map": {
                        "default": {
                            "small": {"implementer": ["agy", "gemini-helium-medium"], "verifier": ["claude", "opus"]},
                            "large": {"implementer": ["agy", "gemini-helium-high"], "verifier": ["claude", "opus"]}
                        }
                    },
                    "bar": {"rate": 0.34, "window_days": 14, "min_merged": 5}
                }
            });
            std::fs::write(&policy, doc.to_string()).unwrap();
            Self {
                dir,
                policy,
                wall: crate::watch::epoch("2026-12-28T12:00:00Z").unwrap(),
                objects,
                log,
                actions_called: 0,
            }
        }

        fn ok(&self, result: Value) -> Answer {
            let bytes = json!({"status": "ok", "now": self.wall, "schema": {"work": {"version": 25}}, "result": result})
                .to_string()
                .into_bytes();
            Ok(Reply {
                success: true,
                exit: None,
                stdout: bytes.clone(),
                bytes,
            })
        }
    }

    impl Drop for DryRunFake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl System for DryRunFake {
        fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
            assert_eq!(program, "ont");
            match args[0].as_str() {
                "action" => {
                    self.actions_called += 1;
                    panic!("dry-run must perform zero store writes");
                }
                "search" => {
                    let kind = input["object_type"].as_str().unwrap();
                    let all = input["where"]["all"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    let objects: Vec<Value> = self
                        .objects
                        .iter()
                        .filter(|((k, _), f)| {
                            k == kind
                                && all.iter().all(|c| match (c.get("eq"), c.get("in")) {
                                    (Some(e), _) => f[e[0].as_str().unwrap()] == e[1],
                                    (_, Some(i)) => i[1]
                                        .as_array()
                                        .unwrap()
                                        .contains(&f[i[0].as_str().unwrap()]),
                                    _ => true,
                                })
                        })
                        .map(|((k, key), f)| {
                            let fields: Value = f
                                .as_object()
                                .unwrap()
                                .iter()
                                .map(|(n, v)| (n.clone(), json!({"kind": "value", "value": v})))
                                .collect();
                            json!({
                                "id": {"object_type": k, "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": key},
                                "head": {"fields": fields}
                            })
                        })
                        .collect();
                    self.ok(json!({"basis": {"qualified": true}, "objects": objects, "continuation": null}))
                }
                "get" => {
                    let id = &input["id"];
                    let key = (
                        id["object_type"].as_str().unwrap().to_owned(),
                        id["native_key"].as_str().unwrap().to_owned(),
                    );
                    let Some(f) = self.objects.get(&key) else {
                        let bytes = json!({"status": "refused", "code": "unavailable"})
                            .to_string()
                            .into_bytes();
                        return Ok(Reply {
                            success: false,
                            exit: None,
                            stdout: bytes.clone(),
                            bytes,
                        });
                    };
                    let fields: Value = f
                        .as_object()
                        .unwrap()
                        .iter()
                        .map(|(n, v)| (n.clone(), json!({"kind": "value", "value": v})))
                        .collect();
                    self.ok(json!({"objects": [{"id": id, "head": "r1", "observations": [{"revision": "r1", "fields": fields}]}]}))
                }
                "render" => {
                    let unit = input["args"]["unit"].as_str().unwrap_or_default();
                    let kind = match input["view"].as_str() {
                        Some("reviews_of_unit") => "review",
                        _ => "run",
                    };
                    let keys: Vec<&String> = self
                        .objects
                        .iter()
                        .filter(|((k, _), f)| k == kind && f["unit"]["native_key"] == unit)
                        .map(|((_, key), _)| key)
                        .collect();
                    let table: String = keys.iter().map(|k| format!("| {k} |\n")).collect();
                    let bytes = json!({"status": "ok", "now": self.wall, "truncated": false, "markdown": format!("| Key |\n| --- |\n{table}"), "rows": keys.len()})
                        .to_string()
                        .into_bytes();
                    Ok(Reply {
                        success: true,
                        exit: None,
                        stdout: bytes.clone(),
                        bytes,
                    })
                }
                "log" => {
                    let action = &input["action_type"];
                    let rows: Vec<Value> = self
                        .log
                        .iter()
                        .filter(|r| &r["action_type"] == action)
                        .cloned()
                        .collect();
                    self.ok(json!({"rows": rows, "withheld": 0, "continuation": null}))
                }
                other => panic!("unexpected ont subcommand {other}"),
            }
        }
        fn environment(&self) -> Vec<(String, String)> {
            vec![]
        }
        fn wall(&self) -> SystemTime {
            UNIX_EPOCH + Duration::from_secs(self.wall)
        }
        fn policy_file(&self) -> Option<PathBuf> {
            Some(self.policy.clone())
        }
    }

    // spec: specs/ap/routing.md#R18
    #[test]
    fn r18_dry_run_empty_window_reports_insufficient_data_with_zero_writes() {
        let mut objects = BTreeMap::new();
        objects.insert(
            ("intent".into(), "i1".into()),
            json!({"status": "confirmed", "outcome": "o", "first_user": "u"}),
        );
        let mut f = DryRunFake::new(objects, vec![]);
        let (line, status) = pass(
            &mut f,
            &[
                OsString::from("--dry-run"),
                OsString::from("--store"),
                OsString::from("/scratch/s.sqlite"),
            ],
        )
        .unwrap();
        assert_eq!(status, 0);
        assert_eq!(f.actions_called, 0);
        assert_eq!(line["dry_run"], json!(true));
        assert_eq!(line["status"], json!("insufficient_data"));
        assert_eq!(line["rows"], json!([]));
        assert_eq!(line["bar"]["rate"], json!(0.34));
    }

    // spec: specs/ap/routing.md#R18
    #[test]
    fn r18_dry_run_reports_helium_over_bar_with_zero_writes() {
        let oid = |k: &str, key: &str| json!({"object_type": k, "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": key});
        let mut objects = BTreeMap::new();
        objects.insert(
            ("intent".into(), "i1".into()),
            json!({"status": "confirmed", "outcome": "o", "first_user": "u"}),
        );
        let mut log = vec![];
        for idx in 0..5 {
            let key = format!("u{idx}");
            objects.insert(
                ("unit".into(), key.clone()),
                json!({
                    "state": "merged",
                    "intent": oid("intent", "i1"),
                    "class": "plain",
                    "kind": "rust"
                }),
            );
            objects.insert(
                ("run".into(), format!("{key}-impl")),
                json!({
                    "role": "implementer",
                    "runtime": "agy",
                    "model": "gemini-helium-high",
                    "status": "closed",
                    "started_at": "2026-12-20T08:00:00Z",
                    "unit": oid("unit", &key),
                    "days": [{"day": "2026-12-20", "messages": 3}]
                }),
            );
            log.push(json!({
                "action_type": "start_unit",
                "submitted_at": "2026-12-20T08:00:00Z",
                "parameters": {"unit": oid("unit", &key)}
            }));
            log.push(json!({
                "action_type": "merge_unit",
                "submitted_at": "2026-12-20T09:00:00Z",
                "parameters": {"unit": oid("unit", &key)}
            }));
            if idx < 3 {
                log.push(json!({
                    "action_type": "stop_unit",
                    "submitted_at": "2026-12-20T08:30:00Z",
                    "parameters": {"unit": oid("unit", &key), "cause": "ci_failed"}
                }));
            }
        }
        let mut f = DryRunFake::new(objects, log);
        let (line, status) = pass(
            &mut f,
            &[
                OsString::from("--dry-run"),
                OsString::from("--store"),
                OsString::from("/scratch/s.sqlite"),
            ],
        )
        .unwrap();
        assert_eq!(status, 0);
        assert_eq!(f.actions_called, 0);
        assert_eq!(line["dry_run"], json!(true));
        assert_eq!(line["status"], json!("ok"));
        let rows = line["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["model"], json!("gemini-helium-high"));
        assert_eq!(rows[0]["merged"], json!(5));
        assert_eq!(rows[0]["stopped_or_repaired"], json!(3));
        assert_eq!(rows[0]["rate"], json!(0.6));
        assert_eq!(rows[0]["bar_rate"], json!(0.34));
        assert_eq!(rows[0]["status"], json!("over_bar"));
        assert_eq!(rows[0]["would_action"], json!("open_finding"));
    }

    // spec: specs/ap/routing.md#R18
    #[test]
    fn r18_dry_run_duplicate_flag_is_usage_error() {
        let e = options(&[OsString::from("--dry-run"), OsString::from("--dry-run")]).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), ("usage", "args"));
    }

    // spec: specs/ap/routing.md#R18
    #[test]
    fn r18_dry_run_below_min_merged_returns_null_rate() {
        let oid = |k: &str, key: &str| json!({"object_type": k, "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": key});
        let mut objects = BTreeMap::new();
        objects.insert(
            ("intent".into(), "i1".into()),
            json!({"status": "confirmed", "outcome": "o", "first_user": "u"}),
        );
        let mut log = vec![];
        for idx in 0..2 {
            let key = format!("u{idx}");
            objects.insert(
                ("unit".into(), key.clone()),
                json!({
                    "state": "merged",
                    "intent": oid("intent", "i1"),
                    "class": "plain",
                    "kind": "rust"
                }),
            );
            objects.insert(
                ("run".into(), format!("{key}-impl")),
                json!({
                    "role": "implementer",
                    "runtime": "agy",
                    "model": "gemini-helium-high",
                    "status": "closed",
                    "started_at": "2026-12-20T08:00:00Z",
                    "unit": oid("unit", &key),
                    "days": [{"day": "2026-12-20", "messages": 3}]
                }),
            );
            log.push(json!({
                "action_type": "start_unit",
                "submitted_at": "2026-12-20T08:00:00Z",
                "parameters": {"unit": oid("unit", &key)}
            }));
            log.push(json!({
                "action_type": "merge_unit",
                "submitted_at": "2026-12-20T09:00:00Z",
                "parameters": {"unit": oid("unit", &key)}
            }));
            if idx == 0 {
                log.push(json!({
                    "action_type": "stop_unit",
                    "submitted_at": "2026-12-20T08:30:00Z",
                    "parameters": {"unit": oid("unit", &key), "cause": "ci_failed"}
                }));
            }
        }
        let mut f = DryRunFake::new(objects, log);
        let (line, status) = pass(
            &mut f,
            &[
                OsString::from("--dry-run"),
                OsString::from("--store"),
                OsString::from("/scratch/s.sqlite"),
            ],
        )
        .unwrap();
        assert_eq!(status, 0);
        assert_eq!(f.actions_called, 0);
        let rows = line["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["merged"], json!(2));
        assert_eq!(rows[0]["rate"], Value::Null);
        assert_eq!(rows[0]["status"], json!("insufficient_data"));
        assert_eq!(rows[0]["would_action"], Value::Null);
    }
}
