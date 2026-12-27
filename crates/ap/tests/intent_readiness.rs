//! Parity and safety tests for `ap intent` stdin JSON `op: readiness` (R27).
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
fn reply(success: bool, v: Value) -> Answer {
    let bytes = serde_json::to_vec(&v).unwrap();
    Ok(Reply {
        success,
        exit: None,
        stdout: bytes.clone(),
        bytes,
    })
}
fn ok(result: Value) -> Answer {
    reply(true, json!({"status": "ok", "result": result}))
}
fn refused(v: Value) -> Answer {
    let mut v = v;
    v["status"] = json!("refused");
    reply(false, v)
}

#[derive(Clone)]
struct Fake {
    objects: BTreeMap<String, Value>,
    revisions: BTreeMap<String, u64>,
    env: Vec<(String, String)>,
    files: BTreeMap<String, Vec<u8>>,
    action_log: Vec<(String, String, String)>,
    last_validate_body: Option<Value>,
    ungranted_agents: Vec<String>,
    calls: Vec<(Vec<String>, Value)>,
    read_override: Option<(bool, Vec<u8>)>,
}

impl Fake {
    fn new() -> Self {
        let mut f = Self {
            objects: BTreeMap::new(),
            revisions: BTreeMap::new(),
            env: vec![],
            files: BTreeMap::new(),
            action_log: vec![],
            last_validate_body: None,
            ungranted_agents: vec!["ungranted-bot".into()],
            calls: vec![],
            read_override: None,
        };
        f.put(
            "q-old",
            json!({"object_type":"request","kind":"order","said_at":"2026-11-17T11:30:00Z","status":"current","route":"intent","intent":oid("intent","demo"),"topic":"t","words_verified":true}),
        );
        f.put(
            "q-yes",
            json!({"object_type":"request","kind":"order","said_at":"2026-11-17T12:05:00Z","status":"current","route":"intent","intent":oid("intent","demo"),"topic":"t","words_verified":true}),
        );
        f.put(
            "q-unrouted",
            json!({"object_type":"request","kind":"order","said_at":"2026-11-17T12:05:00Z","status":"current","route":"unrouted","topic":"t","words_verified":true}),
        );
        f.put(
            "q-deleg",
            json!({"object_type":"request","kind":"delegation","said_at":"2026-11-17T12:05:00Z","status":"current","route":"intent","intent":oid("intent","demo"),"topic":"t","words_verified":true}),
        );
        f
    }
    fn put(&mut self, key: &str, o: Value) {
        self.objects.insert(key.into(), o);
        *self.revisions.entry(key.into()).or_insert(0) += 1;
    }
    fn add_intent(&mut self, key: &str, extra: Value) {
        let mut o = json!({
            "object_type": "intent",
            "status": "draft",
            "amended_at": "2026-11-17T12:00:00Z",
            "lead_session": "lead-s1",
            "outcome": "o",
            "first_user": "u",
            "questions": [],
        });
        for (k, v) in extra.as_object().unwrap() {
            o[k] = v.clone();
        }
        self.put(key, o);
    }
    fn add_criterion(&mut self, key: &str, intent: &str, state: &str) {
        self.put(
            key,
            json!({
                "object_type": "criterion",
                "intent": oid("intent", intent),
                "statement": "s",
                "check": "c",
                "state": state,
                "added_at": "2026-11-17T12:00:00Z",
            }),
        );
    }
    fn check_action(&self, body: &Value) -> Result<Vec<(String, String)>, Value> {
        let agent = body["agent"].as_str().unwrap_or("");
        if self.ungranted_agents.iter().any(|a| a == agent) {
            return Err(json!({"code":"not_granted","detail":{"agent":agent}}));
        }
        let action = body["action_type"].as_str().unwrap_or("");
        let p = &body["parameters"];
        let ikey = p["intent"]["native_key"].as_str().unwrap_or("");
        let Some(intent) = self.objects.get(ikey) else {
            return Err(json!({"code":"unknown_intent","detail":{"intent":ikey}}));
        };
        let mut failed = vec![];
        match action {
            "confirm_intent" => {
                if intent["status"] != "draft" && intent["status"] != "assumed" {
                    failed.push(("intent_not_open", "intent not open"));
                }
                let by_key = p["by"]["native_key"].as_str().unwrap_or("");
                if let Some(req) = self.objects.get(by_key) {
                    if req["route"] != "intent" || req["intent"]["native_key"] != ikey {
                        failed.push(("by_not_routed_here", "route first"));
                    }
                    if req["said_at"].as_str().unwrap_or("")
                        < intent["amended_at"].as_str().unwrap_or("")
                    {
                        failed.push(("by_older_than_amendment", "older than amendment"));
                    }
                } else {
                    failed.push(("by_not_the_users_word", "missing req"));
                }
                let has_cr = self.objects.values().any(|o| {
                    o["object_type"] == "criterion"
                        && o["intent"]["native_key"] == ikey
                        && o["state"] != "waived"
                });
                if !has_cr {
                    failed.push(("no_criterion", "add criterion"));
                }
            }
            "confirm_intent_delegated" => {
                if intent["status"] != "draft" && intent["status"] != "assumed" {
                    failed.push(("intent_not_open", "intent not open"));
                }
            }
            "name_design" => {
                if intent["status"] == "met" || intent["status"] == "retired" {
                    failed.push(("intent_closed", "closed"));
                }
            }
            "close_intent" => {
                if intent["status"] != "confirmed" {
                    failed.push(("intent_not_confirmed", "not confirmed"));
                }
                let open = self.objects.values().any(|o| {
                    o["object_type"] == "criterion"
                        && o["intent"]["native_key"] == ikey
                        && (o["state"] == "open" || o["state"] == "fail")
                });
                if open {
                    failed.push(("criterion_not_passed", "open criterion"));
                }
            }
            _ => return Err(json!({"code":"unknown_action"})),
        }
        Ok(failed
            .into_iter()
            .map(|(c, m)| (c.to_owned(), m.to_owned()))
            .collect())
    }
    fn handle_validate(&mut self, body: &Value) -> Answer {
        self.last_validate_body = Some(body.clone());
        match self.check_action(body) {
            Err(e) => refused(e),
            Ok(failed) if failed.is_empty() => ok(json!({"valid": true, "criteria": []})),
            Ok(failed) => {
                let criteria: Vec<Value> = failed
                    .into_iter()
                    .map(|(code, message)| json!({"code": code, "message": message, "passed": false}))
                    .collect();
                ok(json!({"valid": false, "criteria": criteria}))
            }
        }
    }
    fn handle_apply(&mut self, body: &Value) -> Answer {
        let action = body["action_type"].as_str().unwrap_or("").to_owned();
        let rid = body["request_id"].as_str().unwrap_or("").to_owned();
        let session = body["session"].as_str().unwrap_or("").to_owned();
        match self.check_action(body) {
            Err(e) => {
                self.action_log.push((action, rid, session));
                refused(e)
            }
            Ok(failed) if !failed.is_empty() => {
                let codes: Vec<String> = failed.into_iter().map(|(c, _)| c).collect();
                self.action_log.push((action, rid, session));
                refused(json!({"code": "submission_criteria", "failed": codes}))
            }
            Ok(_) => {
                self.action_log.push((action.clone(), rid, session));
                let ikey = body["parameters"]["intent"]["native_key"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned();
                if let Some(o) = self.objects.get_mut(&ikey) {
                    match action.as_str() {
                        "confirm_intent" | "confirm_intent_delegated" => {
                            o["status"] = json!("confirmed")
                        }
                        "name_design" => o["design"] = body["parameters"]["design"].clone(),
                        "close_intent" => o["status"] = json!("met"),
                        _ => {}
                    }
                }
                ok(json!({"outcome": "applied", "edits": []}))
            }
        }
    }
    fn fields(o: &Value) -> Value {
        o.as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| *k != "object_type")
            .map(|(k, v)| {
                let wrapped = if v.is_object() && v.get("kind").and_then(Value::as_str).is_some() {
                    v.clone()
                } else {
                    json!({"kind": "value", "value": v})
                };
                (k.clone(), wrapped)
            })
            .collect()
    }
    fn search_with(&self, body: &Value, r11: bool) -> Answer {
        let otype = body["object_type"].as_str().unwrap_or("");
        let all = body["where"]["all"].as_array().cloned().unwrap_or_default();
        let schema: Value =
            serde_json::from_str(include_str!("../../../ontology/work.schema.json")).unwrap();
        let props = &schema["object_types"][otype]["properties"];
        let mut qualified = true;
        let mut rows = vec![];
        for (k, o) in &self.objects {
            if o["object_type"] != otype {
                continue;
            }
            let mut verdict = 2u8;
            for cond in &all {
                if let Some(eq) = cond["eq"].as_array() {
                    let field = eq[0].as_str().unwrap_or("");
                    let raw = o.as_object().and_then(|m| m.get(field));
                    let v = if raw.is_some_and(|x| {
                        x.is_object()
                            && x.get("kind")
                                .and_then(Value::as_str)
                                .is_some_and(|kind| kind != "value")
                    }) {
                        1
                    } else if raw.is_none() {
                        if props[field]["required"] == true {
                            1
                        } else {
                            0
                        }
                    } else if raw.unwrap() == &eq[1] {
                        2
                    } else {
                        0
                    };
                    if v == 0 {
                        verdict = 0;
                        break;
                    }
                    if v == 1 {
                        verdict = 1;
                    }
                }
            }
            if r11 && verdict == 1 {
                qualified = false;
            }
            if verdict == 2 {
                let mut fields = Self::fields(o);
                if let Some(sel) = body.get("select").and_then(Value::as_array)
                    && let Some(map) = fields.as_object_mut()
                {
                    let keep: Vec<&str> = sel.iter().filter_map(Value::as_str).collect();
                    map.retain(|k, _| keep.contains(&k.as_str()));
                }
                rows.push(json!({"id": oid(otype, k), "head": {"fields": fields}}));
            }
        }
        ok(json!({"basis":{"qualified":qualified},"objects":rows,"continuation":null}))
    }
    fn read_list(&self, body: &Value) -> Answer {
        if let Some((success, bytes)) = &self.read_override {
            return Ok(Reply {
                success: *success,
                exit: None,
                stdout: bytes.clone(),
                bytes: bytes.clone(),
            });
        }
        assert_eq!(body["domain"], "work");
        let reads = body["reads"].as_array().unwrap();
        let answers: Vec<Value> = reads
            .iter()
            .map(|item| {
                let ans = match item["op"].as_str().unwrap() {
                    "search" => self.search_with(&item["request"], true),
                    other => panic!("unexpected ont read item: {other}"),
                }
                .unwrap();
                let parsed: Value = serde_json::from_slice(&ans.bytes).unwrap();
                json!({"exit": if ans.success { 0 } else { 2 }, "answer": parsed})
            })
            .collect();
        reply(true, json!({"status": "ok", "answers": answers}))
    }
}

impl System for Fake {
    fn call(&mut self, _program: &str, args: &[String], body: &Value, _ms: u64) -> Answer {
        self.calls.push((args.to_vec(), body.clone()));
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        match refs.as_slice() {
            ["get", ..] => {
                let key = body["id"]["native_key"].as_str().unwrap_or("");
                match self.objects.get(key) {
                    Some(o) => {
                        let rev = format!("r#{}", self.revisions.get(key).copied().unwrap_or(1));
                        let fields = Self::fields(o);
                        ok(json!({
                            "objects": [{
                                "id": oid(o["object_type"].as_str().unwrap(), key),
                                "head": rev,
                                "observations": [{"revision": rev, "fields": fields}]
                            }]
                        }))
                    }
                    None => refused(json!({"code": "unavailable"})),
                }
            }
            ["render", ..] => reply(
                true,
                json!({"status":"ok","truncated":false,"rows":0,"markdown":"| Key |\n| --- |\n"}),
            ),
            ["search", ..] => self.search_with(body, false),
            ["read", ..] => self.read_list(body),
            ["log", ..] => ok(json!({"rows":[],"continuation":null})),
            ["action", "validate", ..] => self.handle_validate(body),
            ["action", "apply", ..] => self.handle_apply(body),
            _ => panic!("unexpected ont args: {args:?}"),
        }
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
    }
    fn pause(&mut self, _: std::time::Duration) {}
}

fn assert_parity(
    base: Fake,
    readiness_req: Value,
    mutate_req: Value,
    expect_ready: bool,
    expect_codes: &[&str],
) {
    let mut f_ready = base.clone();
    let log_before = f_ready.action_log.len();
    let r_res = execute(&mut f_ready, None, &readiness_req).expect("readiness should exit 0");
    assert_eq!(
        f_ready.action_log.len(),
        log_before,
        "readiness must write 0 action_log rows (passing or refused)"
    );
    assert_eq!(r_res["ready"], expect_ready, "readiness JSON: {r_res}");
    let blocker_codes: Vec<&str> = r_res["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["code"].as_str().unwrap())
        .collect();
    assert_eq!(blocker_codes, expect_codes, "readiness blockers: {r_res}");

    let mut f_mut = base;
    let m_res = execute(&mut f_mut, None, &mutate_req);
    assert_eq!(
        expect_ready,
        m_res.is_ok(),
        "parity mismatch: readiness={r_res}, mutate={m_res:?}"
    );
    if let Err(e) = m_res {
        assert_eq!(e.code, blocker_codes[0], "primary refusal code mismatch");
        if e.detail["code"] == "submission_criteria" {
            let mut_failed: Vec<&str> = e.detail["failed"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            let store_blockers: Vec<&str> = r_res["blockers"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|b| b["source"] == "store")
                .map(|b| b["code"].as_str().unwrap())
                .collect();
            assert_eq!(store_blockers, mut_failed, "full failed[] ordering parity");
        }
    }
}

#[test]
fn parity_16_fixtures_and_zero_action_log_writes() {
    // 1. confirm valid user word -> ready: true / applied
    let mut f = Fake::new();
    f.add_intent("demo", json!({}));
    f.add_criterion("c1", "demo", "open");
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"confirm","agent":"agy","session":"lead-s1","by":"q-yes"}),
        json!({"op":"confirm","request_id":"m1","intent":"demo","agent":"agy","session":"lead-s1","by":"q-yes"}),
        true,
        &[],
    );

    // 2. confirm by_older_than_amendment
    let mut f = Fake::new();
    f.add_intent("demo", json!({}));
    f.add_criterion("c1", "demo", "open");
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"confirm","agent":"agy","session":"lead-s1","by":"q-old"}),
        json!({"op":"confirm","request_id":"m2","intent":"demo","agent":"agy","session":"lead-s1","by":"q-old"}),
        false,
        &["by_older_than_amendment"],
    );

    // 3. confirm by_not_routed_here
    let mut f = Fake::new();
    f.add_intent("demo", json!({}));
    f.add_criterion("c1", "demo", "open");
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"confirm","agent":"agy","session":"lead-s1","by":"q-unrouted"}),
        json!({"op":"confirm","request_id":"m3","intent":"demo","agent":"agy","session":"lead-s1","by":"q-unrouted"}),
        false,
        &["by_not_routed_here"],
    );

    // 4. confirm no_criterion
    let mut f = Fake::new();
    f.add_intent("demo", json!({}));
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"confirm","agent":"agy","session":"lead-s1","by":"q-yes"}),
        json!({"op":"confirm","request_id":"m4","intent":"demo","agent":"agy","session":"lead-s1","by":"q-yes"}),
        false,
        &["no_criterion"],
    );

    // 5. confirm delegated, wrong session -> not_the_lead
    let mut f = Fake::new();
    f.add_intent("demo", json!({}));
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"confirm","agent":"agy","session":"other-s","delegation":"q-deleg","reason":"ok"}),
        json!({"op":"confirm","request_id":"m5","intent":"demo","agent":"agy","session":"other-s","delegation":"q-deleg","reason":"ok"}),
        false,
        &["not_the_lead"],
    );

    // 6. confirm delegated, valid Lead + delegation -> ready: true
    let mut f = Fake::new();
    f.add_intent("demo", json!({}));
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"confirm","agent":"agy","session":"lead-s1","delegation":"q-deleg","reason":"ok"}),
        json!({"op":"confirm","request_id":"m6","intent":"demo","agent":"agy","session":"lead-s1","delegation":"q-deleg","reason":"ok"}),
        true,
        &[],
    );

    // 7. confirm non-delegated with ONT_ROLE=lead -> role_in_environment
    let mut f = Fake::new();
    f.add_intent("demo", json!({}));
    f.add_criterion("c1", "demo", "open");
    f.env.push(("ONT_ROLE".into(), "lead".into()));
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"confirm","agent":"agy","session":"lead-s1","by":"q-yes"}),
        json!({"op":"confirm","request_id":"m7","intent":"demo","agent":"agy","session":"lead-s1","by":"q-yes"}),
        false,
        &["role_in_environment"],
    );

    // 8. confirm ungranted agent -> not_granted (N1)
    let mut f = Fake::new();
    f.add_intent("demo", json!({}));
    f.add_criterion("c1", "demo", "open");
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"confirm","agent":"ungranted-bot","session":"lead-s1","by":"q-yes"}),
        json!({"op":"confirm","request_id":"m8","intent":"demo","agent":"ungranted-bot","session":"lead-s1","by":"q-yes"}),
        false,
        &["not_granted"],
    );

    // 9. confirm env ONT_SESSION mismatching payload session (N1: payload session wins identically)
    let mut f = Fake::new();
    f.add_intent("demo", json!({}));
    f.env.push(("ONT_SESSION".into(), "lead-s1".into()));
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"confirm","agent":"agy","session":"mismatch-s","delegation":"q-deleg","reason":"ok"}),
        json!({"op":"confirm","request_id":"m9","intent":"demo","agent":"agy","session":"mismatch-s","delegation":"q-deleg","reason":"ok"}),
        false,
        &["not_the_lead"],
    );

    // 10. confirm delegated on unknown_intent -> ready: false (exit 0, NOT exit 2, N2)
    let f = Fake::new();
    assert_parity(
        f,
        json!({"op":"readiness","intent":"missing","for":"confirm","agent":"agy","session":"lead-s1","delegation":"q-deleg","reason":"ok"}),
        json!({"op":"confirm","request_id":"m10","intent":"missing","agent":"agy","session":"lead-s1","delegation":"q-deleg","reason":"ok"}),
        false,
        &["unknown_intent"],
    );

    // 11. confirm multiple failed criteria -> full failed[] ordering parity
    let mut f = Fake::new();
    f.add_intent("demo", json!({"status": "confirmed"}));
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"confirm","agent":"agy","session":"lead-s1","by":"q-old"}),
        json!({"op":"confirm","request_id":"m11","intent":"demo","agent":"agy","session":"lead-s1","by":"q-old"}),
        false,
        &["intent_not_open", "by_older_than_amendment", "no_criterion"],
    );

    // 12. design objective lane, valid ## Ontology table
    let mut f = Fake::new();
    f.add_intent("demo", json!({}));
    f.files.insert(
        "/d.md".into(),
        b"## Ontology\n\n| Decision | Data | Logic | Action | Security | Answered by |\n| --- | --- | --- | --- | --- | --- |\n| d | x | l | a | s | ap status --sql-brief |\n".to_vec(),
    );
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"design","agent":"agy","session":"lead-s1","design":"/d.md"}),
        json!({"op":"design","request_id":"m12","intent":"demo","agent":"agy","session":"lead-s1","design":"/d.md"}),
        true,
        &[],
    );

    // 13. design objective lane, missing ## Ontology
    let mut f = Fake::new();
    f.add_intent("demo", json!({}));
    f.files.insert("/bad.md".into(), b"# No section\n".to_vec());
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"design","agent":"agy","session":"lead-s1","design":"/bad.md"}),
        json!({"op":"design","request_id":"m13","intent":"demo","agent":"agy","session":"lead-s1","design":"/bad.md"}),
        false,
        &["design_ontology_missing"],
    );

    // 14. design objective lane, malformed Answered by (also shows store blocker when intent closed)
    let mut f = Fake::new();
    f.add_intent("demo", json!({"status": "met"}));
    f.files.insert(
        "/malf.md".into(),
        b"## Ontology\n\n| Decision | Data | Logic | Action | Security | Answered by |\n| --- | --- | --- | --- | --- | --- |\n| d | x | l | a | s | nope |\n".to_vec(),
    );
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"design","agent":"agy","session":"lead-s1","design":"/malf.md"}),
        json!({"op":"design","request_id":"m14","intent":"demo","agent":"agy","session":"lead-s1","design":"/malf.md"}),
        false,
        &["design_ontology_malformed", "intent_closed"],
    );

    // 15. close with open criterion -> criterion_not_passed
    let mut f = Fake::new();
    f.add_intent("demo", json!({"status": "confirmed"}));
    f.add_criterion("c1", "demo", "open");
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"close","agent":"agy","session":"lead-s1","reason":"done"}),
        json!({"op":"close","request_id":"m15","intent":"demo","agent":"agy","session":"lead-s1","reason":"done"}),
        false,
        &["criterion_not_passed"],
    );

    // 16. close all criteria pass/waived with waived > 30% -> ready: true + high_waiver_share advisory
    let mut f = Fake::new();
    f.add_intent(
        "demo",
        json!({"status": "confirmed", "entry_mode": "design_first"}),
    );
    f.add_criterion("c1", "demo", "pass");
    f.add_criterion("c2", "demo", "waived");
    let mut f_chk = f.clone();
    let res = execute(
        &mut f_chk,
        None,
        &json!({"op":"readiness","intent":"demo","for":"close","agent":"agy","session":"lead-s1","reason":"done"}),
    )
    .unwrap();
    assert_eq!(res["ready"], true);
    let adv_codes: Vec<&str> = res["advisories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["code"].as_str().unwrap())
        .collect();
    assert!(
        adv_codes.contains(&"high_waiver_share"),
        "advisories: {res}"
    );
    assert!(
        !adv_codes.contains(&"uncovered_focus_axes"),
        "design_first must suppress uncovered_focus_axes: {res}"
    );
    assert_parity(
        f,
        json!({"op":"readiness","intent":"demo","for":"close","agent":"agy","session":"lead-s1","reason":"done"}),
        json!({"op":"close","request_id":"m16","intent":"demo","agent":"agy","session":"lead-s1","reason":"done"}),
        true,
        &[],
    );
}

#[test]
fn readiness_rejects_request_id_and_missing_actor_and_hashes_long_key() {
    let mut f = Fake::new();
    let long_key = "a".repeat(60);
    f.add_intent(&long_key, json!({"status": "confirmed"}));
    f.add_criterion("c1", &long_key, "pass");

    // Caller-supplied request_id refused with invalid_input field=request_id (N2) and preserves intent (R6/S7).
    let err = execute(
        &mut f,
        None,
        &json!({"op":"readiness","request_id":"caller-id","intent":long_key,"for":"close","agent":"agy","session":"s1","reason":"done"}),
    )
    .unwrap_err();
    assert_eq!(err.code, "invalid_input");
    assert_eq!(err.field, "request_id");
    assert_eq!(err.intent.as_deref(), Some(long_key.as_str()));

    // Missing agent/session refused with invalid_input (N1: no ap-readiness default).
    let err = execute(
        &mut f,
        None,
        &json!({"op":"readiness","intent":long_key,"for":"close","reason":"done"}),
    )
    .unwrap_err();
    assert_eq!(err.code, "invalid_input");
    assert_eq!(err.field, "agent");

    // Fixed-length synthetic request_id (readiness- + 24 ASCII hex = 34 bytes) even for 60-byte intent key.
    let res = execute(
        &mut f,
        None,
        &json!({"op":"readiness","intent":long_key,"for":"close","agent":"agy","session":"s1","reason":"done"}),
    )
    .unwrap();
    assert_eq!(res["ready"], true);
    let body = f.last_validate_body.unwrap();
    assert_eq!(body["action_type"], "close_intent");
    let rid = body["request_id"].as_str().unwrap().to_owned();
    assert!(rid.starts_with("readiness-"), "rid={rid}");
    assert_eq!(rid.len(), 34, "rid={rid}");
    assert!(
        rid[10..].bytes().all(|b| b.is_ascii_hexdigit()),
        "rid suffix must be hex: {rid}"
    );
    assert_eq!(f.action_log.len(), 0);

    // Plain-path unknown_intent (for: close on missing intent) returns ready:false exit 0 (S9).
    let f_empty = Fake::new();
    assert_parity(
        f_empty,
        json!({"op":"readiness","intent":"no-such-intent","for":"close","agent":"agy","session":"s1","reason":"done"}),
        json!({"op":"close","request_id":"m-unk","intent":"no-such-intent","agent":"agy","session":"s1","reason":"done"}),
        false,
        &["unknown_intent"],
    );
}

#[test]
fn readiness_advisories_cover_recon_and_na_and_missing_entry_mode() {
    let mut f = Fake::new();
    f.add_intent(
        "demo",
        json!({
            "entry_mode": "requirements_first",
            "questions": [
                {"question":"q1","default":"d","answer":"[recon:crates/ap/src/intent.rs:1]"},
                {"question":"q2","default":"d","answer":"n/a: local CLI only"},
                {"question":"q3","default":"d","answer":"yes"},
                {"question":"q4","default":"d","answer":"yes"},
                {"question":"q5","default":"d","answer":"yes"}
            ],
            "clarify_rounds": [
                {"index":1,"round":1,"focus":"niche_problem"},
                {"index":2,"round":1,"focus":"host_lifecycle"},
                {"index":3,"round":1,"focus":"edge_failure"},
                {"index":4,"round":1,"focus":"ontology_fit"},
                {"index":5,"round":1,"focus":"criteria_lock"}
            ]
        }),
    );
    f.add_criterion("c1", "demo", "open");
    let res = execute(
        &mut f,
        None,
        &json!({"op":"readiness","intent":"demo","for":"confirm","agent":"agy","session":"lead-s1","by":"q-yes"}),
    )
    .unwrap();
    assert_eq!(res["ready"], true);
    assert_eq!(res["advisories"], json!([]));

    // Explicit null entry_mode emits missing_entry_mode advisory + uncovered_focus_axes.
    let mut f2 = Fake::new();
    f2.add_intent("demo", json!({"entry_mode": null}));
    f2.add_criterion("c1", "demo", "open");
    let res2 = execute(
        &mut f2,
        None,
        &json!({"op":"readiness","intent":"demo","for":"confirm","agent":"agy","session":"lead-s1","by":"q-yes"}),
    )
    .unwrap();
    let codes: Vec<&str> = res2["advisories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"missing_entry_mode"), "{res2}");
    assert!(codes.contains(&"uncovered_focus_axes"), "{res2}");

    // Partial focus coverage (2 questions, only 1 clarify_rounds entry) emits missing_canonical_focus (S3).
    let mut f3 = Fake::new();
    f3.add_intent(
        "demo",
        json!({
            "entry_mode": "requirements_first",
            "questions": [
                {"question":"q1","default":"d","answer":"yes"},
                {"question":"q2","default":"d","answer":"yes"}
            ],
            "clarify_rounds": [
                {"index":1,"round":1,"focus":"niche_problem"}
            ]
        }),
    );
    f3.add_criterion("c1", "demo", "open");
    let res3 = execute(
        &mut f3,
        None,
        &json!({"op":"readiness","intent":"demo","for":"confirm","agent":"agy","session":"lead-s1","by":"q-yes"}),
    )
    .unwrap();
    let codes3: Vec<&str> = res3["advisories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["code"].as_str().unwrap())
        .collect();
    assert!(
        codes3.contains(&"missing_canonical_focus"),
        "partial focus must trigger missing_canonical_focus: {res3}"
    );
}

// spec: specs/ap/intent.md#R32
#[test]
fn r32_readiness_blocks_a_confirmation_on_the_first_use_alone() {
    let mut f = Fake::new();
    f.add_intent("demo", json!({}));
    f.put(
        "c1",
        json!({"object_type":"criterion","intent":oid("intent","demo"),"statement":"First use: u has used it","check":"c","state":"open","added_at":"2026-11-17T12:00:00Z"}),
    );
    let ask = json!({"op":"readiness","intent":"demo","for":"confirm","agent":"agy","session":"lead-s1","by":"q-yes"});
    let confirm = json!({"op":"confirm","request_id":"m1","intent":"demo","agent":"agy","session":"lead-s1","by":"q-yes"});
    assert_parity(
        f.clone(),
        ask.clone(),
        confirm.clone(),
        false,
        &["no_criterion"],
    );
    f.add_criterion("c2", "demo", "open");
    assert_parity(f, ask, confirm, true, &[]);
}

// spec: specs/ap/intent.md#R18
#[test]
fn r27_readiness_close_read_list_matches_old_way_in_one_call() {
    let setup = || {
        let mut f = Fake::new();
        f.add_intent("demo", json!({"status": "confirmed"}));
        f.add_criterion("c1", "demo", "pass");
        f.add_criterion("c2", "demo", "waived");
        f.put(
            "q-sub",
            json!({"object_type":"request","kind":"order","said_at":"2026-11-17T12:06:00Z","status":"current","route":"subject","subject":oid("intent","demo"),"topic":"t","words_verified":true}),
        );
        f.put(
            "q-aside",
            json!({"object_type":"request","kind":"order","said_at":"2026-11-17T12:07:00Z","status":"set_aside","route":"intent","intent":oid("intent","demo"),"topic":"t","words_verified":true}),
        );
        f.put(
            "q-miss",
            json!({"object_type":"request","kind":"order","said_at":"2026-11-17T12:08:00Z","status":"set_aside","route":"intent","intent":{"kind":"missing"},"topic":"t","words_verified":true}),
        );
        f
    };
    let ask = json!({"op":"readiness","intent":"demo","for":"close","agent":"agy","session":"lead-s1","reason":"done"});
    let mut old_f = setup();
    old_f.read_override = Some((
        false,
        serde_json::to_vec(&json!({"status": "refused", "code": "invalid_argument"})).unwrap(),
    ));
    let old_v = execute(&mut old_f, None, &ask).unwrap();
    let mut new_f = setup();
    let new_v = execute(&mut new_f, None, &ask).unwrap();
    assert_eq!(
        serde_json::to_vec(&new_v).unwrap(),
        serde_json::to_vec(&old_v).unwrap()
    );
    assert_eq!(new_f.calls.iter().filter(|c| c.0[0] == "read").count(), 1);
    assert_eq!(new_f.calls.iter().filter(|c| c.0[0] == "search").count(), 0);
}
