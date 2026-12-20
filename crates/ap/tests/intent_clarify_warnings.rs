//! Warning-only canonical `focus` validation tests for `ap intent` `op: clarify` (R28).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers panic on unexpected failure"
)]
use ap::{
    host::{Answer, Reply, System},
    intent::execute,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn oid(kind: &str, key: &str) -> Value {
    json!({"object_type":kind,"namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":key})
}
fn ok(result: Value) -> Answer {
    let bytes = serde_json::to_vec(&json!({"status":"ok","result":result})).unwrap();
    Ok(Reply {
        success: true,
        exit: None,
        stdout: bytes.clone(),
        bytes,
    })
}

struct Fake {
    objects: BTreeMap<String, Value>,
}
impl Fake {
    fn new() -> Self {
        let mut f = Self {
            objects: BTreeMap::new(),
        };
        f.objects.insert(
            "demo".into(),
            json!({"object_type":"intent","status":"draft","questions":[],"clarify_rounds":[]}),
        );
        f
    }
}
impl System for Fake {
    fn call(&mut self, _program: &str, args: &[String], body: &Value, _ms: u64) -> Answer {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        match refs.as_slice() {
            ["get", ..] => {
                let key = body["id"]["native_key"].as_str().unwrap();
                let fields: Value = self.objects[key]
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(k, _)| *k != "object_type")
                    .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
                    .collect();
                ok(json!({
                    "objects": [{
                        "id": oid("intent", key),
                        "head": "r#1",
                        "observations": [{"revision": "r#1", "fields": fields}]
                    }]
                }))
            }
            ["action", "apply", ..] => {
                let key = body["parameters"]["intent"]["native_key"].as_str().unwrap();
                let o = self.objects.get_mut(key).unwrap();
                o["questions"] = body["parameters"]["questions"].clone();
                if let Some(cr) = body["parameters"].get("clarify_rounds") {
                    o["clarify_rounds"] = cr.clone();
                }
                ok(json!({"outcome":"applied","edits":[]}))
            }
            _ => panic!("unexpected ont args: {args:?}"),
        }
    }
    fn environment(&self) -> Vec<(String, String)> {
        vec![]
    }
    fn read(&self, _path: &str) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::from(std::io::ErrorKind::NotFound))
    }
    fn pause(&mut self, _: std::time::Duration) {}
}

#[test]
fn clarify_canonical_focus_omits_warnings() {
    let mut f = Fake::new();
    let res = execute(
        &mut f,
        None,
        &json!({
            "op":"clarify","request_id":"c1","agent":"agy","session":"s1","intent":"demo",
            "questions":[
                {"question":"q1?","default":"d1","focus":"niche_problem"},
                {"question":"q2?","default":"d2","focus":"criteria_lock"}
            ]
        }),
    )
    .unwrap();
    assert_eq!(res["outcome"], "applied");
    assert!(res.get("warnings").is_none(), "unexpected warnings: {res}");
    // Verify R5 single-input mapping: questions[i].focus -> clarify_rounds[{index: i+1, round, focus}]
    assert_eq!(
        f.objects["demo"]["clarify_rounds"],
        json!([
            {"index": 1, "round": 1, "focus": "niche_problem"},
            {"index": 2, "round": 1, "focus": "criteria_lock"}
        ])
    );
}

#[test]
fn clarify_non_canonical_and_missing_focus_emit_warnings_without_refusal() {
    let mut f = Fake::new();
    let res = execute(
        &mut f,
        None,
        &json!({
            "op":"clarify","request_id":"c2","agent":"agy","session":"s1","intent":"demo",
            "questions":[
                {"question":"q1?","default":"d1","focus":"misc"},
                {"question":"q2?","default":"d2"}
            ]
        }),
    )
    .unwrap();
    assert_eq!(res["outcome"], "applied");
    let ws = res["warnings"].as_array().unwrap();
    assert_eq!(ws.len(), 2, "warnings: {res}");
    assert_eq!(ws[0]["code"], "non_canonical_focus");
    assert_eq!(ws[0]["field"], "questions.0.focus");
    assert_eq!(ws[0]["value"], "misc");
    assert_eq!(ws[0]["allowed"].as_array().unwrap().len(), 6);
    assert_eq!(ws[1]["code"], "missing_focus");
    assert_eq!(ws[1]["field"], "questions.1.focus");
}
