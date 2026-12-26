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
    fn new(v1: &Value) -> Self {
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
            .install_schema(v1.to_string().as_bytes(), &ont_sql::Install::default())
            .unwrap();
        f
    }
    fn path(&self) -> PathBuf {
        self.0.join("sql")
    }
    fn append_edits(&self, edits: Vec<ont_sql::Edit>) {
        let mut store = ont_sql::Store::open(&self.path()).unwrap();
        store
            .write("test", |w| {
                for e in &edits {
                    w.append(e)?;
                }
                Ok(())
            })
            .unwrap();
    }
    fn append(&self, rows: Vec<Row>) {
        self.append_edits(
            rows.into_iter()
                .map(|r| ont_sql::Edit {
                    object_type: r.id.object_type,
                    key: r.id.native_key,
                    scope: r.scope,
                    observation: r.observation,
                    ingested_at: 1,
                })
                .collect(),
        );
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
            let f = Fixture::new(&schema(1));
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
    let f = Fixture::new(&schema(1));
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
        let small = Fixture::new(&schema(1));
        small.append(kept.clone());
        let large = Fixture::new(&schema(1));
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
    let f = Fixture::new(&schema(1));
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
        // A used property beside the condition counts too, except `b` has
        // `extra = "y"` which is definitely false under R6 narrowing.
        (
            json!({"all":[{"eq":["extra","x"]},{"eq":["status",1]}]}),
            vec!["c"],
            2,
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
    let f = Fixture::new(&schema(1));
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
    let f = Fixture::new(&schema(1));
    f.append(vec![
        row("a", status("superseded"), false, false),
        row("b", status("ready"), false, false),
    ]);
    let filter = json!({"all":[{"eq":["status","ready"]},{"eq":["extra","x"]}]});
    let ans = f.search(filter, Value::Null);
    // `extra` is optional and absent on Ontology-owned `b` (null by R11), so
    // `eq["extra","x"]` is definitely false under R6 narrowing and `b` is dropped.
    assert_eq!(ans["result"]["basis"]["scanned"], 0);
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
    let clean = Fixture::new(&schema(1));
    clean.append(vec![row("visible", status("ready"), false, false)]);
    let expected = clean.search(current(), Value::Null).to_string();
    for count in [512, 1024, 2048] {
        let f = Fixture::new(&schema(1));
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
    let f = Fixture::new(&schema(1));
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
        let f = Fixture::new(&schema(1));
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
    let small = Fixture::new(&schema(1));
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

// --- Narrow search tests (`specs/ont/read-sql.md` R5, R6, R32, R46) ---

fn narrow_scope(tenant: &str) -> Scope {
    Scope::domain(
        ont_core::Namespace {
            instance: "test".into(),
            account: "root".into(),
        },
        "test",
        BTreeMap::from([("tenant".into(), tenant.into())]),
    )
    .unwrap()
}

fn narrow_src_scope() -> Scope {
    Scope::domain(
        ont_core::Namespace {
            instance: "test".into(),
            account: "root".into(),
        },
        "test",
        BTreeMap::new(),
    )
    .unwrap()
}

fn narrow_edit(
    ty: &str,
    key: &str,
    scope: Scope,
    coverage: Coverage,
    fresh_until: u64,
    fields: BTreeMap<String, Knowledge>,
) -> ont_sql::Edit {
    ont_sql::Edit {
        object_type: ty.into(),
        key: key.into(),
        scope,
        observation: Observation {
            revision: format!("r-{ty}-{key}"),
            source_revision: format!("s-{ty}-{key}"),
            observed_at: 1,
            fresh_until,
            change: Change::Initial,
            supersedes: None,
            coverage,
            fields,
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
        },
        ingested_at: 1,
    }
}

fn narrow_schema(version: u64, retyped_extra: &str) -> Value {
    json!({
        "format": "ontology-schema/v1",
        "domain": "test",
        "version": version,
        "namespace": {"instance": "test", "account": "root"},
        "scope_keys": ["tenant"],
        "sources": {},
        "interfaces": {
            "routable": {
                "properties": {
                    "route": {"type": "string", "required": false},
                    "intent": {"type": {"ref": "target"}, "required": false}
                }
            }
        },
        "object_types": {
            "target": {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {"name": {"type": "string", "required": false}}
            },
            "item": {
                "owner": "ontology",
                "implements": ["routable"],
                "primary_key": {"from": "$action_id"},
                "properties": {
                    "route": {"type": "string", "required": false},
                    "intent": {"type": {"ref": "target"}, "required": false},
                    "status": {"type": "string", "required": false},
                    "rank": {"type": "integer", "required": false},
                    "flag": {"type": "boolean", "required": false},
                    "extra": {"type": retyped_extra, "required": false},
                    "p5": {"type": "string", "required": false},
                    "req": {"type": "string", "required": true}
                }
            },
            "other_item": {
                "owner": "ontology",
                "implements": ["routable"],
                "primary_key": {"from": "$action_id"},
                "properties": {
                    "route": {"type": "string", "required": false},
                    "intent": {"type": {"ref": "target"}, "required": false}
                }
            }
        },
        "link_types": {
            "intent_link": {
                "from": "item",
                "via": "intent",
                "to": "target",
                "cardinality": "many_to_one",
                "names": {"forward": "target", "reverse": "items"}
            }
        },
        "views": {
            "narrowed_view": {
                "object_type": "item",
                "order": [{"property": "status", "direction": "asc"}],
                "filter": {"all": [{"eq": ["status", "ready"]}, {"eq": ["route", "intent"]}]},
                "limit": 1000,
                "columns": [{"header": "Key", "property": "$key"}]
            }
        },
        "grants": [{
            "principal": "agent",
            "scope": {"tenant": "public"},
            "read": ["target", "item", "other_item"],
            "derive": ["target", "item", "other_item"],
            "actions": []
        }]
    })
}

fn narrow_src_schema(version: u64, retyped_extra: &str) -> Value {
    json!({
        "format": "ontology-schema/v1",
        "domain": "test",
        "version": version,
        "namespace": {"instance": "test", "account": "root"},
        "scope_keys": [],
        "sources": {
            "feed": {
                "kind": "markdown_fields",
                "glob": "/tmp/ont-narrow-unused/*/ITEM.md",
                "head_lines": 40,
                "complete_listing": true,
                "fresh_for_s": 60
            }
        },
        "object_types": {
            "src_item": {
                "owner": {"source": "feed"},
                "primary_key": {"from": "/dir"},
                "properties": {
                    "route": {"type": "string", "required": false, "from": "/fields/Route"},
                    "status": {"type": "string", "required": false, "from": "/fields/Status"},
                    "rank": {"type": "integer", "required": false, "from": "/fields/Rank"},
                    "extra": {"type": retyped_extra, "required": false, "from": "/fields/Extra"}
                }
            }
        },
        "grants": [{
            "principal": "agent",
            "scope": {},
            "read": ["src_item"],
            "derive": ["src_item"],
            "actions": []
        }]
    })
}

fn target_ref(instance: &str, account: &str, key: &str) -> Value {
    json!({
        "object_type": "target",
        "namespace": {"instance": instance, "account": account},
        "native_key": key
    })
}

#[test]
fn narrow_search_only_dropped_heads_after_limit_type_and_interface() {
    // spec: specs/ont/read-sql.md#R5
    // spec: specs/ont/read-sql.md#R6
    let f = Fixture::new(&narrow_schema(1, "string"));
    f.append_edits(vec![
        narrow_edit(
            "item",
            "a1",
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                ("route".into(), Knowledge::Value(json!("intent"))),
                (
                    "intent".into(),
                    Knowledge::Value(target_ref("test", "root", "t1")),
                ),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ),
        narrow_edit(
            "item",
            "z2_dropped",
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                ("route".into(), Knowledge::Value(json!("subject"))),
                ("intent".into(), Knowledge::Missing),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ),
        narrow_edit(
            "other_item",
            "b1_dropped",
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                ("route".into(), Knowledge::Value(json!("subject"))),
                ("intent".into(), Knowledge::Missing),
            ]),
        ),
    ]);
    let filter = json!({"all": [
        {"eq": ["intent", target_ref("test", "root", "t1")]},
        {"eq": ["route", "intent"]}
    ]});
    // Single type: only z2_dropped follows a1.
    let ans = f.ask(
        "search",
        &json!({"object_type": "item", "where": filter, "limit": 1}),
    );
    assert_eq!(ans["result"]["basis"]["matched"], 1, "{ans}");
    assert_eq!(ans["result"]["basis"]["scanned"], 1, "{ans}");
    assert!(ans["result"]["continuation"].is_null(), "{ans}");
    // Across interface: only z2_dropped (item) and b1_dropped (other_item) follow a1.
    let ians = f.ask(
        "search",
        &json!({"object_type": "routable", "where": filter, "limit": 1}),
    );
    assert_eq!(ians["result"]["basis"]["matched"], 1, "{ians}");
    assert_eq!(ians["result"]["basis"]["scanned"], 1, "{ians}");
    assert!(ians["result"]["continuation"].is_null(), "{ians}");
}

#[test]
fn narrow_search_first_scan_answers_with_range_leaf_and_continuation() {
    // spec: specs/ont/read-sql.md#R5
    // spec: specs/ont/read-sql.md#R6
    // spec: specs/ont/read-sql.md#R32
    let f = Fixture::new(&narrow_schema(1, "string"));
    let mut edits = Vec::with_capacity(10_003);
    for i in 0..=10_000 {
        edits.push(narrow_edit(
            "item",
            &format!("a-{i:05}"),
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                (
                    "intent".into(),
                    Knowledge::Value(target_ref("test", "root", "t1")),
                ),
                ("route".into(), Knowledge::Value(json!("subject"))),
                ("rank".into(), Knowledge::Value(json!(10))),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ));
    }
    edits.push(narrow_edit(
        "item",
        "m0",
        narrow_scope("public"),
        Coverage::Complete,
        100,
        BTreeMap::from([
            (
                "intent".into(),
                Knowledge::Value(target_ref("test", "root", "t1")),
            ),
            ("route".into(), Knowledge::Value(json!("intent"))),
            ("rank".into(), Knowledge::Value(json!(1))),
            ("req".into(), Knowledge::Value(json!("ok"))),
        ]),
    ));
    edits.push(narrow_edit(
        "item",
        "m1",
        narrow_scope("public"),
        Coverage::Complete,
        100,
        BTreeMap::from([
            (
                "intent".into(),
                Knowledge::Value(target_ref("test", "root", "t1")),
            ),
            ("route".into(), Knowledge::Value(json!("intent"))),
            ("rank".into(), Knowledge::Value(json!(10))),
            ("req".into(), Knowledge::Value(json!("ok"))),
        ]),
    ));
    f.append_edits(edits);
    let filter = json!({"all": [
        {"eq": ["intent", target_ref("test", "root", "t1")]},
        {"eq": ["route", "intent"]},
        {"lt": ["rank", 5]}
    ]});
    // Without R6 narrowing, the first scan has 10,003 candidates (>10,000) and
    // falls back to R32's second scan, which drops all a-* heads and m1 (rank=10),
    // answering scanned=1 and continuation=null. With R6 narrowing, the 10,001 a-*
    // heads are dropped in the first scan, leaving m0 and m1, so the first scan
    // answers directly with scanned=2 and a continuation on limit=1 whose next
    // page is empty (m1).
    let ans = f.ask(
        "search",
        &json!({"object_type": "item", "where": filter, "limit": 10}),
    );
    assert_eq!(ans["status"], "ok", "{ans}");
    assert_eq!(
        ans["result"]["objects"][0]["id"]["native_key"], "m0",
        "{ans}"
    );
    assert_eq!(ans["result"]["basis"]["matched"], 1, "{ans}");
    assert_eq!(ans["result"]["basis"]["scanned"], 2, "{ans}");
    assert_eq!(ans["result"]["basis"]["qualified"], true, "{ans}");
    assert!(ans["result"]["continuation"].is_null(), "{ans}");

    let paged = f.ask(
        "search",
        &json!({"object_type": "item", "where": filter, "limit": 1}),
    );
    assert_eq!(paged["status"], "ok", "{paged}");
    assert_eq!(
        paged["result"]["objects"][0]["id"]["native_key"], "m0",
        "{paged}"
    );
    assert_eq!(paged["result"]["basis"]["matched"], 1, "{paged}");
    assert_eq!(paged["result"]["basis"]["qualified"], true, "{paged}");
    let tok = paged["result"]["continuation"]
        .as_str()
        .expect("m1 follows m0 as a first-scan candidate");
    let tail = f.ask(
        "search",
        &json!({"object_type": "item", "where": filter, "limit": 1, "continuation": tok}),
    );
    assert_eq!(tail["status"], "ok", "{tail}");
    assert_eq!(tail["result"]["objects"], json!([]), "{tail}");
    assert_eq!(tail["result"]["basis"]["matched"], 0, "{tail}");
    assert_eq!(tail["result"]["basis"]["scanned"], 1, "{tail}");
    assert!(tail["result"]["continuation"].is_null(), "{tail}");
}

#[test]
fn narrow_search_explicit_missing_first_leaf_answers_with_range_leaf() {
    // spec: specs/ont/read-sql.md#R5
    // spec: specs/ont/read-sql.md#R6
    // spec: specs/ont/read-sql.md#R32
    let f = Fixture::new(&narrow_schema(1, "string"));
    let mut edits = vec![
        narrow_edit(
            "item",
            "a0_match",
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                (
                    "intent".into(),
                    Knowledge::Value(target_ref("test", "root", "t1")),
                ),
                ("route".into(), Knowledge::Value(json!("intent"))),
                ("rank".into(), Knowledge::Value(json!(1))),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ),
        narrow_edit(
            "item",
            "a1_range_fail",
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                (
                    "intent".into(),
                    Knowledge::Value(target_ref("test", "root", "t1")),
                ),
                ("route".into(), Knowledge::Value(json!("intent"))),
                ("rank".into(), Knowledge::Value(json!(10))),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ),
    ];
    for i in 0..10_000 {
        edits.push(narrow_edit(
            "item",
            &format!("z-{i:05}"),
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                ("intent".into(), Knowledge::Missing),
                ("route".into(), Knowledge::Value(json!("subject"))),
                ("rank".into(), Knowledge::Value(json!(10))),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ));
    }
    f.append_edits(edits);
    let filter = json!({"all": [
        {"eq": ["intent", target_ref("test", "root", "t1")]},
        {"eq": ["route", "intent"]},
        {"lt": ["rank", 5]}
    ]});
    // Without R6 narrowing, explicit missing `intent` keeps all 10,000 z-* heads
    // in both the first scan and R32's second scan, so limit=10 refuses
    // `result_too_large` (10,002 > 10,000); limit=1 already returned a
    // continuation from the first scan at `a0_match`. With R6 narrowing,
    // route="subject" drops the z-* heads in the first scan, leaving a0_match
    // and a1_range_fail.
    let ans = f.ask(
        "search",
        &json!({"object_type": "item", "where": filter, "limit": 10}),
    );
    assert_eq!(ans["status"], "ok", "{ans}");
    assert_eq!(ans["result"]["basis"]["matched"], 1, "{ans}");
    assert_eq!(ans["result"]["basis"]["scanned"], 2, "{ans}");
    let paged = f.ask(
        "search",
        &json!({"object_type": "item", "where": filter, "limit": 1}),
    );
    assert_eq!(paged["result"]["basis"]["matched"], 1, "{paged}");
    assert!(paged["result"]["continuation"].is_string(), "{paged}");
}

#[test]
fn narrow_search_named_edge_cases() {
    // spec: specs/ont/read-sql.md#R5
    // spec: specs/ont/read-sql.md#R6
    // spec: specs/ont/read-sql.md#R46
    // spec: specs/ont/read-sql.md#R47
    let ref_t1 = target_ref("test", "root", "t1");
    let ref_other_ns = target_ref("other", "root", "t1");
    // Rewrite k2_other_ns (different namespace) and k3_other_type (different
    // object_type) directly in SQLite to simulate refs sharing native_key "t1".
    let ref_other_type = json!({
        "object_type": "item",
        "namespace": {"instance": "test", "account": "root"},
        "native_key": "t1"
    });
    let f = Fixture::new(&narrow_schema(1, "string"));
    f.append_edits(vec![
        narrow_edit(
            "item",
            "k1_match",
            narrow_scope("public"),
            Coverage::Complete,
            10, // fresh_until == now (fresh!)
            BTreeMap::from([
                ("intent".into(), Knowledge::Value(ref_t1.clone())),
                ("route".into(), Knowledge::Value(json!("intent"))),
                ("status".into(), Knowledge::Value(json!("open"))),
                ("rank".into(), Knowledge::Value(json!(7))),
                ("flag".into(), Knowledge::Value(json!(true))),
                ("extra".into(), Knowledge::Value(json!("x"))),
                ("p5".into(), Knowledge::Value(json!("five"))),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ),
        narrow_edit(
            "item",
            "k2_other_ns",
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                ("intent".into(), Knowledge::Value(ref_t1.clone())),
                ("route".into(), Knowledge::Value(json!("intent"))),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ),
        narrow_edit(
            "item",
            "k3_other_type",
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                ("intent".into(), Knowledge::Value(ref_t1.clone())),
                ("route".into(), Knowledge::Value(json!("intent"))),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ),
        narrow_edit(
            "item",
            "k4_ruled_out_by_p5",
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                ("intent".into(), Knowledge::Value(ref_t1.clone())),
                ("route".into(), Knowledge::Value(json!("intent"))),
                ("status".into(), Knowledge::Value(json!("open"))),
                ("rank".into(), Knowledge::Value(json!(7))),
                ("flag".into(), Knowledge::Value(json!(true))),
                ("extra".into(), Knowledge::Value(json!("x"))),
                ("p5".into(), Knowledge::Value(json!("WRONG"))),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ),
        narrow_edit(
            "item",
            "k5_absent_opt",
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                ("intent".into(), Knowledge::Missing),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ),
        narrow_edit(
            "item",
            "k6_hidden",
            narrow_scope("private"),
            Coverage::Complete,
            1, // stale, missing, private
            BTreeMap::from([
                ("intent".into(), Knowledge::Missing),
                ("req".into(), Knowledge::Missing),
            ]),
        ),
        narrow_edit(
            "item",
            "k7_u64_other",
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                ("intent".into(), Knowledge::Missing),
                ("rank".into(), Knowledge::Value(json!(5))),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ),
    ]);
    let f_src = Fixture::new(&narrow_src_schema(1, "string"));
    f_src.append_edits(vec![narrow_edit(
        "src_item",
        "s1_absent_source",
        narrow_src_scope(),
        Coverage::Complete,
        100,
        BTreeMap::new(),
    )]);
    // Rewrite k2_other_ns and k3_other_type stored `intent` directly in SQLite.
    {
        let conn = ont_sql::rusqlite::Connection::open(f.path().join("test.sqlite")).unwrap();
        for (key, bad_ref) in [
            ("k2_other_ns", ref_other_ns),
            ("k3_other_type", ref_other_type),
        ] {
            let fields = json!({
                "intent": {"kind": "value", "value": bad_ref},
                "route": {"kind": "value", "value": "intent"},
                "req": {"kind": "value", "value": "ok"}
            })
            .to_string();
            conn.execute(
                "UPDATE heads SET fields = ?1 WHERE type = 'item' AND key = ?2",
                [fields, key.to_string()],
            )
            .unwrap();
        }
    }

    // Refs with same native_key and different namespace or object_type are dropped.
    let ans = f.ask(
        "search",
        &json!({"object_type": "item", "where": {"eq": ["intent", ref_t1]}}),
    );
    assert_eq!(ans["result"]["basis"]["matched"], 2, "{ans}"); // k1_match, k4_ruled_out_by_p5
    // k5_absent_opt (intent=Missing, kept) + k7_u64_other (intent=Missing, kept) + k1 + k4 = 4;
    // k2_other_ns and k3_other_type are dropped; k6_hidden is hidden.
    assert_eq!(ans["result"]["basis"]["scanned"], 4, "{ans}");

    // Empty `in` drops every fresh complete head with declared type or R11 null,
    // and keeps source-owned absent.
    let ans = f.ask(
        "search",
        &json!({"object_type": "item", "where": {"in": ["route", []]}}),
    );
    assert_eq!(ans["result"]["basis"]["matched"], 0, "{ans}");
    assert_eq!(ans["result"]["basis"]["scanned"], 0, "{ans}");
    let sans = f_src.ask(
        "search",
        &json!({"object_type": "src_item", "where": {"in": ["route", []]}}),
    );
    assert_eq!(sans["result"]["basis"]["matched"], 0, "{sans}");
    assert_eq!(sans["result"]["basis"]["scanned"], 1, "{sans}");

    // Two leaves on one property: impossible conjunction drops every fresh complete string head.
    let ans = f.ask(
        "search",
        &json!({"object_type": "item", "where": {"all": [
            {"eq": ["route", "intent"]},
            {"eq": ["route", "subject"]}
        ]}}),
    );
    assert_eq!(ans["result"]["basis"]["matched"], 0, "{ans}");
    assert_eq!(ans["result"]["basis"]["scanned"], 0, "{ans}");

    // More than 4 leaves: 5th leaf (p5) still drops k4_ruled_out_by_p5.
    let ans = f.ask(
        "search",
        &json!({"object_type": "item", "where": {"all": [
            {"eq": ["intent", ref_t1]},
            {"eq": ["route", "intent"]},
            {"eq": ["status", "open"]},
            {"eq": ["rank", 7]},
            {"eq": ["p5", "five"]}
        ]}}),
    );
    assert_eq!(ans["result"]["basis"]["matched"], 1, "{ans}");
    assert_eq!(ans["result"]["basis"]["scanned"], 1, "{ans}");

    // u64 value above i64::MAX: k7_u64_other (rank=5, integer) is dropped.
    let ans = f.ask(
        "search",
        &json!({"object_type": "item", "where": {"eq": ["rank", u64::MAX]}}),
    );
    assert_eq!(ans["result"]["basis"]["matched"], 0, "{ans}");
    assert_eq!(ans["result"]["basis"]["scanned"], 0, "{ans}");

    // `$key` beside other leaves keeps `$key` fast path (no narrowing of other leaves).
    let ans = f.ask(
        "search",
        &json!({"object_type": "item", "where": {"all": [
            {"eq": ["route", "intent"]},
            {"eq": ["$key", "k2_other_ns"]},
            {"eq": ["intent", ref_t1]}
        ]}}),
    );
    assert_eq!(ans["result"]["basis"]["matched"], 0, "{ans}");
    assert_eq!(ans["result"]["basis"]["scanned"], 1, "{ans}");

    // Empty `in` keeps a head whose property is explicitly missing.
    f.append_edits(vec![narrow_edit(
        "item",
        "k8_missing_route",
        narrow_scope("public"),
        Coverage::Complete,
        100,
        BTreeMap::from([
            ("route".into(), Knowledge::Missing),
            ("req".into(), Knowledge::Value(json!("ok"))),
        ]),
    )]);
    let ans = f.ask(
        "search",
        &json!({"object_type": "item", "where": {"in": ["route", []]}}),
    );
    assert_eq!(ans["result"]["basis"]["matched"], 0, "{ans}");
    assert_eq!(ans["result"]["basis"]["scanned"], 1, "{ans}");
    assert_eq!(ans["result"]["basis"]["unresolved_excluded"], 1, "{ans}");
    assert_eq!(ans["result"]["basis"]["qualified"], false, "{ans}");
}

#[test]
fn narrow_search_leaves_around_aggregate_render_unchanged() {
    // spec: specs/ont/read-sql.md#R6
    // spec: specs/ont/read.md#R32
    let f = Fixture::new(&narrow_schema(1, "string"));
    f.append_edits(vec![
        narrow_edit(
            "item",
            "m1",
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                ("status".into(), Knowledge::Value(json!("ready"))),
                ("route".into(), Knowledge::Value(json!("intent"))),
                (
                    "intent".into(),
                    Knowledge::Value(target_ref("test", "root", "t1")),
                ),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ),
        narrow_edit(
            "item",
            "m2_unknown_first_false_second",
            narrow_scope("public"),
            Coverage::Complete,
            100,
            BTreeMap::from([
                ("status".into(), Knowledge::Missing),
                ("route".into(), Knowledge::Value(json!("subject"))),
                ("intent".into(), Knowledge::Missing),
                ("req".into(), Knowledge::Value(json!("ok"))),
            ]),
        ),
    ]);
    let filter = json!({"all": [{"eq": ["status", "ready"]}, {"eq": ["route", "intent"]}]});
    let s = f.ask("search", &json!({"object_type": "item", "where": filter}));
    assert_eq!(s["result"]["basis"]["scanned"], 1, "{s}");
    assert_eq!(s["result"]["basis"]["matched"], 1, "{s}");
    assert_eq!(s["result"]["basis"]["qualified"], true, "{s}");

    let agg = f.ask(
        "aggregate",
        &json!({"object_type": "item", "where": filter, "metrics": ["count"]}),
    );
    assert_eq!(agg["result"]["basis"]["scanned"], 2, "{agg}");

    let around = f.ask(
        "around",
        &json!({"from": {"object_type": "item", "where": filter}, "path": ["target"]}),
    );
    assert_eq!(around["result"]["basis"]["scanned"], 2, "{around}");

    // For render, 10,000 heads with status=Missing and route=subject are ruled
    // out by the necessary second leaf, so render succeeds with the exact same
    // markdown as a store without those heads.
    let f_empty = Fixture::new(&narrow_schema(1, "string"));
    let r_empty = f_empty.ask("render", &json!({"view": "narrowed_view"}));
    assert_eq!(r_empty["status"], "ok", "{r_empty}");

    let f_render = Fixture::new(&narrow_schema(1, "string"));
    let edits: Vec<_> = (0..10_001)
        .map(|i| {
            narrow_edit(
                "item",
                &format!("r-{i:05}"),
                narrow_scope("public"),
                Coverage::Complete,
                100,
                BTreeMap::from([
                    ("status".into(), Knowledge::Missing),
                    ("route".into(), Knowledge::Value(json!("subject"))),
                    ("req".into(), Knowledge::Value(json!("ok"))),
                ]),
            )
        })
        .collect();
    f_render.append_edits(edits);
    let r = f_render.ask("render", &json!({"view": "narrowed_view"}));
    assert_eq!(r["status"], "ok", "{r}");
    assert_eq!(r["markdown"], r_empty["markdown"], "{r}");
    // Search on the exact same store answers with scanned=0.
    let s = f_render.ask("search", &json!({"object_type": "item", "where": filter}));
    assert_eq!(s["status"], "ok", "{s}");
    assert_eq!(s["result"]["basis"]["scanned"], 0, "{s}");
}

// Simple deterministic PRNG for property tests (no new dependencies).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn pick(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }
}

/// Independent 3-valued oracle for the narrow-search property test.
fn oracle_eval(
    f: &Value,
    fields: &BTreeMap<String, Knowledge>,
    ontology_owned: bool,
    optional_props: &[&str],
    key: &str,
) -> Option<bool> {
    let val_of = |p: &str| -> (Option<Value>, bool) {
        if p == "$key" {
            return (Some(Value::String(key.to_string())), false);
        }
        match fields.get(p) {
            Some(Knowledge::Value(v)) => (Some(v.clone()), false),
            Some(_) => (None, false),
            None => (None, ontology_owned && optional_props.contains(&p)),
        }
    };
    let obj = f.as_object().unwrap();
    if let Some(arr) = obj.get("all") {
        let mut acc = Some(true);
        for c in arr.as_array().unwrap() {
            match oracle_eval(c, fields, ontology_owned, optional_props, key) {
                Some(false) => return Some(false),
                None => acc = None,
                Some(true) => {}
            }
        }
        return acc;
    }
    if let Some(arr) = obj.get("any") {
        let mut acc = Some(false);
        for c in arr.as_array().unwrap() {
            match oracle_eval(c, fields, ontology_owned, optional_props, key) {
                Some(true) => return Some(true),
                None => acc = None,
                Some(false) => {}
            }
        }
        return acc;
    }
    if let Some(arr) = obj.get("none") {
        let mut acc = Some(false);
        for c in arr.as_array().unwrap() {
            match oracle_eval(c, fields, ontology_owned, optional_props, key) {
                Some(true) => return Some(false),
                None => acc = None,
                Some(false) => {}
            }
        }
        return acc.map(|b| !b);
    }
    if let Some(p) = obj.get("unresolved").and_then(Value::as_str) {
        let (v, is_null) = val_of(p);
        return Some(is_null || v.is_none());
    }
    let cmp_num_or_str = |a: &Value, b: &Value| -> Option<std::cmp::Ordering> {
        match (a, b) {
            (Value::Number(x), Value::Number(y)) => {
                let wx = x
                    .as_i64()
                    .map(i128::from)
                    .or_else(|| x.as_u64().map(i128::from))?;
                let wy = y
                    .as_i64()
                    .map(i128::from)
                    .or_else(|| y.as_u64().map(i128::from))?;
                Some(wx.cmp(&wy))
            }
            (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
            _ => None,
        }
    };
    if let Some(pair) = obj.get("eq").and_then(Value::as_array) {
        let (v, is_null) = val_of(pair[0].as_str().unwrap());
        return if is_null {
            Some(false)
        } else {
            v.map(|have| have == pair[1])
        };
    }
    if let Some(pair) = obj.get("ne").and_then(Value::as_array) {
        let (v, is_null) = val_of(pair[0].as_str().unwrap());
        return if is_null {
            Some(true)
        } else {
            v.map(|have| have != pair[1])
        };
    }
    if let Some(pair) = obj.get("in").and_then(Value::as_array) {
        let (v, is_null) = val_of(pair[0].as_str().unwrap());
        let vs = pair[1].as_array().unwrap();
        return if is_null {
            Some(false)
        } else {
            v.map(|have| vs.contains(&have))
        };
    }
    if let Some(pair) = obj.get("lt").and_then(Value::as_array) {
        let (v, is_null) = val_of(pair[0].as_str().unwrap());
        return if is_null {
            Some(false)
        } else {
            v.map(|have| cmp_num_or_str(&have, &pair[1]) == Some(std::cmp::Ordering::Less))
        };
    }
    if let Some(pair) = obj.get("gt").and_then(Value::as_array) {
        let (v, is_null) = val_of(pair[0].as_str().unwrap());
        return if is_null {
            Some(false)
        } else {
            v.map(|have| cmp_num_or_str(&have, &pair[1]) == Some(std::cmp::Ordering::Greater))
        };
    }
    panic!("unexpected filter: {f}");
}

fn oracle_declared_type(prop: &str) -> &'static str {
    match prop {
        "intent" => "object",
        "rank" => "number",
        "flag" => "boolean",
        _ => "string",
    }
}

fn oracle_json_type(v: &Value) -> &'static str {
    match v {
        Value::Object(_) => "object",
        Value::Array(_) => "array",
        Value::String(_) => "string",
        Value::Number(_) => "number",
        Value::Bool(_) => "boolean",
        Value::Null => "null",
    }
}

fn oracle_necessary_leaves(f: &Value, out: &mut Vec<(String, Vec<Value>)>) {
    let obj = f.as_object().unwrap();
    if let Some(arr) = obj.get("all") {
        for c in arr.as_array().unwrap() {
            oracle_necessary_leaves(c, out);
        }
    } else if let Some(pair) = obj.get("eq").and_then(Value::as_array) {
        let p = pair[0].as_str().unwrap();
        if p != "$key" {
            out.push((p.to_string(), vec![pair[1].clone()]));
        }
    } else if let Some(pair) = obj.get("in").and_then(Value::as_array) {
        let p = pair[0].as_str().unwrap();
        if p != "$key" {
            out.push((p.to_string(), pair[1].as_array().unwrap().clone()));
        }
    }
}

fn oracle_key_values(f: &Value) -> Option<Vec<String>> {
    let obj = f.as_object().unwrap();
    if let Some(arr) = obj.get("all") {
        arr.as_array().unwrap().iter().find_map(oracle_key_values)
    } else if let Some(pair) = obj.get("eq").and_then(Value::as_array)
        && pair[0].as_str() == Some("$key")
    {
        Some(vec![pair[1].as_str().unwrap().to_string()])
    } else if let Some(pair) = obj.get("in").and_then(Value::as_array)
        && pair[0].as_str() == Some("$key")
    {
        Some(
            pair[1]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect(),
        )
    } else {
        None
    }
}

fn oracle_comparison_props(f: &Value, out: &mut Vec<String>) {
    let obj = f.as_object().unwrap();
    for k in ["all", "any", "none"] {
        if let Some(arr) = obj.get(k) {
            for c in arr.as_array().unwrap() {
                oracle_comparison_props(c, out);
            }
            return;
        }
    }
    for k in ["eq", "ne", "in", "lt", "gt"] {
        if let Some(pair) = obj.get(k).and_then(Value::as_array) {
            let p = pair[0].as_str().unwrap();
            if p != "$key" && !out.iter().any(|x| x == p) {
                out.push(p.to_string());
            }
            return;
        }
    }
}

fn random_filter(rng: &mut Rng, depth: usize, ontology_owned: bool) -> Value {
    if depth == 0 || (depth < 3 && rng.pick(3) == 0) {
        let props: &[&str] = if ontology_owned {
            &[
                "route", "intent", "status", "rank", "flag", "extra", "req", "$key",
            ]
        } else {
            &["route", "status", "rank", "extra", "$key"]
        };
        let p = props[rng.pick(props.len())];
        let val = |rng: &mut Rng, p: &str| match p {
            "intent" => match rng.pick(3) {
                0 => target_ref("test", "root", "t1"),
                1 => target_ref("test", "root", "t2"),
                _ => target_ref("other", "root", "t1"),
            },
            "rank" => match rng.pick(4) {
                0 => json!(1),
                1 => json!(5),
                2 => json!(-3),
                _ => json!(u64::MAX),
            },
            "flag" => json!(rng.pick(2) == 0),
            "route" => json!(["intent", "subject", "aside"][rng.pick(3)]),
            "status" => json!(["open", "closed", "ready"][rng.pick(3)]),
            "extra" => json!(["x", "y"][rng.pick(2)]),
            "req" => json!(["ok", "no"][rng.pick(2)]),
            _ => json!(format!("h{:02}", rng.pick(24))),
        };
        return match rng.pick(7) {
            0 => json!({"eq": [p, val(rng, p)]}),
            1 => json!({"ne": [p, val(rng, p)]}),
            2 => {
                let n = rng.pick(4); // includes empty `in`!
                let vs: Vec<Value> = (0..n).map(|_| val(rng, p)).collect();
                json!({"in": [p, vs]})
            }
            3 if matches!(p, "rank" | "route" | "status" | "extra" | "req" | "$key") => {
                json!({"lt": [p, val(rng, p)]})
            }
            4 if matches!(p, "rank" | "route" | "status" | "extra" | "req" | "$key") => {
                json!({"gt": [p, val(rng, p)]})
            }
            5 if p != "$key" => json!({"unresolved": p}),
            _ => json!({"eq": [p, val(rng, p)]}),
        };
    }
    let op = ["all", "any", "none"][rng.pick(3)];
    let n = 1 + rng.pick(3);
    let children: Vec<Value> = (0..n)
        .map(|_| random_filter(rng, depth - 1, ontology_owned))
        .collect();
    json!({op: children})
}

fn random_knowledge(rng: &mut Rng, prop: &str) -> Option<Knowledge> {
    match rng.pick(12) {
        0 => None, // absent
        1 => Some(Knowledge::Missing),
        2 => Some(Knowledge::Null),
        3 => Some(Knowledge::Blank),
        4 => Some(Knowledge::Unknown),
        5 => Some(Knowledge::NotPerformed),
        _ => Some(Knowledge::Value(match prop {
            "intent" => match rng.pick(3) {
                0 => target_ref("test", "root", "t1"),
                1 => target_ref("test", "root", "t2"),
                _ => target_ref("test", "root", "t3"),
            },
            "rank" => match rng.pick(4) {
                0 => json!(1),
                1 => json!(5),
                2 => json!(-3),
                _ => json!(u64::MAX),
            },
            "flag" => json!(rng.pick(2) == 0),
            "route" => json!(["intent", "subject", "aside"][rng.pick(3)]),
            "status" => json!(["open", "closed", "ready"][rng.pick(3)]),
            "extra" => json!(["x", "y"][rng.pick(2)]),
            "req" => json!(["ok", "no"][rng.pick(2)]),
            _ => json!("x"),
        })),
    }
}

#[test]
fn narrow_search_property_matches_oracle_on_sqlite() {
    // spec: specs/ont/read-sql.md#R5
    // spec: specs/ont/read-sql.md#R6
    let mut rng = Rng(0x2026_1226_CAFE_BABE);
    // Install v1 with `extra` as integer, write some heads with wrong-type `extra`,
    // then upgrade to v2 with `extra` as string.
    let f = Fixture::new(&narrow_schema(1, "integer"));
    let mut v1_edits = Vec::new();
    type OracleHead = (String, Coverage, u64, BTreeMap<String, Knowledge>);
    let mut model: BTreeMap<(String, String), OracleHead> = BTreeMap::new();
    for i in 0..8usize {
        let key = format!("h{i:02}");
        let tenant = if i == 7 { "private" } else { "public" };
        let cov = if i.is_multiple_of(3) {
            Coverage::Partial
        } else {
            Coverage::Complete
        };
        let fresh = [9u64, 10, 11][i % 3];
        let fields = BTreeMap::from([
            (
                "route".into(),
                Knowledge::Value(json!(["intent", "subject"][i % 2])),
            ),
            ("extra".into(), Knowledge::Value(json!(i as i64))),
            ("req".into(), Knowledge::Value(json!("ok"))),
        ]);
        v1_edits.push(narrow_edit(
            "item",
            &key,
            narrow_scope(tenant),
            cov.clone(),
            fresh,
            fields.clone(),
        ));
        model.insert(("item".into(), key), (tenant.into(), cov, fresh, fields));
    }
    f.append_edits(v1_edits);
    f.install(&narrow_schema(2, "string"));

    let mut v2_edits = Vec::new();
    for i in 8..28 {
        let key = format!("h{i:02}");
        let tenant = if rng.pick(6) == 0 {
            "private"
        } else {
            "public"
        };
        let cov = if rng.pick(4) == 0 {
            Coverage::Partial
        } else {
            Coverage::Complete
        };
        let fresh = [9u64, 10, 11][rng.pick(3)];
        let mut fields = BTreeMap::new();
        for p in &["route", "intent", "status", "rank", "flag", "extra", "req"] {
            if let Some(k) = random_knowledge(&mut rng, p) {
                fields.insert((*p).to_string(), k);
            } else if *p == "req" {
                fields.insert((*p).to_string(), Knowledge::Missing);
            }
        }
        v2_edits.push(narrow_edit(
            "item",
            &key,
            narrow_scope(tenant),
            cov.clone(),
            fresh,
            fields.clone(),
        ));
        model.insert(("item".into(), key), (tenant.into(), cov, fresh, fields));
    }
    f.append_edits(v2_edits);

    let f_src = Fixture::new(&narrow_src_schema(1, "integer"));
    let mut src_v1 = Vec::new();
    for i in 0..4usize {
        let key = format!("h{i:02}");
        let cov = if i.is_multiple_of(2) {
            Coverage::Partial
        } else {
            Coverage::Complete
        };
        let fresh = [9u64, 10, 11][i % 3];
        let fields = BTreeMap::from([
            (
                "route".into(),
                Knowledge::Value(json!(["intent", "subject"][i % 2])),
            ),
            ("extra".into(), Knowledge::Value(json!(i as i64))),
        ]);
        src_v1.push(narrow_edit(
            "src_item",
            &key,
            narrow_src_scope(),
            cov.clone(),
            fresh,
            fields.clone(),
        ));
        model.insert(
            ("src_item".into(), key),
            ("public".into(), cov, fresh, fields),
        );
    }
    f_src.append_edits(src_v1);
    f_src.install(&narrow_src_schema(2, "string"));
    let mut src_v2 = Vec::new();
    for i in 4..24 {
        let key = format!("h{i:02}");
        let cov = if rng.pick(4) == 0 {
            Coverage::Partial
        } else {
            Coverage::Complete
        };
        let fresh = [9u64, 10, 11][rng.pick(3)];
        let mut fields = BTreeMap::new();
        for p in &["route", "status", "rank", "extra"] {
            if let Some(k) = random_knowledge(&mut rng, p) {
                fields.insert((*p).to_string(), k);
            }
        }
        src_v2.push(narrow_edit(
            "src_item",
            &key,
            narrow_src_scope(),
            cov.clone(),
            fresh,
            fields.clone(),
        ));
        model.insert(
            ("src_item".into(), key),
            ("public".into(), cov, fresh, fields),
        );
    }
    f_src.append_edits(src_v2);

    let item_opt = ["route", "intent", "status", "rank", "flag", "extra"];
    for _ in 0..80 {
        let ontology_owned = rng.pick(2) == 0;
        let ty = if ontology_owned { "item" } else { "src_item" };
        let opt_props: &[&str] = if ontology_owned { &item_opt } else { &[] };
        let filter = random_filter(&mut rng, 3, ontology_owned);
        let mut necessary = Vec::new();
        oracle_necessary_leaves(&filter, &mut necessary);
        let key_vals = oracle_key_values(&filter);
        let mut used_props = Vec::new();
        oracle_comparison_props(&filter, &mut used_props);

        let mut want_ids = Vec::new();
        let mut want_scanned = 0u64;
        let mut want_unresolved_excluded = 0u64;
        let mut want_stale = 0u64;
        let mut want_partial = 0u64;
        let mut want_used_unresolved = false;

        for ((mty, key), (tenant, cov, fresh, fields)) in &model {
            if mty != ty || tenant != "public" {
                continue;
            }
            let is_cand = if let Some(ref kv) = key_vals {
                kv.contains(key)
            } else if necessary.is_empty() || *fresh < 10 {
                true
            } else if *cov == Coverage::Complete
                && necessary.iter().any(|(p, vs)| {
                    if !fields.contains_key(p) && ontology_owned && opt_props.contains(&p.as_str())
                    {
                        return true;
                    }
                    match fields.get(p) {
                        Some(Knowledge::Value(v)) => {
                            oracle_json_type(v) == oracle_declared_type(p) && !vs.contains(v)
                        }
                        _ => false,
                    }
                })
            {
                false
            } else {
                // Check standard R6 admission for non-dropped rows.
                let (p0, vs0) = &necessary[0];
                let hit = matches!(fields.get(p0), Some(Knowledge::Value(v)) if vs0.contains(v));
                hit || used_props.iter().any(|p| match fields.get(p) {
                    Some(Knowledge::Value(v)) => {
                        *cov != Coverage::Complete || oracle_json_type(v) != oracle_declared_type(p)
                    }
                    Some(_) => true,
                    None => !(ontology_owned && opt_props.contains(&p.as_str())),
                })
            };
            if !is_cand {
                continue;
            }
            want_scanned += 1;
            if *fresh < 10 {
                want_stale += 1;
            }
            if *cov == Coverage::Partial {
                want_partial += 1;
            }
            let verdict = oracle_eval(&filter, fields, ontology_owned, opt_props, key);
            if verdict != Some(false) {
                let all_resolved = used_props.iter().all(|p| {
                    matches!(fields.get(p), Some(Knowledge::Value(_)))
                        || (!fields.contains_key(p)
                            && ontology_owned
                            && opt_props.contains(&p.as_str()))
                });
                if !all_resolved {
                    want_used_unresolved = true;
                }
            }
            match verdict {
                Some(true) => want_ids.push(key.clone()),
                None => want_unresolved_excluded += 1,
                Some(false) => {}
            }
        }

        let target = if ontology_owned { &f } else { &f_src };
        let ans = target.ask(
            "search",
            &json!({"object_type": ty, "where": filter, "limit": 1000}),
        );
        assert_eq!(ans["status"], "ok", "{ty} {filter} {ans}");
        let got_ids: Vec<String> = ans["result"]["objects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"]["native_key"].as_str().unwrap().to_string())
            .collect();
        let basis = &ans["result"]["basis"];
        let want_qualified = want_stale == 0
            && want_partial == 0
            && want_unresolved_excluded == 0
            && !want_used_unresolved;
        assert_eq!(got_ids, want_ids, "ids {ty} {filter}");
        assert_eq!(
            basis["scanned"], want_scanned,
            "scanned {ty} {filter} {basis}"
        );
        assert_eq!(
            basis["matched"],
            want_ids.len() as u64,
            "matched {ty} {filter}"
        );
        assert_eq!(basis["stale"], want_stale, "stale {ty} {filter}");
        assert_eq!(basis["partial"], want_partial, "partial {ty} {filter}");
        assert_eq!(
            basis["unresolved_excluded"], want_unresolved_excluded,
            "unresolved_excluded {ty} {filter}"
        );
        assert_eq!(
            basis["qualified"], want_qualified,
            "qualified {ty} {filter}"
        );
    }
}
