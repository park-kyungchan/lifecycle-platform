//! Candidate selection and reader parity on `ont-sql` (`specs/ont/read.md`).
#![allow(clippy::unwrap_used)]
use ont_core::{Change, Coverage, Id, Knowledge, Lineage, Observation, Scope};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Clone)]
struct Row {
    id: Id,
    scope: Scope,
    observation: Observation,
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ont-candidates-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(dir.join("sql")).unwrap();
        let f = Self(dir);
        ont_sql::Store::open(&f.path())
            .unwrap()
            .install_schema(
                &schema(1).to_string().into_bytes(),
                &ont_sql::Install::default(),
            )
            .unwrap();
        f
    }
    fn path(&self) -> PathBuf {
        self.0.join("sql")
    }
    fn append(&self, rows: Vec<Row>) {
        let mut store = ont_sql::Store::open(&self.path()).unwrap();
        store
            .write("test", |w| {
                for r in rows {
                    w.append(&ont_sql::Edit {
                        object_type: r.id.object_type,
                        key: r.id.native_key,
                        scope: r.scope,
                        observation: r.observation,
                        ingested_at: 1,
                    })?;
                }
                Ok(())
            })
            .unwrap();
    }
    fn install(&self, schema: &Value) {
        ont_sql::Store::open(&self.path())
            .unwrap()
            .install_schema(schema.to_string().as_bytes(), &ont_sql::Install::default())
            .unwrap();
    }
    fn ask(&self, command: &str, request: &Value) -> Value {
        let out = ont::run(
            &[
                "--store".into(),
                self.path().display().to_string(),
                "--now".into(),
                "10".into(),
                command.into(),
            ],
            request.to_string().as_bytes(),
            0,
            0,
        );
        assert!(out.stderr.is_empty(), "{}", out.stderr);
        serde_json::from_str(&out.stdout).unwrap()
    }
    fn search(&self, filter: Value, continuation: Value) -> Value {
        self.ask(
            "search",
            &json!({"object_type":"record", "where":filter,"limit":1000,"continuation":continuation}),
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn schema(version: u64) -> Value {
    json!({"format":"ontology-schema/v1","domain":"test","version":version,
        "namespace":{"instance":"test","account":"root"},"scope_keys":["tenant"],
        "value_types":{},"sources":{},"object_types":{"record":{"owner":"ontology","primary_key":{"from":"$action_id"},
            "properties":{"status":{"type":"string","max_bytes":170},"extra":{"type":"string"},"edge":{"type":{"ref":"record"}}}}},
        "link_types":{"edge":{"from":"record","via":"edge","to":"record","cardinality":"many_to_one","names":{"forward":"next","reverse":"previous"}}},"action_types":{},"functions":{},
        "views":{"ready_records":{"object_type":"record","order":[{"property":"status","direction":"asc"}],"filter":{"eq":["status","ready"]},"limit":1000,"columns":[{"header":"Key","property":"$key"}]},"all_records":{"object_type":"record","order":[{"property":"status","direction":"asc"}],"limit":1000,"columns":[{"header":"Key","property":"$key"}]}},
        "grants":[{"principal":"agent","scope":{"tenant":"public"},"read":["record"],"derive":["record"],"actions":[]}]})
}
fn row(key: &str, status: Knowledge, hidden: bool, stale: bool) -> Row {
    let id: Id = serde_json::from_value(json!({"object_type":"record","namespace":{"instance":"test","account":"root"},"native_key":key})).unwrap();
    Row {
        scope: Scope::domain(
            id.namespace.clone(),
            "test",
            BTreeMap::from([(
                "tenant".into(),
                if hidden { "private" } else { "public" }.into(),
            )]),
        )
        .unwrap(),
        id: id.clone(),
        observation: Observation {
            revision: "r0".into(),
            source_revision: "s0".into(),
            observed_at: 1,
            fresh_until: if stale { 1 } else { 100 },
            change: Change::Initial,
            supersedes: None,
            coverage: Coverage::Complete,
            fields: BTreeMap::from([
                ("status".into(), status),
                ("edge".into(), Knowledge::Value(json!(id))),
            ]),
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/synthetic".into(),
            },
        },
    }
}
fn status(s: &str) -> Knowledge {
    Knowledge::Value(json!(s))
}
fn current() -> Value {
    json!({"in":["status",["pending","ready"]]})
}

#[test]
fn history_does_not_consume_candidates_or_make_a_tail_continuation() {
    // spec: specs/ont/read.md#R29
    for count in [201, 1000, 1001] {
        for mode in ["visible", "hidden", "stale"] {
            let f = Fixture::new();
            let mut rows: Vec<_> = (0..10001)
                .map(|i| {
                    row(
                        &format!("z-history-{i:05}"),
                        status("superseded"),
                        false,
                        false,
                    )
                })
                .collect();
            // Some history sorts before the current rows as well.
            rows.push(row("0-history", status("superseded"), false, false));
            rows.extend((0..count).map(|i| {
                row(
                    &format!("a-current-{i:05}"),
                    status("ready"),
                    false,
                    mode == "stale",
                )
            }));
            if mode == "hidden" {
                rows.extend(
                    (0..10001)
                        .map(|i| row(&format!("b-hidden-{i:05}"), status("ready"), true, true)),
                );
            }
            f.append(rows);
            if count == 201 && mode == "visible" {
                assert_eq!(ont::aggregate::SCAN_LIMIT, 40_000);
                assert_eq!(ont::search::SCAN_LIMIT, 10_000);
                let req = br#"{"object_type":"record","group_by":["status"],"metrics":["count"]}"#;
                let out = ont::run(
                    &[
                        "--store".into(),
                        f.path().display().to_string(),
                        "aggregate".into(),
                    ],
                    &req[..],
                    0,
                    0,
                );
                let answered: Value = serde_json::from_str(&out.stdout).unwrap();
                assert_eq!(answered["status"], "ok", "{answered}");
                assert_eq!(answered["result"]["basis"]["scanned"], 10_203);
                let ctx = ont::Context::new(f.path(), 10);
                let Err(ont::Failure::Refused(r)) = ont::aggregate::aggregate_sql_with_limit(
                    &ctx,
                    req,
                    &f.path(),
                    ont::search::SCAN_LIMIT,
                ) else {
                    panic!("expected result_too_large at search::SCAN_LIMIT");
                };
                assert_eq!(r.code, "result_too_large");
                assert!(
                    r.extra["hint"]
                        .as_str()
                        .is_some_and(|h| h.contains("10,000")),
                    "{r:?}"
                );
            }
            let first = f.search(current(), Value::Null);
            assert_eq!(first["status"], "ok", "{mode}/{count}: {first}");
            let r = &first["result"];
            assert_eq!(r["objects"].as_array().unwrap().len(), count.min(1000));
            assert_eq!(r["basis"]["scanned"], count.min(1000));
            assert_eq!(
                r["basis"]["stale"],
                if mode == "stale" { count.min(1000) } else { 0 }
            );
            if count <= 1000 {
                assert!(
                    r["continuation"].is_null(),
                    "{mode}/{count}: unexpected continuation"
                );
            } else {
                assert!(r["continuation"].is_string());
                let next = f.search(current(), r["continuation"].clone());
                assert_eq!(next["result"]["objects"].as_array().unwrap().len(), 1);
                assert!(next["result"]["continuation"].is_null());
            }
        }
    }
}

#[test]
fn unresolved_stale_partial_and_historical_heads_remain_candidates() {
    // spec: specs/ont/read.md#R2
    // spec: specs/ont/read.md#R32
    let f = Fixture::new();
    let mut rows: Vec<_> = (0..10001)
        .map(|i| row(&format!("z-{i:05}"), status("superseded"), false, false))
        .collect();
    rows.extend([
        row("a-current", status("ready"), false, false),
        row("b-unresolved", Knowledge::Missing, false, false),
        row("c-stale", status("superseded"), false, true),
        row("d-partial", status("superseded"), false, false),
    ]);
    rows.last_mut().unwrap().observation.coverage = Coverage::Partial;
    let mut boundary = row("e-fresh-boundary", status("superseded"), false, false);
    boundary.observation.fresh_until = 10;
    rows.push(boundary);
    f.append(rows);
    let ans = f.search(json!({"eq":["status","ready"]}), Value::Null);
    assert_eq!(ans["status"], "ok", "{ans}");
    assert_eq!(
        ans["result"]["basis"],
        json!({"scanned":4,"matched":1,"unresolved_excluded":1,"oversized_excluded":0,"stale":1,"partial":1,"qualified":false,"stale_sources":[]})
    );
    let mut upgraded = schema(2);
    upgraded["object_types"]["record"]["properties"]["status"]["type"] = json!("integer");
    upgraded["views"]["ready_records"]["filter"] = json!({"eq":["status",1]});
    f.install(&upgraded);
    // Historical incompatible values still consume the bound, rather than disappearing.
    let ans = f.search(json!({"eq":["status",1]}), Value::Null);
    assert_eq!(ans["code"], "result_too_large", "{ans}");
}

/// More heads than the scan budget, every one written before the installed
/// schema version, and a filter one of them matches.
#[test]
fn heads_of_an_older_schema_version_do_not_defeat_a_selective_filter() {
    // spec: specs/ont/read.md#R32
    // spec: specs/ont/read-sql.md#R6
    for missing in [false, true] {
        let mut kept = vec![row("a-ready", status("ready"), false, false)];
        if missing {
            // No value: the filter cannot be judged on it, whatever its version.
            kept.push(row("b-missing", Knowledge::Missing, false, false));
        }
        let small = Fixture::new();
        small.append(kept.clone());
        let large = Fixture::new();
        kept.extend(
            (0..10_001).map(|i| row(&format!("z-{i:05}"), status("superseded"), false, false)),
        );
        large.append(kept);
        for f in [&small, &large] {
            f.install(&schema(2));
        }
        let ans = large.search(json!({"eq":["status","ready"]}), Value::Null);
        assert_eq!(ans["status"], "ok", "{ans}");
        assert_eq!(ans["result"]["objects"][0]["id"]["native_key"], "a-ready");
        assert_eq!(
            ans["result"]["basis"],
            json!({"scanned":1 + u64::from(missing),"matched":1,"unresolved_excluded":u64::from(missing),
                "oversized_excluded":0,"stale":0,"partial":0,"qualified":!missing,"stale_sources":[]})
        );
        for command in ["around", "aggregate", "render"] {
            assert_eq!(
                reader_text(&large, command, true),
                reader_text(&small, command, true),
                "{command}"
            );
        }
        // A page that ends at the row limit continues only when a candidate
        // follows it.
        let page = json!({"object_type":"record","where":{"eq":["status","ready"]},"limit":1});
        let page = large.ask("search", &page);
        assert_eq!(page["result"]["basis"]["matched"], 1, "{page}");
        assert_eq!(
            page["result"]["continuation"].is_string(),
            missing,
            "{page}"
        );
    }
}

/// A head keeps the values its own schema version declared: only one whose
/// used value has another JSON type today stays a candidate.
#[test]
fn a_value_of_a_changed_type_stays_a_candidate() {
    // spec: specs/ont/read.md#R32
    // spec: specs/ont/read.md#R89
    // spec: specs/ont/read-sql.md#R6
    let with_extra = |key: &str, state: Value, extra: &str| {
        let mut r = row(key, Knowledge::Value(state), false, false);
        r.observation
            .fields
            .insert("extra".into(), Knowledge::Value(json!(extra)));
        r
    };
    let f = Fixture::new();
    f.append(vec![
        with_extra("a", json!("ready"), "x"),
        with_extra("b", json!("superseded"), "y"),
    ]);
    let mut upgraded = schema(2);
    upgraded["object_types"]["record"]["properties"]["status"] = json!({"type":"integer"});
    upgraded["views"]["ready_records"]["filter"] = json!({"eq":["status",1]});
    f.install(&upgraded);
    f.append(vec![
        with_extra("c", json!(1), "x"),
        with_extra("d", json!(2), "y"),
    ]);
    for (filter, keys, scanned) in [
        // `status` changed type: both old heads stay beside the match.
        (json!({"eq":["status",1]}), vec!["c"], 3),
        // `extra` did not: `b` and `d` are left out alike.
        (json!({"eq":["extra","x"]}), vec!["a", "c"], 2),
        // A used property beside the condition counts too.
        (
            json!({"all":[{"eq":["extra","x"]},{"eq":["status",1]}]}),
            vec!["c"],
            3,
        ),
    ] {
        let ans = f.search(filter.clone(), Value::Null);
        let found: Vec<&str> = ans["result"]["objects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"]["native_key"].as_str().unwrap())
            .collect();
        assert_eq!(found, keys, "{filter} {ans}");
        let basis = &ans["result"]["basis"];
        assert_eq!(basis["scanned"], scanned, "{filter} {ans}");
        assert_eq!(basis["qualified"], true, "{filter} {ans}");
    }
    // Aggregate excludes and counts the values it cannot judge.
    for (filter, count, excluded, scanned) in [
        (json!({"eq":["status",1]}), 1, 2, 3),
        (json!({"eq":["extra","x"]}), 2, 0, 2),
    ] {
        let ans = f.ask(
            "aggregate",
            &json!({"object_type":"record","where":filter,"metrics":["count"]}),
        );
        assert_eq!(
            ans["result"]["groups"],
            json!([{"key":{},"count":count}]),
            "{ans}"
        );
        let basis = &ans["result"]["basis"];
        assert_eq!(basis["unresolved_excluded"], excluded, "{ans}");
        assert_eq!(basis["scanned"], scanned, "{ans}");
        assert_eq!(basis["qualified"], excluded == 0, "{ans}");
    }
}

/// Aggregate is unqualified by a stored value outside today's declaration even
/// when its JSON type did not change and the filter does not match it.
#[test]
fn aggregate_still_counts_an_old_value_outside_its_declaration() {
    // spec: specs/ont/read.md#R32
    // spec: specs/ont/read.md#R89
    let staged = |version: u64, members: Value| {
        let mut s = schema(version);
        s["value_types"]["stage"] = json!({"base":"string","enum":members});
        s["object_types"]["record"]["properties"]["stage"] = json!({"type":{"value_type":"stage"}});
        s
    };
    let f = Fixture::new();
    f.install(&staged(2, json!(["open", "legacy", "closed"])));
    f.append(
        ["open", "legacy", "closed"]
            .into_iter()
            .map(|stage| {
                let mut r = row(stage, status("ready"), false, false);
                r.observation
                    .fields
                    .insert("stage".into(), Knowledge::Value(json!(stage)));
                r
            })
            .collect(),
    );
    f.install(&staged(3, json!(["open", "closed"])));
    let filter = json!({"eq":["stage","open"]});
    let ans = f.ask(
        "aggregate",
        &json!({"object_type":"record","where":filter,"group_by":["stage"],"metrics":["count"]}),
    );
    assert_eq!(
        ans["result"]["groups"],
        json!([{"key":{"stage":"open"},"count":1},{"key":{"stage":"closed"},"count":0}]),
        "{ans}"
    );
    let basis = &ans["result"]["basis"];
    assert_eq!(basis["unresolved_excluded"], 1, "{ans}");
    assert_eq!(basis["qualified"], false, "{ans}");
    // `legacy` is read, `closed` is not.
    assert_eq!(basis["scanned"], 2, "{ans}");
    // Search judges the filter alone, so neither changes its answer.
    let basis = &f.search(filter, Value::Null)["result"]["basis"];
    assert_eq!(basis["scanned"], 1, "{basis}");
    assert_eq!(basis["qualified"], true, "{basis}");
}

#[test]
fn all_preserves_other_unresolved_properties_and_unsupported_forms_stay_raw() {
    // spec: specs/ont/read.md#R31
    // spec: specs/ont/read.md#R44
    let f = Fixture::new();
    f.append(vec![
        row("a", status("superseded"), false, false),
        row("b", status("ready"), false, false),
    ]);
    let filter = json!({"all":[{"eq":["status","ready"]},{"eq":["extra","x"]}]});
    let ans = f.search(filter, Value::Null);
    assert_eq!(ans["result"]["basis"]["scanned"], 1);
    assert_eq!(ans["result"]["basis"]["unresolved_excluded"], 0);
    for filter in [
        json!({"any":[{"eq":["status","ready"]}]}),
        json!({"none":[{"eq":["status","ready"]}]}),
        json!({"ne":["status","ready"]}),
    ] {
        let ans = f.search(filter, Value::Null);
        assert_eq!(ans["result"]["basis"]["scanned"], 2);
    }
    let ans = f.search(
        json!({"all":[{"eq":["status","ready"]},{"ne":["status","pending"]}]}),
        Value::Null,
    );
    assert_eq!(ans["result"]["basis"]["scanned"], 1);
    // No condition for aggregation: the history is still included.
    let out = ont::run(
        &[
            "--store".into(),
            f.path().display().to_string(),
            "--now".into(),
            "10".into(),
            "aggregate".into(),
        ],
        &br#"{"object_type":"record","group_by":["status"],"metrics":["count"]}"#[..],
        0,
        0,
    );
    let ans: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(
        ans["result"]["groups"],
        json!([{"key":{"status":"ready"},"count":1},{"key":{"status":"superseded"},"count":1}])
    );
}

#[test]
fn hidden_population_has_byte_equal_search_answers() {
    // spec: specs/ont/read.md#R3
    // spec: specs/ont/read.md#R19
    let clean = Fixture::new();
    clean.append(vec![row("visible", status("ready"), false, false)]);
    let expected = clean.search(current(), Value::Null).to_string();
    for count in [512, 1024, 2048] {
        let f = Fixture::new();
        let mut rows = vec![row("visible", status("ready"), false, false)];
        rows.extend(
            (0..count).map(|i| row(&format!("hidden-{i:05}"), status("ready"), true, true)),
        );
        f.append(rows);
        assert_eq!(f.search(current(), Value::Null).to_string(), expected);
    }
}

#[test]
fn update_retraction_and_resurrection_maintain_candidates() {
    // spec: specs/ont/read.md#R34
    let f = Fixture::new();
    f.append(vec![row("mut", status("superseded"), false, false)]);
    assert_eq!(
        f.search(current(), Value::Null)["result"]["basis"]["matched"],
        0
    );
    let mut item = row("mut", status("ready"), false, false);
    item.observation.change = Change::Update;
    item.observation.revision = "r1".into();
    item.observation.supersedes = Some("r0".into());
    f.append(vec![item.clone()]);
    assert_eq!(
        f.search(current(), Value::Null)["result"]["basis"]["matched"],
        1
    );
    item.observation.fields.clear();
    item.observation.change = Change::Retraction;
    item.observation.revision = "r2".into();
    item.observation.supersedes = Some("r1".into());
    f.append(vec![item.clone()]);
    assert_eq!(
        f.search(current(), Value::Null)["result"]["basis"]["matched"],
        0
    );
    item.observation
        .fields
        .insert("status".into(), status("ready"));
    item.observation.change = Change::Initial;
    item.observation.revision = "r3".into();
    item.observation.supersedes = None;
    f.append(vec![item]);
    assert_eq!(
        f.search(current(), Value::Null)["result"]["basis"]["matched"],
        1
    );
}

fn reader_request(command: &str, filtered: bool) -> Value {
    let filter = if filtered {
        json!({"eq":["status","ready"]})
    } else {
        Value::Null
    };
    match command {
        "around" => {
            json!({"from":{"object_type":"record","where":filter},"path":["next"],"limit":1000})
        }
        "aggregate" => {
            json!({"object_type":"record","where":filter,"group_by":["status"],"metrics":["count"]})
        }
        _ => json!({"view":if filtered {"ready_records"} else {"all_records"}}),
    }
}
fn reader_text(f: &Fixture, command: &str, filtered: bool) -> String {
    let out = ont::run(
        &[
            "--store".into(),
            f.path().display().to_string(),
            "--now".into(),
            "10".into(),
            command.into(),
        ],
        reader_request(command, filtered).to_string().as_bytes(),
        0,
        0,
    );
    assert!(out.stderr.is_empty(), "{}", out.stderr);
    out.stdout
}
fn reader_parity(command: &str) {
    let large = {
        let f = Fixture::new();
        let mut rows: Vec<_> = (0..10001)
            .map(|i| row(&format!("z-{i:05}"), status("superseded"), false, false))
            .collect();
        rows.extend((0..201).map(|i| row(&format!("a-{i:05}"), status("ready"), false, false)));
        rows.extend(
            (0..10001).map(|i| row(&format!("hidden-{i:05}"), status("ready"), true, true)),
        );
        f.append(rows);
        f
    };
    let small = Fixture::new();
    small.append(
        (0..201)
            .map(|i| row(&format!("a-{i:05}"), status("ready"), false, false))
            .collect(),
    );
    let expected = reader_text(&small, command, true);
    let answer: Value = serde_json::from_str(&expected).unwrap();
    assert_eq!(answer["status"], "ok", "{answer}");
    assert_eq!(reader_text(&large, command, true), expected);
    let raw: Value = serde_json::from_str(&reader_text(&large, command, false)).unwrap();
    if command == "aggregate" {
        assert_eq!(ont::aggregate::SCAN_LIMIT, 40_000);
        assert_eq!(raw["status"], "ok", "{raw}");
        assert_eq!(raw["result"]["basis"]["scanned"], 10_202);
        let ctx = ont::Context::new(large.path(), 10);
        let req = reader_request(command, false).to_string();
        let Err(ont::Failure::Refused(r)) = ont::aggregate::aggregate_sql_with_limit(
            &ctx,
            req.as_bytes(),
            &large.path(),
            ont::search::SCAN_LIMIT,
        ) else {
            panic!("expected result_too_large at search::SCAN_LIMIT");
        };
        assert_eq!(r.code, "result_too_large");
    } else {
        assert_eq!(ont::search::SCAN_LIMIT, 10_000);
        assert_eq!(raw["code"], "result_too_large", "{raw}");
    }
    if command == "render" {
        assert_eq!(answer["rows"], 201);
    } else {
        assert_eq!(answer["result"]["basis"]["scanned"], 201);
    }
}
#[test]
fn around_candidates_match_small_store_and_keep_raw_bound() {
    // spec: specs/ont/read.md#R4
    // spec: specs/ont/read.md#R71
    reader_parity("around");
}
#[test]
fn aggregate_candidates_match_small_store_and_keep_raw_bound() {
    // spec: specs/ont/read.md#R4
    reader_parity("aggregate");
}
#[test]
fn render_candidates_match_small_store_and_keep_raw_bound() {
    // spec: specs/ont/read.md#R4
    // spec: specs/ont/read.md#R5
    // spec: specs/ont/read.md#R9
    // spec: specs/ont/render.md#R9
    // spec: specs/ont/render.md#R29
    reader_parity("render");
}
