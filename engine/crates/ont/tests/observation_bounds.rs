//! O21 observation bounds on `ont-sql`: synthetic stores only.
#![allow(clippy::unwrap_used)]
use ont_core::{Change, Coverage, Id, Knowledge, Lineage, Observation, Scope};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const BYTES: usize = 65_536;
const ITEMS: usize = 1_024;

#[derive(Clone)]
struct Row {
    id: Id,
    scope: Scope,
    observation: Observation,
}

struct Temp {
    root: PathBuf,
    schema: Value,
}
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "ont-o21-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("sql")).unwrap();
        let schema = json!({"format":"ontology-schema/v1","domain":"test","version":1,
            "namespace":{"instance":"test","account":"root"},"scope_keys":[],"value_types":{},
            "sources":{"docs":{"kind":"markdown_fields","glob":format!("{}/*.txt",root.display()),"head_lines":40,"complete_listing":true,"fresh_for_s":90}},
            "object_types":{
                "node":{"owner":"ontology","primary_key":{"from":"$action_id"},"properties":{"text":{"type":"string"},"values":{"type":{"array":"integer"},"required":false},"edges":{"type":{"array":{"ref":"node"}},"required":false}}},
                "sentinel":{"owner":"ontology","primary_key":{"from":"$action_id"},"properties":{"text":{"type":"string"}}},
                "indexed":{"owner":{"source":"docs"},"primary_key":{"from":"/path"},"properties":{"text":{"type":"string","from":"/fields/Text"}}}},
            "link_types":{"edge":{"from":"node","via":"edges","to":"node","cardinality":"many_to_many","names":{"forward":"next","reverse":"previous"}}},
            "action_types":{"write":{"parameters":{"text":{"type":"string","required":true}},"rules":[
                {"create_object":"sentinel","set":{"text":"small"}},
                {"create_object":"node","set":{"text":"$text"}}]}},
            "views":{"all_nodes":{"object_type":"node","args":[],"order":[{"property":"text","direction":"asc"}],"columns":[{"header":"Text","property":"text"}]}},
            "functions":{},"grants":[{"principal":"agent","scope":{},"read":["node","indexed","sentinel"],"derive":["node","indexed"],"actions":["write"]}]});
        let t = Self { root, schema };
        ont_sql::Store::open(&t.path())
            .unwrap()
            .install_schema(
                t.schema.to_string().as_bytes(),
                &ont_sql::Install::default(),
            )
            .unwrap();
        t
    }
    fn path(&self) -> PathBuf {
        self.root.join("sql")
    }
    fn db(&self) -> PathBuf {
        self.path().join("test.sqlite")
    }
    fn store(&self) -> ont_sql::Store {
        ont_sql::Store::open(&self.path()).unwrap()
    }
    fn cli(&self, command: &str, request: Value) -> Value {
        let mut args = vec![
            "--store".into(),
            self.path().display().to_string(),
            "--now".into(),
            "10".into(),
        ];
        args.extend(command.split_whitespace().map(str::to_string));
        let out = ont::run(&args, request.to_string().as_bytes(), 0, 0);
        serde_json::from_str(&out.stdout).unwrap()
    }
    fn put(&self, rows: &[Row]) -> Result<(), ont_sql::Refusal> {
        self.store().write("test", |w| {
            for r in rows {
                w.append(&ont_sql::Edit {
                    object_type: r.id.object_type.clone(),
                    key: r.id.native_key.clone(),
                    scope: r.scope.clone(),
                    observation: r.observation.clone(),
                    ingested_at: 10,
                })?;
            }
            Ok(())
        })
    }
    fn head_obs(&self, ty: &str, key: &str) -> Option<Observation> {
        let store = self.store();
        let snap = store.snapshot("test").unwrap();
        let head = snap.head(ty, key).unwrap()?;
        let row = snap.head_row(&head).unwrap();
        Some(Observation {
            revision: row.revision,
            source_revision: row.source_revision,
            observed_at: row.observed_at,
            fresh_until: row.fresh_until,
            change: row.change,
            supersedes: row.supersedes,
            coverage: row.coverage,
            fields: head.fields,
            lineage: row.lineage,
        })
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
fn row(key: &str, text: &str) -> Row {
    let id: Id = serde_json::from_value(json!({"object_type":"node","namespace":{"instance":"test","account":"root"},"native_key":key})).unwrap();
    Row {
        scope: Scope::domain(id.namespace.clone(), "test", BTreeMap::new()).unwrap(),
        id,
        observation: Observation {
            revision: "r0".into(),
            source_revision: "s0".into(),
            observed_at: 10,
            fresh_until: 100,
            change: Change::Initial,
            supersedes: None,
            coverage: Coverage::Complete,
            fields: BTreeMap::from([("text".into(), Knowledge::Value(json!(text)))]),
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: String::new(),
            },
        },
    }
}
fn pad(obs: &mut Observation, bytes: usize) {
    let base = serde_json::to_vec(obs).unwrap().len();
    let Knowledge::Value(Value::String(text)) = obs.fields.get_mut("text").unwrap() else {
        panic!()
    };
    text.push_str(&"x".repeat(bytes - base));
    assert_eq!(serde_json::to_vec(obs).unwrap().len(), bytes);
}

#[test]
fn ingest_exact_byte_bound_and_batch_rollback() {
    // spec: specs/ont/read.md#R10
    // spec: specs/ont/read.md#R12
    // spec: specs/ont/read.md#R13
    let t = Temp::new();
    let mut exact = row("exact", "");
    pad(&mut exact.observation, BYTES);
    t.put(&[exact]).unwrap();
    let mut big = row("large", "");
    pad(&mut big.observation, BYTES + 1);
    let e = t.put(&[row("first", "small"), big]).unwrap_err();
    assert_eq!(e.code, "observation_too_large");
    assert!(t.head_obs("node", "first").is_none());
    assert!(t.head_obs("node", "large").is_none());
    assert_eq!(
        t.cli("get", json!({"id":row("exact","").id}))["status"],
        "ok"
    );
}

#[test]
fn index_exact_byte_bound_and_source_rollback() {
    // spec: specs/ont/read.md#R12
    // spec: specs/ont/read.md#R14
    for extra in [0, 1] {
        let t = Temp::new();
        let mut obs = row("probe", "").observation;
        obs.revision = "r0@10".into();
        obs.source_revision = "a".repeat(64);
        let n = BYTES - serde_json::to_vec(&obs).unwrap().len() + extra;
        std::fs::write(t.root.join("a.txt"), "Text: small\n").unwrap();
        std::fs::write(t.root.join("z.txt"), format!("Text: {}\n", "x".repeat(n))).unwrap();
        let answer = t.cli("index", json!({}));
        if extra == 0 {
            assert_eq!(answer["result"]["sources"][0]["status"], "ok", "{answer}");
            let z_key = t.root.join("z.txt").display().to_string();
            let obs = t.head_obs("indexed", &z_key).unwrap();
            assert_eq!(serde_json::to_vec(&obs).unwrap().len(), BYTES);
        } else {
            assert_eq!(
                answer["result"]["sources"][0]["code"], "observation_too_large",
                "{answer}"
            );
            let db = rusqlite::Connection::open(t.db()).unwrap();
            assert_eq!(
                db.query_row("SELECT count(*) FROM heads", [], |r| r.get::<_, u64>(0))
                    .unwrap(),
                0
            );
        }
    }
}

#[test]
fn action_exact_byte_bound_and_all_edits_rollback() {
    // spec: specs/ont/read.md#R12
    // spec: specs/ont/read.md#R14
    let probe = Temp::new();
    let request = |text: String| json!({"action_type":"write","request_id":"fixed","parameters":{"text":text}});
    let applied = probe.cli("action apply", request(String::new()));
    assert_eq!(applied["status"], "ok", "{applied}");
    let key = applied["result"]["action_id"].as_str().unwrap().to_string();
    let base = probe.head_obs("node", &key).unwrap();
    let overhead = serde_json::to_vec(&base).unwrap().len();
    for extra in [0, 1] {
        let t = Temp::new();
        let answer = t.cli(
            "action apply",
            request("x".repeat(BYTES - overhead + extra)),
        );
        if extra == 0 {
            assert_eq!(answer["status"], "ok", "{answer}");
            let obs = t.head_obs("node", &key).unwrap();
            assert_eq!(serde_json::to_vec(&obs).unwrap().len(), BYTES);
        } else {
            assert_eq!(answer["code"], "observation_too_large", "{answer}");
            let db = rusqlite::Connection::open(t.db()).unwrap();
            for table in ["heads", "history"] {
                assert_eq!(
                    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                        .get::<_, u64>(0))
                        .unwrap(),
                    0,
                    "{table}"
                );
            }
            let applied_rows: u64 = db
                .query_row(
                    "SELECT count(*) FROM action_log WHERE outcome='applied'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(applied_rows, 0);
        }
    }
}

#[test]
fn array_bound_includes_nested_values() {
    // spec: specs/ont/read.md#R10
    // spec: specs/ont/read.md#R13
    let mut item = row("arrays", "");
    item.observation
        .fields
        .insert("values".into(), Knowledge::Value(json!(vec![0; ITEMS])));
    let t = Temp::new();
    t.put(&[item.clone()]).unwrap();
    item.id.native_key = "above".into();
    item.observation
        .fields
        .insert("values".into(), Knowledge::Value(json!(vec![0; ITEMS + 1])));
    assert_eq!(
        t.put(&[item.clone()]).unwrap_err().code,
        "observation_too_large"
    );
    item.observation.fields.insert(
        "values".into(),
        Knowledge::Value(json!({"nested":[vec![0; ITEMS + 1]]})),
    );
    assert_eq!(
        ont_core::observation_payload(&item.observation)
            .unwrap_err()
            .code(),
        "observation_too_large"
    );
}

#[test]
fn get_150_observations_returns_latest_100_and_omitted_50() {
    // spec: specs/ont/read.md#R11
    // spec: specs/ont/read.md#R22
    let t = Temp::new();
    let mut item = row("history", "ok");
    let mut rows = vec![item.clone()];
    for i in 1..150 {
        item.observation.supersedes = Some(item.observation.revision.clone());
        item.observation.revision = format!("r{i}");
        item.observation.change = Change::Update;
        rows.push(item.clone());
    }
    t.put(&rows).unwrap();
    let answer = t.cli("get", json!({"id":item.id}));
    assert_eq!(answer["status"], "ok", "{answer}");
    let object = &answer["result"]["objects"][0];
    let observations = object["observations"].as_array().unwrap();
    assert_eq!(observations.len(), 100);
    assert_eq!(object["head"], "r149");
    let revisions: Vec<_> = observations
        .iter()
        .map(|o| o["revision"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        revisions,
        (50..150).map(|i| format!("r{i}")).collect::<Vec<_>>()
    );
    assert_eq!(
        answer["result"]["basis"],
        json!({"older_omitted":50,"oversized_excluded":0})
    );
}

#[test]
fn array_bound_is_per_array_not_total_items() {
    // spec: specs/ont/read.md#R10
    let mut observation = row("two-arrays", "").observation;
    observation.fields.insert(
        "values".into(),
        Knowledge::Value(json!({
            "left": vec![0; ITEMS], "right": vec![0; ITEMS]
        })),
    );
    assert!(ont_core::observation_payload(&observation).is_ok());
}
