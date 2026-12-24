//! Warning-only missing/null/empty `entry_mode` tests for `ap intent` `op: draft` (R29).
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
        Self {
            objects: BTreeMap::new(),
        }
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
                        "id": body["id"],
                        "head": "r#1",
                        "observations": [{"revision": "r#1", "fields": fields}]
                    }]
                }))
            }
            ["action", "apply", ..] => {
                if body["action_type"] == "add_criterion" {
                    let made = json!({"object_type":"criterion","state":"open"});
                    self.objects.insert("cr1".into(), made);
                    let edit = json!({"change":"initial","id":oid("criterion", "cr1")});
                    return ok(json!({"outcome":"applied","edits":[edit]}));
                }
                let key = body["parameters"]["intent"]["native_key"].as_str().unwrap();
                self.objects.insert(
                    key.into(),
                    json!({"object_type":"intent","status":"draft","entry_mode":body["parameters"].get("entry_mode")}),
                );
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

fn base_draft(key: &str, rid: &str) -> Value {
    json!({
        "op":"draft","request_id":rid,"agent":"agy","session":"s1",
        "intent":key,"outcome":"o","first_user":"u","origin":"q-start"
    })
}

#[test]
fn draft_valid_entry_mode_omits_warnings() {
    for mode in ["requirements_first", "design_first"] {
        let mut f = Fake::new();
        let mut req = base_draft("demo", "d1");
        req["entry_mode"] = json!(mode);
        let res = execute(&mut f, None, &req).unwrap();
        assert_eq!(res["outcome"], "applied");
        assert!(res.get("warnings").is_none(), "unexpected warnings: {res}");
    }
}

#[test]
fn draft_missing_null_or_empty_entry_mode_emits_warning() {
    // Omitted
    let mut f = Fake::new();
    let res = execute(&mut f, None, &base_draft("demo", "d2")).unwrap();
    assert_eq!(res["warnings"][0]["code"], "missing_entry_mode");
    assert_eq!(res["warnings"][0]["field"], "entry_mode");

    // Explicit null
    let mut f = Fake::new();
    let mut req = base_draft("demo", "d3");
    req["entry_mode"] = Value::Null;
    let res = execute(&mut f, None, &req).unwrap();
    assert_eq!(res["warnings"][0]["code"], "missing_entry_mode");
    assert_eq!(res["warnings"][0]["field"], "entry_mode");

    // Empty / whitespace
    for blank in ["", "   "] {
        let mut f = Fake::new();
        let mut req = base_draft("demo", "d4");
        req["entry_mode"] = json!(blank);
        let res = execute(&mut f, None, &req).unwrap();
        assert_eq!(res["warnings"][0]["code"], "missing_entry_mode");
    }
}

#[test]
fn draft_invalid_entry_mode_still_refuses() {
    let mut f = Fake::new();
    let mut req = base_draft("demo", "d5");
    req["entry_mode"] = json!("yolo");
    let err = execute(&mut f, None, &req).unwrap_err();
    assert_eq!(err.code, "invalid_input");
    assert_eq!(err.field, "entry_mode");
}
