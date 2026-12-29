//! `ap intent` (README "One intent", `specs/ap/intent.md`) against a fake of `ont` that answers as the
//! engine does: the schema's actions on `intent`, `criterion` and `end_delegation` with their refusals,
//! request ids replayed as `already_applied`, the actor's role from the request member `role` or else
//! from `ONT_ROLE`, `expected` revisions, and searches qualified as the engine qualifies them.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::{
    host::{Answer, Failure, Reply, System},
    intent::{execute, text_of},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

mod roles_file;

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
const WRITERS: [&str; 18] = [
    "name_design",
    "draft_intent",
    "amend_intent",
    "amend_intent_metadata",
    "clarify_intent",
    "answer_questions",
    "note_intent",
    "name_lead",
    "assume_intent",
    "confirm_intent",
    "confirm_intent_delegated",
    "add_criterion",
    "check_criterion",
    "waive_criterion",
    "close_intent",
    "retire_intent",
    "end_delegation",
    "route_request",
];
#[derive(Clone)]
enum ReadOverride {
    Reply(bool, Vec<u8>),
    Timeout,
}
impl ReadOverride {
    fn json(success: bool, v: Value) -> Self {
        Self::Reply(success, serde_json::to_vec(&v).unwrap())
    }
    fn answer(&self) -> Answer {
        match self {
            Self::Reply(success, bytes) => Ok(Reply {
                success: *success,
                exit: None,
                stdout: bytes.clone(),
                bytes: bytes.clone(),
            }),
            Self::Timeout => Err(Failure {
                code: "process_failed",
                field: "read".into(),
                detail: json!({"cause": "timeout"}),
            }),
        }
    }
}
/// The fake store: objects by native key, each with its type, its properties and its revision.
struct F {
    calls: Vec<(Vec<String>, Value)>,
    stores: Vec<Option<String>>,
    objects: BTreeMap<String, Value>,
    revisions: BTreeMap<String, u64>,
    applied: BTreeMap<String, (Value, Value)>,
    /// Every apply's actor as the engine records it: action, session, role.
    log: Vec<(String, String, Option<String>)>,
    env: Vec<(String, String)>,
    now: String,
    made: usize,
    busy: usize,
    pauses: usize,
    /// The next apply of this action fails as a process, after this many of its applies passed.
    cut: Option<(&'static str, usize)>,
    /// After the next `get` of an intent, the store names this session its Lead.
    rename: Option<&'static str>,
    unqualified: bool,
    /// The keys the next criteria get, in the order they are added (else `cr<n>`).
    keys: Vec<&'static str>,
    /// The engine's log of the applied `add_criterion` actions, oldest first.
    rows: Vec<Value>,
    /// The rows of one `log` answer.
    page: usize,
    /// The files the port reads, by path (R25: a design of an intent of the lane `objective`).
    files: BTreeMap<String, Vec<u8>>,
    /// The timeout bounds passed to `ont`.
    bounds: Vec<u64>,
    /// Override answer for `ont read` (for testing fallback / bad lists).
    read_override: Option<ReadOverride>,
    schema: Value,
}
impl F {
    fn new() -> Self {
        let mut f = Self {
            calls: vec![],
            stores: vec![],
            objects: BTreeMap::new(),
            revisions: BTreeMap::new(),
            applied: BTreeMap::new(),
            log: vec![],
            env: vec![],
            now: "2026-11-17T12:00:00Z".into(),
            made: 0,
            busy: 0,
            pauses: 0,
            cut: None,
            rename: None,
            unqualified: false,
            keys: vec![],
            rows: vec![],
            page: 200,
            files: BTreeMap::new(),
            bounds: vec![],
            read_override: None,
            schema: serde_json::from_str(include_str!("../../../ontology/work.schema.json"))
                .unwrap(),
        };
        // Requests of the user, invented: q-* are current and unrouted unless routed below.
        for (key, kind, said) in [
            ("q-start", "order", "2026-11-17T11:00:00Z"),
            ("q-two", "order", "2026-11-17T11:00:01Z"),
            ("q-yes", "order", "2026-11-17T12:00:05Z"),
            ("q-old", "order", "2026-11-17T11:30:00Z"),
            ("q-name", "order", "2026-11-17T11:40:00Z"),
            ("q-free", "order", "2026-11-17T12:00:06Z"),
            ("q-deleg", "delegation", "2026-11-17T11:50:00Z"),
            ("q-stop", "stop", "2026-11-17T12:00:07Z"),
            ("q-waive", "decision", "2026-11-17T12:00:08Z"),
        ] {
            f.put(
                key,
                json!({"object_type": "request", "kind": kind, "said_at": said, "status": "current",
                    "route": "unrouted", "topic": "walk/one", "words_verified": true, "words": "invented"}),
            );
        }
        f
    }
    fn put(&mut self, key: &str, o: Value) {
        self.objects.insert(key.into(), o);
        *self.revisions.entry(key.into()).or_insert(0) += 1;
    }
    fn modify(&mut self, key: &str, set: Value) {
        let o = self.objects.get_mut(key).unwrap();
        for (k, v) in set.as_object().unwrap() {
            if v.is_null() {
                o.as_object_mut().unwrap().remove(k);
            } else {
                o[k] = v.clone();
            }
        }
        *self.revisions.get_mut(key).unwrap() += 1;
    }
    fn route(&mut self, request: &str, intent: &str) {
        self.modify(
            request,
            json!({"route": "intent", "intent": oid("intent", intent)}),
        );
    }
    /// Schema 24: a request routed to the subject `to` (`route_request`).
    fn route_subject(&mut self, request: &str, to: Value) {
        self.modify(request, json!({"route": "subject", "subject": to}));
    }
    fn o(&self, key: &str) -> &Value {
        &self.objects[key]
    }
    fn names(&self) -> Vec<String> {
        let name = |(a, b): &(Vec<String>, Value)| match a[0].as_str() {
            "action" => format!("apply {}", b["action_type"].as_str().unwrap()),
            "get" => format!("get {}", b["id"]["object_type"].as_str().unwrap()),
            "log" => format!("log {}", b["action_type"].as_str().unwrap()),
            "render" => format!("render {}", b["view"].as_str().unwrap()),
            "read" => "read".to_owned(),
            other => format!("{other} {}", b["object_type"].as_str().unwrap()),
        };
        self.calls.iter().map(name).collect()
    }
    fn applies(&self) -> Vec<&Value> {
        let a = self.calls.iter().filter(|c| c.0[0] == "action");
        a.map(|c| &c.1).collect()
    }
    fn criteria_of(&self, intent: &str) -> Vec<&String> {
        let mine = self.objects.iter();
        mine.filter(|(_, o)| {
            o["object_type"] == "criterion" && o["intent"] == oid("intent", intent)
        })
        .map(|(k, _)| k)
        .collect()
    }
    /// The object a reference parameter names, when it exists with that type.
    fn the(&self, p: &Value, kind: &str) -> Option<&Value> {
        let o = self.objects.get(p["native_key"].as_str()?)?;
        (o["object_type"] == kind).then_some(o)
    }
    fn failed(&self, action: &str, p: &Value, role: Option<&str>) -> Vec<&'static str> {
        let mut failed = vec![];
        let intent = self.the(&p["intent"], "intent");
        let status = intent.map(|i| i["status"].as_str().unwrap()).unwrap_or("");
        let open = intent.is_some() && !["met", "retired"].contains(&status);
        let word = |k: &str, kinds: &[&str]| {
            self.the(&p[k], "request").is_some_and(|r| {
                r["status"] == "current" && kinds.contains(&r["kind"].as_str().unwrap())
            })
        };
        let routed = |k: &str, to: &Value| {
            self.the(&p[k], "request").is_some_and(|r| {
                (r["route"] == "intent" && &r["intent"] == to)
                    || (r["route"] == "subject" && &r["subject"] == to)
            })
        };
        let lead = role == Some("lead");
        let living = |state: &str| {
            let mine = self.objects.values();
            let mut c =
                mine.filter(|o| o["object_type"] == "criterion" && o["intent"] == p["intent"]);
            match state {
                "unwaived" => c.any(|o| o["state"] != "waived"),
                _ => c.any(|o| o["state"] == "open" || o["state"] == "fail"),
            }
        };
        let mut need = |ok: bool, code: &'static str| {
            if !ok {
                failed.push(code);
            }
        };
        match action {
            "draft_intent" => {
                need(
                    self.the(&p["origin"], "request")
                        .is_some_and(|r| r["status"] == "current"),
                    "origin_not_current",
                );
                need(p["outcome"] != "", "outcome_empty");
                need(p["first_user"] != "", "first_user_empty");
            }
            "amend_intent" => {
                need(open, "intent_closed");
                need(p["outcome"] != "", "outcome_empty");
            }
            "amend_intent_metadata" | "clarify_intent" => {
                need(open, "intent_closed");
                need(lead, "not_the_lead");
            }
            "answer_questions" => {
                need(open, "intent_closed");
                need(
                    word("by", &["order", "decision", "answer"]),
                    "by_not_the_users_word",
                );
                need(routed("by", &p["intent"]), "by_not_routed_here");
            }
            "note_intent" => need(open, "intent_closed"),
            "name_design" => {
                need(open, "intent_closed");
                need(p["design"] != "", "design_empty");
            }
            "name_lead" => {
                need(open, "intent_closed");
                need(
                    word("by", &["order", "decision", "delegation"]),
                    "by_not_the_users_word",
                );
                need(routed("by", &p["intent"]), "by_not_routed_here");
            }
            "assume_intent" => {
                need(status == "draft", "intent_not_draft");
                need(lead, "not_the_lead");
                need(p["reason"] != "", "reason_empty");
            }
            "confirm_intent" => {
                need(["draft", "assumed"].contains(&status), "intent_not_open");
                need(
                    word("by", &["order", "decision", "answer"]),
                    "by_not_the_users_word",
                );
                need(routed("by", &p["intent"]), "by_not_routed_here");
                let said = self.the(&p["by"], "request").map(|r| r["said_at"].clone());
                let later = intent.is_some_and(|i| {
                    said.as_ref().and_then(|s| s.as_str()) > i["amended_at"].as_str()
                });
                need(later, "by_older_than_amendment");
                need(living("unwaived"), "no_criterion");
            }
            "confirm_intent_delegated" => {
                need(["draft", "assumed"].contains(&status), "intent_not_open");
                need(lead, "not_the_lead");
                need(word("delegation", &["delegation"]), "not_a_delegation");
                need(p["reason"] != "", "reason_empty");
                need(living("unwaived"), "no_criterion");
            }
            "add_criterion" => {
                need(open, "intent_closed");
                need(p["statement"] != "", "statement_empty");
                need(p["check"] != "", "check_empty");
            }
            "check_criterion" => {
                need(
                    p["state"] == "pass" || p["state"] == "fail",
                    "state_not_a_result",
                );
                need(p["evidence"] != "", "evidence_empty");
                let c = self.the(&p["criterion"], "criterion");
                need(
                    c.is_some_and(|c| c["state"] != "waived"),
                    "criterion_waived",
                );
            }
            "waive_criterion" => {
                need(
                    word("by", &["decision", "order", "answer"]),
                    "by_not_the_users_word",
                );
                let c = self.the(&p["criterion"], "criterion");
                need(
                    c.is_some_and(|c| routed("by", &c["intent"])),
                    "by_not_routed_here",
                );
                need(p["reason"] != "", "reason_empty");
            }
            "close_intent" => {
                need(status == "confirmed", "intent_not_confirmed");
                need(!living("open"), "criterion_not_passed");
            }
            "retire_intent" => {
                need(open, "intent_closed");
                need(p["reason"] != "", "reason_empty");
                let mut all = self.objects.values();
                let planned = |o: &Value| {
                    o["object_type"] == "finding"
                        && o["state"] == "planned"
                        && o["intent"] == p["intent"]
                };
                need(!all.any(planned), "findings_planned");
            }
            "end_delegation" => {
                need(word("request", &["delegation"]), "not_a_delegation");
                need(
                    word("stopped_by", &["order", "decision", "correction", "stop"]),
                    "by_not_the_users_word",
                );
            }
            "route_request" => {
                need(
                    self.the(&p["request"], "request")
                        .is_some_and(|r| r["status"] == "current"),
                    "request_not_current",
                );
                let subj = &p["subject"];
                let sk = subj["object_type"].as_str().unwrap_or("");
                need(self.the(subj, sk).is_some(), "unknown_subject");
            }
            other => panic!("action {other}"),
        }
        failed
    }
    fn apply(&mut self, body: &Value) -> Answer {
        let (action, p) = (body["action_type"].as_str().unwrap(), &body["parameters"]);
        assert!(WRITERS.contains(&action), "{action}");
        let role = body
            .get("role")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                let env = self
                    .env
                    .iter()
                    .find(|(k, v)| k == "ONT_ROLE" && !v.is_empty());
                env.map(|(_, v)| v.clone())
            });
        let session = body["session"].as_str().unwrap_or_default().to_owned();
        let derived = format!("{}/{}", body["agent"], body["request_id"]);
        let content = json!([action, p]);
        if let Some((first, edits)) = self.applied.get(&derived) {
            if *first == content {
                return ok(json!({"outcome": "already_applied", "edits": edits}));
            }
            return refused(json!({"code": "request_id_reused"}));
        }
        if let Some((cut, after)) = self.cut {
            if cut == action && after == 0 {
                self.cut = None;
                return Err(Failure {
                    code: "process_failed",
                    field: "ont".into(),
                    detail: Value::Null,
                });
            }
            if cut == action {
                self.cut = Some((cut, after - 1));
            }
        }
        for e in body["expected"].as_array().into_iter().flatten() {
            let key = e["id"]["native_key"].as_str().unwrap();
            if Some(format!("r#{}", self.revisions[key]))
                != e["revision"].as_str().map(str::to_owned)
            {
                return refused(json!({"code": "revision_conflict", "id": e["id"]}));
            }
        }
        if action == "draft_intent"
            && self
                .objects
                .contains_key(p["intent"]["native_key"].as_str().unwrap())
        {
            return refused(json!({"code": "revision_conflict", "id": p["intent"]}));
        }
        let failed = self.failed(action, p, role.as_deref());
        if !failed.is_empty() {
            return refused(json!({"code": "submission_criteria", "failed": failed}));
        }
        self.log.push((action.into(), session, role));
        let key = |p: &Value, k: &str| p[k]["native_key"].as_str().unwrap().to_owned();
        let change =
            |kind: &str, key: &str, change: &str| json!({"change": change, "id": oid(kind, key)});
        let now = self.now.clone();
        let edits = match action {
            "draft_intent" => {
                let k = key(p, "intent");
                let mut o = p.clone();
                o.as_object_mut().unwrap().remove("intent");
                o["object_type"] = json!("intent");
                o["status"] = json!("draft");
                o["amended_at"] = json!(now);
                self.put(&k, o);
                let origin = key(p, "origin");
                self.route(&origin, &k);
                vec![
                    change("intent", &k, "initial"),
                    change("request", &origin, "modification"),
                ]
            }
            "add_criterion" => {
                self.made += 1;
                let k = match self.keys.get(self.made - 1) {
                    Some(k) => (*k).to_owned(),
                    None => format!("cr{}", self.made),
                };
                let mut o = p.clone();
                o["object_type"] = json!("criterion");
                o["state"] = json!("open");
                o["added_at"] = json!(now);
                self.put(&k, o);
                vec![change("criterion", &k, "initial")]
            }
            "check_criterion" | "waive_criterion" => {
                let k = key(p, "criterion");
                let set = match action {
                    "check_criterion" => {
                        json!({"state": p["state"], "evidence": p["evidence"], "checked_at": now})
                    }
                    _ => json!({"state": "waived", "evidence": p["reason"], "waived_by": p["by"]}),
                };
                self.modify(&k, set);
                vec![change("criterion", &k, "modification")]
            }
            "end_delegation" => {
                let k = key(p, "request");
                self.modify(&k, json!({"status": "superseded"}));
                vec![change("request", &k, "modification")]
            }
            "route_request" => {
                let k = key(p, "request");
                self.route_subject(&k, p["subject"].clone());
                vec![change("request", &k, "modification")]
            }
            _ => {
                let k = key(p, "intent");
                let set = match action {
                    "amend_intent" => {
                        let mut s = p.clone();
                        s.as_object_mut().unwrap().remove("intent");
                        s["status"] = json!("draft");
                        s["amended_at"] = json!(now);
                        s["confirmed_delegated"] = json!(false);
                        s["confirmed_by"] = Value::Null;
                        s
                    }
                    "amend_intent_metadata" | "clarify_intent" => {
                        let mut s = p.clone();
                        s.as_object_mut().unwrap().remove("intent");
                        s
                    }
                    "answer_questions" => json!({"questions": p["questions"]}),
                    "note_intent" => json!({"notes": p["notes"], "noted_at": now}),
                    "name_design" => json!({"design": p["design"]}),
                    "name_lead" => json!({"lead_session": p["session"], "lead_named_by": p["by"]}),
                    "assume_intent" => json!({"status": "assumed", "assumed_reason": p["reason"]}),
                    "confirm_intent" => json!({"status": "confirmed", "confirmed_by": p["by"],
                        "confirmed_at": now, "confirmed_delegated": false}),
                    "confirm_intent_delegated" => {
                        json!({"status": "confirmed", "confirmed_by": p["delegation"],
                        "confirmed_at": now, "confirmed_delegated": true})
                    }
                    "close_intent" => {
                        json!({"status": "met", "closed_at": now, "closed_reason": p["reason"]})
                    }
                    _ => {
                        json!({"status": "retired", "closed_at": now, "closed_reason": p["reason"]})
                    }
                };
                self.modify(&k, set);
                vec![change("intent", &k, "modification")]
            }
        };
        if action == "add_criterion" {
            self.rows.push(
                json!({"action_type": action, "outcome": "applied", "parameters": p,
                "edits": edits}),
            );
        }
        self.applied
            .insert(derived, (content, json!(edits.clone())));
        ok(json!({"outcome": "applied", "edits": edits}))
    }
    /// `ont log`: the rows newest first, `limit` of them to a page.
    fn log(&self, body: &Value) -> Answer {
        assert_eq!(body["action_type"], "add_criterion");
        assert_eq!(body["outcome"], "applied");
        assert_eq!(body["parameters"], true, "the parameters name the intent");
        let limit = body["limit"].as_u64().unwrap() as usize;
        assert!((1..=1000).contains(&limit));
        let intent_key = body["param_intent_key"].as_str();
        let newest: Vec<&Value> = self
            .rows
            .iter()
            .rev()
            .filter(|row| {
                intent_key
                    .is_none_or(|k| row["parameters"]["intent"]["native_key"].as_str() == Some(k))
            })
            .collect();
        let from: usize = body["continuation"]
            .as_str()
            .map_or(0, |c| c.parse().unwrap());
        let to = (from + limit.min(self.page)).min(newest.len());
        let next = (to < newest.len()).then(|| to.to_string());
        ok(json!({"rows": newest[from..to], "continuation": next, "scan_limited": false}))
    }
    fn fields(o: &Value) -> Value {
        let mine = o.as_object().unwrap().iter();
        let fields = mine.filter(|(k, _)| *k != "object_type");
        fields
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
    fn get(&mut self, body: &Value) -> Answer {
        let id = &body["id"];
        let kind = id["object_type"].as_str().unwrap();
        let key = id["native_key"].as_str().unwrap().to_owned();
        if self.the(id, kind).is_none() {
            return refused(json!({"code": "unavailable"}));
        }
        let head = format!("r#{}", self.revisions[&key]);
        let observation = json!({"revision": head, "fields": Self::fields(&self.objects[&key])});
        let answer = ok(
            json!({"objects": [{"id": id, "head": head, "observations": [{"revision": "r#0", "fields": {}}, observation]}]}),
        );
        if kind == "intent"
            && let Some(session) = self.rename.take()
        {
            self.modify(&key, json!({"lead_session": session}));
        }
        answer
    }
    fn search(&self, body: &Value) -> Answer {
        self.search_with(body, false)
    }
    fn search_with(&self, body: &Value, r11: bool) -> Answer {
        let kind = body["object_type"].as_str().unwrap();
        let all = body["where"]["all"].as_array().unwrap();
        let props = &self.schema["object_types"][kind]["properties"];
        let on = |c: &Value| {
            let field = c["eq"][0].as_str().or(c["in"][0].as_str());
            field.unwrap().to_owned()
        };
        // Direct searches preserve the old rule; `ont read` applies engine R11.
        let by_opt_ref = !r11
            && ["request", "finding"].contains(&kind)
            && all
                .iter()
                .any(|c| matches!(on(c).as_str(), "intent" | "subject"));
        let mut qualified = !(self.unqualified || by_opt_ref);
        let select: Option<Vec<&str>> = body
            .get("select")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().map(|v| v.as_str().unwrap()).collect());
        let fields_for = |o: &Value| {
            let mut fields = Self::fields(o);
            if let (Some(sel), Some(map)) = (&select, fields.as_object_mut()) {
                map.retain(|k, _| sel.contains(&k.as_str()));
            }
            fields
        };
        // 0 = false, 1 = unknown, 2 = true (engine/specs/ont/read-sql.md R11).
        let eval_cond = |o: &Value, c: &Value| -> u8 {
            let field = on(c);
            let raw = o.as_object().and_then(|m| m.get(&field));
            if raw.is_some_and(|v| {
                v.is_object()
                    && v.get("kind")
                        .and_then(Value::as_str)
                        .is_some_and(|k| k != "value")
            }) {
                return 1;
            }
            let Some(val) = raw else {
                return if props[field.as_str()]["required"] == true {
                    1
                } else {
                    0
                };
            };
            let ok = match c["in"][1].as_array() {
                Some(any) => any.contains(val),
                None => val == &c["eq"][1],
            };
            if ok { 2 } else { 0 }
        };
        let mut found: Vec<_> = vec![];
        for (k, o) in &self.objects {
            if o["object_type"] != kind {
                continue;
            }
            let mut verdict = 2u8;
            for c in all {
                let v = eval_cond(o, c);
                if v == 0 {
                    verdict = 0;
                    break;
                }
                if v == 1 {
                    verdict = 1;
                }
            }
            if r11 && verdict == 1 {
                qualified = false;
            }
            if verdict == 2 {
                found.push(json!({"id": oid(kind, k), "head": {"fields": fields_for(o)}}));
            }
        }
        let from: usize = body["continuation"]
            .as_str()
            .map_or(0, |c| c.parse().unwrap());
        let page = body["limit"].as_u64().unwrap() as usize;
        let to = (from + page).min(found.len());
        let next = (to < found.len()).then(|| to.to_string());
        ok(
            json!({"basis": {"qualified": qualified}, "objects": found[from..to], "continuation": next}),
        )
    }
    fn read_list(&mut self, body: &Value) -> Answer {
        if let Some(ans) = &self.read_override {
            return ans.answer();
        }
        assert_eq!(body["domain"], "work");
        let reads = body["reads"].as_array().unwrap().clone();
        let answers: Vec<Value> = reads
            .iter()
            .map(|item| {
                let ans = match item["op"].as_str().unwrap() {
                    "get" => self.get(&item["request"]),
                    "search" => self.search_with(&item["request"], true),
                    "log" => self.log(&item["request"]),
                    other => panic!("ont read item {other}"),
                }
                .unwrap();
                let parsed: Value = serde_json::from_slice(&ans.bytes).unwrap();
                json!({"exit": if ans.success { 0 } else { 2 }, "answer": parsed})
            })
            .collect();
        reply(true, json!({"status": "ok", "answers": answers}))
    }
}
impl F {
    /// `ont render units_of_intent`: the keys of the units of the intent `args.intent`.
    fn render(&self, body: &Value) -> Answer {
        assert_eq!(body["view"], "units_of_intent", "{body}");
        let intent = oid("intent", body["args"]["intent"].as_str().unwrap());
        let keys: Vec<&String> = (self.objects.iter())
            .filter(|(_, o)| o["object_type"] == "unit" && o["intent"] == intent)
            .map(|(k, _)| k)
            .collect();
        let rows: String = keys.iter().map(|k| format!("| {k} | draft |\n")).collect();
        let markdown = format!("| Key | State |\n| --- | --- |\n{rows}");
        reply(
            true,
            json!({"status": "ok", "truncated": false, "markdown": markdown, "rows": keys.len()}),
        )
    }
}
impl System for F {
    fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
        assert_eq!(program, "ont", "only the store is called");
        let mut args = args.to_vec();
        let store = args.iter().position(|a| a == "--store").map(|i| {
            let s = args[i + 1].clone();
            args.truncate(i);
            s
        });
        self.stores.push(store);
        self.calls.push((args.clone(), input.clone()));
        self.bounds.push(_ms);
        if self.busy > 0 {
            self.busy -= 1;
            return refused(json!({"code": "store_busy"}));
        }
        match args[0].as_str() {
            "action" => match args.get(1).map(String::as_str) {
                Some("apply") => {
                    assert_eq!(args, ["action", "apply", "--client", "ap"]);
                    self.apply(input)
                }
                Some("validate") => {
                    assert_eq!(args, ["action", "validate", "--client", "ap"]);
                    let action = input["action_type"].as_str().unwrap();
                    let p = &input["parameters"];
                    let role = input.get("role").and_then(Value::as_str);
                    let failed = self.failed(action, p, role);
                    if failed.is_empty() {
                        ok(json!({"valid": true, "criteria": []}))
                    } else {
                        let criteria: Vec<Value> = failed
                            .iter()
                            .map(|c| json!({"code": c, "passed": false, "message": c}))
                            .collect();
                        ok(json!({"valid": false, "criteria": criteria}))
                    }
                }
                other => panic!("ont action {other:?}"),
            },
            "get" => self.get(input),
            "search" => self.search(input),
            "read" => self.read_list(input),
            "log" => self.log(input),
            "render" => self.render(input),
            other => panic!("ont {other}"),
        }
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        (self.files.get(path).cloned()).ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }
    fn pause(&mut self, _: std::time::Duration) {
        self.pauses += 1;
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
}
fn writer(op: &str, rid: &str) -> Value {
    json!({"op": op, "request_id": rid, "agent": "lead", "session": "s-lead"})
}
fn with(mut v: Value, members: Value) -> Value {
    for (k, x) in members.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}
fn without(mut v: Value, k: &str) -> Value {
    v.as_object_mut().unwrap().remove(k);
    v
}
fn draft() -> Value {
    with(
        writer("draft", "d1"),
        json!({"intent": "widget-report", "outcome": "Every widget is listed.", "first_user": "An invented reader.",
            "origin": "q-start", "criteria": [{"statement": "All listed.", "check": "count rows"},
            {"statement": "First use: a reader has built it.", "check": "make report", "baseline": "none"}]}),
    )
}
fn run(f: &mut F, q: &Value) -> Value {
    match execute(f, None, q) {
        Ok(v) => v,
        Err(e) => panic!("{} {} {} {:?}", e.code, e.field, e.detail, e.after),
    }
}
fn refusal(f: &mut F, q: &Value) -> Box<ap::intent::Refusal> {
    execute(f, None, q).expect_err("a refusal")
}
/// A drafted intent `widget-report` with two criteria, its Lead `s-lead` named by a routed order.
fn led() -> F {
    let mut f = F::new();
    run(&mut f, &draft());
    f.route("q-name", "widget-report");
    let q = with(
        writer("lead", "l1"),
        json!({"intent": "widget-report", "lead_session": "s-lead", "by": "q-name"}),
    );
    run(&mut f, &q);
    f.calls.clear();
    f.log.clear();
    f
}
fn assume(session: &str) -> Value {
    let q = with(
        writer("assume", "a1"),
        json!({"intent": "widget-report", "reason": "The user is away."}),
    );
    with(q, json!({"session": session}))
}
fn delegated(session: &str) -> Value {
    let q = with(
        writer("confirm", "c1"),
        json!({"intent": "widget-report", "delegation": "q-deleg", "reason": "It names this intent."}),
    );
    with(q, json!({"session": session}))
}
fn ap(args: &[&str], stdin: &[u8]) -> (Option<i32>, Vec<u8>, Value) {
    use std::io::Write;
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ap"))
        .arg("intent")
        .args(args)
        .env("PATH", "/nonexistent")
        .env_remove("ONT_ROLE")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(stdin);
    let out = child.wait_with_output().unwrap();
    let err = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
    (out.status.code(), out.stdout, err)
}

// spec: specs/ap/intent.md#R1
#[test]
fn r1_arguments_are_store_and_text_for_show_else_usage() {
    // `PATH` names no program: none of these reaches a store.
    let show = json!({"op": "show", "intent": "widget-report"});
    for (args, stdin) in [
        (vec!["--bogus"], show.clone()),
        (vec!["--store"], show.clone()),
        (vec!["--store", "relative"], show.clone()),
        (vec!["--store", "/a", "--store", "/b"], show.clone()),
        (vec!["--text", "--text"], show.clone()),
        (vec!["--text"], draft()),
        (vec!["--store", "/s", "--text"], assume("s-lead")),
    ] {
        let (status, out, e) = ap(&args, stdin.to_string().as_bytes());
        assert_eq!(status, Some(2), "{args:?}");
        assert!(out.is_empty());
        assert_eq!(
            e,
            json!({"error": {"code": "usage", "field": "args", "detail": null, "after": null, "intent": null, "criteria": []}}),
            "{args:?}"
        );
    }
    // The store is forwarded to every call.
    let mut f = F::new();
    execute(&mut f, Some("/tmp/scratch/store.sqlite"), &draft()).unwrap();
    assert!(f.stores.len() > 3);
    assert!(
        f.stores
            .iter()
            .all(|s| s.as_deref() == Some("/tmp/scratch/store.sqlite"))
    );
}

// spec: specs/ap/intent.md#R2
#[test]
fn r2_a_malformed_request_is_invalid_input_with_its_field_before_any_call() {
    for (q, field) in [
        (json!([1]), "stdin"),
        (json!({"intent": "widget-report"}), "op"),
        (json!({"op": "drop"}), "op"),
        (
            json!({"op": "show", "intent": "widget-report", "extra": 1}),
            "extra",
        ),
        (json!({"op": "show"}), "intent"),
        (with(draft(), json!({"title": "x"})), "title"),
        (without(draft(), "outcome"), "outcome"),
        (without(draft(), "origin"), "origin"),
        (with(draft(), json!({"outcome": 7})), "outcome"),
        (without(assume("s-lead"), "reason"), "reason"),
        (with(writer("criterion", "k1"), json!({"do": "drop"})), "do"),
        (
            with(
                writer("criterion", "k1"),
                json!({"do": "check", "criterion": "cr1", "state": "pass"}),
            ),
            "evidence",
        ),
        (
            with(
                writer("end_delegation", "e1"),
                json!({"request": "q-deleg"}),
            ),
            "stopped_by",
        ),
        (
            with(
                writer("note", "n1"),
                json!({"intent": "widget-report", "notes": "n", "reason": "r"}),
            ),
            "reason",
        ),
    ] {
        let mut f = F::new();
        let e = refusal(&mut f, &q);
        assert_eq!(
            (e.code.as_str(), e.field.as_str()),
            ("invalid_input", field),
            "{q}"
        );
        assert!(f.calls.is_empty(), "{q}");
    }
}

// spec: specs/ap/intent.md#R3
#[test]
fn r3_ids_sessions_keys_and_texts_have_their_form() {
    let lead = |s: &str| {
        with(
            writer("lead", "l1"),
            json!({"intent": "widget-report", "lead_session": s, "by": "q-name"}),
        )
    };
    for (q, field) in [
        (
            with(draft(), json!({"request_id": "x".repeat(45)})),
            "request_id",
        ),
        (with(draft(), json!({"request_id": "a b"})), "request_id"),
        (with(draft(), json!({"agent": ""})), "agent"),
        (with(draft(), json!({"session": "s/1"})), "session"),
        (with(draft(), json!({"session": "s".repeat(65)})), "session"),
        (lead("has space"), "lead_session"),
        (lead(&"s".repeat(65)), "lead_session"),
        (with(draft(), json!({"origin": ""})), "origin"),
        (with(draft(), json!({"origin": "o".repeat(513)})), "origin"),
        (
            with(draft(), json!({"outcome": "o".repeat(1201)})),
            "outcome",
        ),
        (
            with(draft(), json!({"first_user": "f".repeat(601)})),
            "first_user",
        ),
        (with(draft(), json!({"why": "w".repeat(801)})), "why"),
        (
            with(draft(), json!({"directory": "d".repeat(301)})),
            "directory",
        ),
        (
            with(
                writer("note", "n1"),
                json!({"intent": "widget-report", "notes": "n".repeat(4001)}),
            ),
            "notes",
        ),
        (
            with(assume("s-lead"), json!({"reason": "r".repeat(601)})),
            "reason",
        ),
        (
            with(
                writer("criterion", "k"),
                json!({"do": "check", "criterion": "cr1", "state": "open", "evidence": "e"}),
            ),
            "state",
        ),
        (
            with(
                writer("criterion", "k"),
                json!({"do": "check", "criterion": "cr1", "state": "pass", "evidence": "e".repeat(1001)}),
            ),
            "evidence",
        ),
    ] {
        let mut f = F::new();
        let e = refusal(&mut f, &q);
        assert_eq!(
            (e.code.as_str(), e.field.as_str()),
            ("invalid_input", field),
            "{field}"
        );
        assert!(f.calls.is_empty(), "{field}");
    }
    // The bounds themselves are admitted; an empty text is the store's to refuse.
    let mut f = F::new();
    let q = with(
        draft(),
        json!({"request_id": "x".repeat(44), "session": "s".repeat(64), "outcome": "o".repeat(1200)}),
    );
    assert_eq!(run(&mut f, &q)["outcome"], "applied");
    let e = refusal(&mut F::new(), &with(draft(), json!({"outcome": ""})));
    assert_eq!(e.code, "outcome_empty");
    let mut f = led();
    let q = with(
        writer("criterion", "w1"),
        json!({"do": "waive", "criterion": "cr1", "by": "q-name", "reason": "r".repeat(1000)}),
    );
    assert_eq!(run(&mut f, &q)["state"], "waived");
}

// spec: specs/ap/intent.md#R4
#[test]
fn r4_the_key_of_a_new_intent_is_lower_case_letters_digits_and_dashes() {
    for key in [
        "Widget",
        "widget report",
        "widget/report",
        "1widget",
        "-widget",
        "",
        &"w".repeat(61),
        "wídget",
    ] {
        let mut f = F::new();
        let e = refusal(&mut f, &with(draft(), json!({"intent": key})));
        assert_eq!(
            (e.code.as_str(), e.field.as_str()),
            ("invalid_input", "intent"),
            "{key}"
        );
        // The refused member is carried as null, not as the value that was refused.
        assert_eq!(e.intent, None, "{key}");
        assert!(f.calls.is_empty(), "{key}");
    }
    let mut f = F::new();
    let key = format!("w{}-9", "a".repeat(57));
    assert_eq!(
        run(&mut f, &with(draft(), json!({"intent": key})))["intent"],
        key
    );
}

// spec: specs/ap/intent.md#R5
#[test]
fn r5_at_most_five_questions_each_with_a_default() {
    let q = |n: usize| {
        (0..n)
            .map(|i| json!({"question": format!("Q{i}?"), "default": "yes"}))
            .collect::<Vec<_>>()
    };
    let mut f = F::new();
    let e = refusal(&mut f, &with(draft(), json!({"questions": q(26)})));
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), &e.detail),
        ("too_many_questions", "questions", &json!(26))
    );
    assert!(e.after.is_none() && f.calls.is_empty());
    let amend = with(
        writer("amend", "m1"),
        json!({"intent": "widget-report", "questions": q(26)}),
    );
    let e = refusal(&mut f, &amend);
    assert_eq!(e.code, "too_many_questions");
    assert!(f.calls.is_empty());
    for (bad, field) in [
        (
            json!([{"question": "", "default": "yes"}]),
            "questions.0.question",
        ),
        (json!([{"question": "Q?"}]), "questions.0.default"),
        (
            json!([{"question": "Q?", "default": "d", "answer": 1}]),
            "questions.0.answer",
        ),
        (
            json!([{"question": "Q?", "default": "d", "by": "me"}]),
            "questions.0.by",
        ),
        (json!({"question": "Q?"}), "questions"),
    ] {
        let e = refusal(&mut f, &with(draft(), json!({"questions": bad})));
        assert_eq!(
            (e.code.as_str(), e.field.as_str()),
            ("invalid_input", field)
        );
    }
    assert!(f.calls.is_empty());
    let mut six = q(6);
    six[1]["answer"] = json!("no");
    six[0]["round"] = json!(1);
    six[0]["focus"] = json!("scope");
    run(
        &mut f,
        &with(
            draft(),
            json!({"entry_mode": "design_first", "questions": six}),
        ),
    );
    let stored = &f.o("widget-report")["questions"];
    assert_eq!(stored.as_array().unwrap().len(), 6);
    assert_eq!(
        stored[0],
        json!({"question": "Q0?", "default": "yes", "answer": ""})
    );
    assert_eq!(stored[1]["answer"], "no");
    assert_eq!(f.o("widget-report")["entry_mode"], "design_first");
    assert_eq!(
        f.o("widget-report")["clarify_rounds"],
        json!([{"index": 1, "round": 1, "focus": "scope"}])
    );
    // Multi-round clarify appends questions without resetting confirmed status; metadata-only
    // amend updates directory/entry_mode/notes/design while preserving confirmed status.
    f.route("q-waive", "widget-report");
    run(
        &mut f,
        &with(
            writer("confirm", "c1"),
            json!({"intent": "widget-report", "by": "q-waive"}),
        ),
    );
    assert_eq!(f.o("widget-report")["status"], "confirmed");
    let round2 = json!([{"question": "Q6?", "default": "maybe", "round": 2, "focus": "edge"}]);
    run(
        &mut f,
        &with(
            writer("clarify", "cl2"),
            json!({"intent": "widget-report", "append": true, "questions": round2}),
        ),
    );
    assert_eq!(f.o("widget-report")["status"], "confirmed");
    assert_eq!(
        f.o("widget-report")["questions"].as_array().unwrap().len(),
        7
    );
    assert_eq!(
        f.o("widget-report")["clarify_rounds"],
        json!([
            {"index": 1, "round": 1, "focus": "scope"},
            {"index": 7, "round": 2, "focus": "edge"}
        ])
    );
    run(
        &mut f,
        &with(
            writer("amend", "am-meta"),
            json!({
                "intent": "widget-report",
                "directory": "/root/workspace/work/widget",
                "entry_mode": "requirements_first",
                "design": "park-kyungchan/lifecycle-platform:specs/widget.md@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }),
        ),
    );
    assert_eq!(f.o("widget-report")["status"], "confirmed");
    assert_eq!(f.o("widget-report")["entry_mode"], "requirements_first");
    assert_eq!(
        f.o("widget-report")["design"],
        "park-kyungchan/lifecycle-platform:specs/widget.md@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    );
}

// spec: specs/ap/intent.md#R6
#[test]
fn r6_a_refusal_says_how_far_the_call_went() {
    // Nothing applied: `after` null, the intent named.
    let mut f = F::new();
    let e = refusal(&mut f, &with(draft(), json!({"origin": "q-gone"})));
    assert_eq!(
        (e.code.as_str(), e.after.as_deref(), e.intent.as_deref()),
        ("origin_not_current", None, Some("widget-report"))
    );
    assert!(e.criteria.is_empty());
    // Refused at the second criterion: after the first, with its key.
    let mut f = F::new();
    f.cut = Some(("add_criterion", 1));
    let e = refusal(&mut f, &draft());
    assert_eq!(e.code, "process_failed");
    assert_eq!(e.after.as_deref(), Some("criterion-1"));
    assert_eq!(e.intent.as_deref(), Some("widget-report"));
    assert_eq!(e.criteria, ["cr1"]);
    // Refused after the draft, before any criterion.
    let mut f = F::new();
    f.cut = Some(("add_criterion", 0));
    let e = refusal(&mut f, &draft());
    assert_eq!((e.after.as_deref(), e.criteria.len()), (Some("draft"), 0));
    // The line on standard error, from the command (refused before any call: `PATH` names no program).
    let twenty_six: Vec<_> = (0..26)
        .map(|_| json!({"question": "Q?", "default": "d"}))
        .collect();
    let (status, out, e) = ap(
        &[],
        with(draft(), json!({"questions": twenty_six}))
            .to_string()
            .as_bytes(),
    );
    assert_eq!((status, out.len()), (Some(2), 0));
    assert_eq!(
        e,
        json!({"error": {"code": "too_many_questions", "field": "questions", "detail": 26, "after": null,
            "intent": "widget-report", "criteria": []}})
    );
}

// spec: specs/ap/intent.md#R7
#[test]
fn r7_a_store_refusal_keeps_its_code_and_object_and_a_used_key_is_intent_exists() {
    let mut f = led();
    let e = refusal(
        &mut f,
        &with(
            writer("confirm", "c9"),
            json!({"intent": "widget-report", "by": "q-free"}),
        ),
    );
    assert_eq!(e.code, "by_not_routed_here");
    assert_eq!(
        e.detail,
        json!({"status": "refused", "code": "submission_criteria", "failed": ["by_not_routed_here"]})
    );
    assert_eq!(e.field, "confirm");
    // The same key under another request id.
    let e = refusal(
        &mut f,
        &with(draft(), json!({"request_id": "d2", "origin": "q-two"})),
    );
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), e.after.as_deref()),
        ("intent_exists", "intent", None)
    );
    assert_eq!(e.detail["code"], "revision_conflict");
    assert_eq!(f.o("q-two")["route"], "unrouted");
    // A request id used with other content.
    let e = refusal(
        &mut f,
        &with(draft(), json!({"outcome": "Something else."})),
    );
    assert_eq!(e.code, "request_id_reused");
}

// spec: specs/ap/intent.md#R8
#[test]
fn r8_actions_carry_their_request_ids_the_client_and_the_actor_without_validate() {
    let mut f = led();
    f.route("q-yes", "widget-report");
    for q in [
        with(
            writer("amend", "m1"),
            json!({"intent": "widget-report", "why": "An invented need."}),
        ),
        with(
            writer("note", "n1"),
            json!({"intent": "widget-report", "notes": "Next: the report."}),
        ),
        assume("s-lead"),
        with(
            writer("confirm", "c1"),
            json!({"intent": "widget-report", "by": "q-yes"}),
        ),
        with(
            writer("criterion", "k1"),
            json!({"do": "add", "intent": "widget-report", "statement": "S", "check": "C"}),
        ),
        with(
            writer("criterion", "k2"),
            json!({"do": "check", "criterion": "cr1", "state": "pass", "evidence": "ok"}),
        ),
        with(
            writer("criterion", "k3"),
            json!({"do": "waive", "criterion": "cr2", "by": "q-yes", "reason": "Not needed."}),
        ),
        with(
            writer("retire", "r1"),
            json!({"intent": "widget-report", "reason": "Replaced."}),
        ),
        with(
            writer("end_delegation", "e1"),
            json!({"request": "q-deleg", "stopped_by": "q-stop"}),
        ),
    ] {
        run(&mut f, &q);
    }
    let ids: Vec<_> = f
        .applies()
        .iter()
        .map(|b| {
            (
                b["action_type"].as_str().unwrap(),
                b["request_id"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        ids,
        [
            ("amend_intent", "m1-amend"),
            ("note_intent", "n1-note"),
            ("assume_intent", "a1-assume"),
            ("confirm_intent", "c1-confirm"),
            ("add_criterion", "k1-criterion"),
            ("check_criterion", "k2-check"),
            ("waive_criterion", "k3-waive"),
            ("retire_intent", "r1-retire"),
            ("end_delegation", "e1-end"),
        ]
    );
    assert!(
        f.applies()
            .iter()
            .all(|b| b["agent"] == "lead" && b["session"] == "s-lead")
    );
    assert!(
        !f.calls
            .iter()
            .any(|c| c.0[1..].contains(&"validate".to_owned()))
    );
    let mut f = F::new();
    run(&mut f, &draft());
    let ids: Vec<_> = f
        .applies()
        .iter()
        .map(|b| b["request_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["d1-draft", "d1-criterion-1", "d1-criterion-2"]);
}

// spec: specs/ap/intent.md#R9
#[test]
fn r9_the_role_goes_only_with_assume_and_a_delegated_confirm_from_the_lead() {
    // Another session: refused before any apply, with the Lead it names.
    for q in [assume("s-other"), delegated("s-other")] {
        let mut f = led();
        let e = refusal(&mut f, &q);
        assert_eq!(
            (e.code.as_str(), &e.detail, e.after.as_deref()),
            ("not_the_lead", &json!("s-lead"), None)
        );
        assert_eq!(f.names(), ["get intent"]);
        assert!(f.log.is_empty());
    }
    // An intent without a Lead, and one that does not exist.
    let mut f = F::new();
    run(&mut f, &draft());
    f.calls.clear();
    let e = refusal(&mut f, &assume("s-lead"));
    assert_eq!((e.code.as_str(), &e.detail), ("not_the_lead", &Value::Null));
    assert_eq!(f.names(), ["get intent"]);
    let e = refusal(&mut F::new(), &assume("s-lead"));
    assert_eq!(e.code, "unknown_intent");
    // The Lead's session: the role goes with the apply, and the engine logs it.
    let mut f = led();
    assert_eq!(run(&mut f, &assume("s-lead"))["status"], "assumed");
    assert_eq!(
        f.names(),
        ["get intent", "apply assume_intent", "get intent"]
    );
    assert_eq!(f.applies()[0]["role"], "lead");
    run(&mut f, &delegated("s-lead"));
    assert_eq!(f.applies()[1]["role"], "lead");
    assert_eq!(f.o("widget-report")["confirmed_delegated"], true);
    // Every other apply carries the role `lead` too (roles.md R3), with no `expected`.
    let mut f = led();
    f.route("q-yes", "widget-report");
    run(
        &mut f,
        &with(
            writer("note", "n1"),
            json!({"intent": "widget-report", "notes": "n"}),
        ),
    );
    run(
        &mut f,
        &with(
            writer("confirm", "c2"),
            json!({"intent": "widget-report", "by": "q-yes"}),
        ),
    );
    run(
        &mut f,
        &with(
            writer("criterion", "k1"),
            json!({"do": "check", "criterion": "cr1", "state": "pass", "evidence": "ok"}),
        ),
    );
    run(
        &mut f,
        &with(
            writer("criterion", "k2"),
            json!({"do": "check", "criterion": "cr2", "state": "pass", "evidence": "ok"}),
        ),
    );
    run(
        &mut f,
        &with(
            writer("close", "x1"),
            json!({"intent": "widget-report", "reason": "Passed."}),
        ),
    );
    run(
        &mut f,
        &with(
            writer("end_delegation", "e1"),
            json!({"request": "q-deleg", "stopped_by": "q-stop"}),
        ),
    );
    assert!(f.applies().iter().all(|b| b["role"] == "lead"));
    assert!(
        f.log
            .iter()
            .all(|(_, _, role)| role.as_deref() == Some("lead")),
        "{:?}",
        f.log
    );
}

// spec: specs/ap/intent.md#R10
#[test]
fn r10_the_role_apply_names_the_revision_it_read_so_a_lead_renamed_in_between_ends_it() {
    let mut f = led();
    let revision = format!("r#{}", f.revisions["widget-report"]);
    run(&mut f, &assume("s-lead"));
    assert_eq!(
        f.applies()[0]["expected"],
        json!([{"id": oid("intent", "widget-report"), "revision": revision}])
    );
    // Renamed between the read and the apply: the engine refuses, and nothing is applied for s-lead.
    for q in [
        with(assume("s-lead"), json!({"request_id": "a2"})),
        delegated("s-lead"),
    ] {
        let mut f = led();
        f.rename = Some("s-new");
        let e = refusal(&mut f, &q);
        assert_eq!(
            (e.code.as_str(), e.after.as_deref()),
            ("revision_conflict", None)
        );
        assert_eq!(f.o("widget-report")["status"], "draft");
        assert!(f.log.is_empty());
    }
}

// spec: specs/ap/intent.md#R11
#[test]
fn r11_ont_role_lead_in_the_environment_refuses_every_writing_call_without_the_role() {
    let ops = [
        with(
            draft(),
            json!({"request_id": "d9", "intent": "other-one", "origin": "q-two"}),
        ),
        with(
            writer("amend", "m1"),
            json!({"intent": "widget-report", "why": "w"}),
        ),
        with(
            writer("note", "n1"),
            json!({"intent": "widget-report", "notes": "n"}),
        ),
        with(
            writer("lead", "l9"),
            json!({"intent": "widget-report", "lead_session": "s-lead", "by": "q-name"}),
        ),
        with(
            writer("confirm", "c1"),
            json!({"intent": "widget-report", "by": "q-yes"}),
        ),
        with(
            writer("criterion", "k1"),
            json!({"do": "add", "intent": "widget-report", "statement": "S", "check": "C"}),
        ),
        with(
            writer("criterion", "k2"),
            json!({"do": "check", "criterion": "cr1", "state": "pass", "evidence": "ok"}),
        ),
        with(
            writer("criterion", "k3"),
            json!({"do": "waive", "criterion": "cr1", "by": "q-name", "reason": "r"}),
        ),
        with(
            writer("close", "x1"),
            json!({"intent": "widget-report", "reason": "r"}),
        ),
        with(
            writer("retire", "r1"),
            json!({"intent": "widget-report", "reason": "r"}),
        ),
        with(
            writer("end_delegation", "e1"),
            json!({"request": "q-deleg", "stopped_by": "q-stop"}),
        ),
    ];
    for q in &ops {
        let mut f = led();
        f.env = vec![("ONT_ROLE".into(), "lead".into())];
        let e = refusal(&mut f, q);
        assert_eq!(
            (e.code.as_str(), e.field.as_str(), e.after.as_deref()),
            ("role_in_environment", "ONT_ROLE", None),
            "{q}"
        );
        assert!(f.calls.is_empty(), "{q}");
    }
    // The role ops: from another session refused as not the Lead, never applied with the variable's role.
    for q in [assume("s-other"), delegated("s-other")] {
        let mut f = led();
        f.env = vec![("ONT_ROLE".into(), "lead".into())];
        assert!(refusal(&mut f, &q).code == "not_the_lead" && f.log.is_empty());
    }
    // From the Lead's session they carry the role themselves.
    let mut f = led();
    f.env = vec![("ONT_ROLE".into(), "lead".into())];
    run(&mut f, &assume("s-lead"));
    // `show` writes nothing and is not refused.
    assert_eq!(
        run(&mut f, &json!({"op": "show", "intent": "widget-report"}))["status"],
        "assumed"
    );
    // Another value of the environment does not change the claim of the body: `lead` (roles.md R3).
    let mut f = led();
    f.env = vec![("ONT_ROLE".into(), "verifier".into())];
    run(&mut f, &ops[2]);
    assert_eq!(
        f.log,
        [("note_intent".into(), "s-lead".into(), Some("lead".into()))]
    );
}

// spec: specs/ap/intent.md#R12
#[test]
fn r12_draft_applies_the_draft_then_each_criterion_in_order_checked_first() {
    let mut f = F::new();
    let v = run(&mut f, &draft());
    assert_eq!(
        f.names(),
        [
            "apply draft_intent",
            "get intent",
            "apply add_criterion",
            "get criterion",
            "apply add_criterion",
            "get criterion"
        ]
    );
    let p = f.applies()[0]["parameters"].clone();
    assert_eq!(p["intent"], oid("intent", "widget-report"));
    assert_eq!(p["origin"], oid("request", "q-start"));
    assert!(p.get("questions").is_none() && p.get("why").is_none());
    assert_eq!(v["criteria"], json!(["cr1", "cr2"]));
    assert_eq!(f.o("cr1")["statement"], "All listed.");
    assert_eq!(f.o("cr2")["baseline"], "none");
    assert!(f.o("cr1").get("baseline").is_none());
    assert_eq!(f.o("q-start")["route"], "intent");
    let c = |n: usize| {
        (0..n)
            .map(|_| json!({"statement": "S", "check": "C"}))
            .collect::<Vec<_>>()
    };
    let mut bad = c(3);
    bad[2]["statement"] = json!("s".repeat(601));
    let mut empty = c(2);
    empty[1]["check"] = json!("");
    let mut long = c(1);
    long[0]["check"] = json!("c".repeat(801));
    let mut base = c(1);
    base[0]["baseline"] = json!("b".repeat(301));
    let mut other = c(1);
    other[0]["state"] = json!("pass");
    for (criteria, field) in [
        (json!([]), "criteria"),
        (json!(c(13)), "criteria"),
        (json!({"statement": "S"}), "criteria"),
        (json!(bad), "criteria.2.statement"),
        (json!(empty), "criteria.1.check"),
        (json!(long), "criteria.0.check"),
        (json!(base), "criteria.0.baseline"),
        (json!(other), "criteria.0.state"),
    ] {
        let mut f = F::new();
        let e = refusal(&mut f, &with(draft(), json!({"criteria": criteria})));
        assert_eq!(
            (e.code.as_str(), e.field.as_str()),
            ("invalid_input", field)
        );
        assert!(f.calls.is_empty());
    }
    let mut f = F::new();
    assert_eq!(
        run(&mut f, &with(draft(), json!({"criteria": c(12)})))["criteria"]
            .as_array()
            .unwrap()
            .len(),
        13
    );
    let mut f = F::new();
    let v = run(&mut f, &without(draft(), "criteria"));
    assert_eq!(
        v,
        json!({
            "intent": "widget-report",
            "outcome": "applied",
            "status": "draft",
            "criteria": ["cr1"],
            "warnings": [{
                "code": "missing_entry_mode",
                "field": "entry_mode",
                "allowed": ["requirements_first", "design_first"]
            }]
        })
    );
    let mut f = F::new();
    let v = run(
        &mut f,
        &with(
            without(draft(), "criteria"),
            json!({"entry_mode": "design_first"}),
        ),
    );
    assert_eq!(
        v,
        json!({"intent": "widget-report", "outcome": "applied", "status": "draft", "criteria": ["cr1"]})
    );
}

// spec: specs/ap/intent.md#R13
#[test]
fn r13_a_repeated_or_cut_draft_adds_what_is_missing_and_nothing_twice() {
    let mut f = F::new();
    let first = run(&mut f, &draft());
    let before = f.objects.clone();
    let again = run(&mut f, &draft());
    assert_eq!(again["outcome"], "already_applied");
    assert_eq!(again["criteria"], first["criteria"]);
    assert_eq!(f.objects, before);
    // Cut between the two criteria, then the same call.
    let mut f = F::new();
    f.cut = Some(("add_criterion", 1));
    let e = refusal(&mut f, &draft());
    assert_eq!(
        (e.after.as_deref(), e.criteria.clone()),
        (Some("criterion-1"), vec!["cr1".to_owned()])
    );
    assert_eq!(f.criteria_of("widget-report").len(), 1);
    let v = run(&mut f, &draft());
    assert_eq!(v["outcome"], "already_applied");
    assert_eq!(v["criteria"], json!(["cr1", "cr2"]));
    assert_eq!(f.criteria_of("widget-report").len(), 2);
    // Cut after the draft.
    let mut f = F::new();
    f.cut = Some(("add_criterion", 0));
    refusal(&mut f, &draft());
    assert_eq!(f.criteria_of("widget-report").len(), 0);
    run(&mut f, &draft());
    assert_eq!(f.criteria_of("widget-report").len(), 2);
}

// spec: specs/ap/intent.md#R14
#[test]
fn r14_every_apply_is_read_back_and_answered_with_the_status_read() {
    let mut f = led();
    f.route("q-yes", "widget-report");
    let confirm = with(
        writer("confirm", "c1"),
        json!({"intent": "widget-report", "by": "q-yes"}),
    );
    assert_eq!(
        run(&mut f, &confirm),
        json!({"intent": "widget-report", "outcome": "applied", "status": "confirmed"})
    );
    assert_eq!(
        f.names(),
        ["search criterion", "apply confirm_intent", "get intent"]
    );
    let add = with(
        writer("criterion", "k1"),
        json!({"do": "add", "intent": "widget-report", "statement": "S", "check": "C"}),
    );
    assert_eq!(
        run(&mut f, &add),
        json!({"criterion": "cr3", "intent": "widget-report", "outcome": "applied", "state": "open"})
    );
    let end = with(
        writer("end_delegation", "e1"),
        json!({"request": "q-deleg", "stopped_by": "q-stop"}),
    );
    assert_eq!(
        run(&mut f, &end),
        json!({"request": "q-deleg", "outcome": "applied", "status": "superseded"})
    );
    // A confirmation repeated after an amendment: the same request answers what the store holds.
    run(
        &mut f,
        &with(
            writer("amend", "m1"),
            json!({"intent": "widget-report", "why": "w"}),
        ),
    );
    assert_eq!(
        run(&mut f, &confirm),
        json!({"intent": "widget-report", "outcome": "already_applied", "status": "draft"})
    );
    // A read back that finds nothing is unreadable, after the step.
    struct Lost(F);
    impl System for Lost {
        fn call(&mut self, p: &str, a: &[String], i: &Value, ms: u64) -> Answer {
            match a[0].as_str() {
                "get" => refused(json!({"code": "unavailable"})),
                _ => self.0.call(p, a, i, ms),
            }
        }
        fn environment(&self) -> Vec<(String, String)> {
            vec![]
        }
    }
    let mut lost = Lost(F::new());
    let e = execute(&mut lost, None, &draft()).expect_err("unreadable");
    assert_eq!(
        (e.code.as_str(), e.after.as_deref()),
        ("store_answer_unreadable", Some("draft"))
    );
}

// spec: specs/ap/intent.md#R15
#[test]
fn r15_amend_note_lead_close_retire_and_end_apply_their_actions() {
    let mut f = led();
    let amend = with(
        writer("amend", "m1"),
        json!({"intent": "widget-report", "outcome": "New.", "questions": [{"question": "Q?", "default": "d"}]}),
    );
    run(&mut f, &amend);
    assert_eq!(
        f.applies()[0]["parameters"],
        json!({"intent": oid("intent", "widget-report"), "outcome": "New.", "questions": [{"question": "Q?", "default": "d", "answer": ""}]})
    );
    for (q, field) in [
        (with(amend.clone(), json!({"origin": "q-two"})), "origin"),
        (with(amend.clone(), json!({"criteria": []})), "criteria"),
    ] {
        assert_eq!(refusal(&mut f, &q).field, field);
    }
    run(
        &mut f,
        &with(
            writer("note", "n1"),
            json!({"intent": "widget-report", "notes": "Next."}),
        ),
    );
    assert_eq!(f.o("widget-report")["notes"], "Next.");
    // The first Lead is named without any role.
    let mut g = F::new();
    run(&mut g, &draft());
    g.route("q-name", "widget-report");
    let v = run(
        &mut g,
        &with(
            writer("lead", "l1"),
            json!({"intent": "widget-report", "lead_session": "s-x", "by": "q-name"}),
        ),
    );
    assert_eq!(v["status"], "draft");
    let p = &g.applies()[3]["parameters"];
    assert_eq!(
        *p,
        json!({"intent": oid("intent", "widget-report"), "session": "s-x", "by": oid("request", "q-name")})
    );
    assert_eq!(g.o("widget-report")["lead_session"], "s-x");
    let e = refusal(
        &mut g,
        &with(
            writer("lead", "l2"),
            json!({"intent": "widget-report", "lead_session": "s-y", "by": "q-free"}),
        ),
    );
    assert_eq!(e.code, "by_not_routed_here");
    let e = refusal(
        &mut f,
        &with(
            writer("close", "x1"),
            json!({"intent": "widget-report", "reason": "r"}),
        ),
    );
    assert_eq!(e.code, "intent_not_confirmed");
    run(
        &mut f,
        &with(
            writer("retire", "r1"),
            json!({"intent": "widget-report", "reason": "Replaced."}),
        ),
    );
    assert_eq!(f.o("widget-report")["status"], "retired");
    let p = &f.applies().last().unwrap()["parameters"];
    assert_eq!(
        *p,
        json!({"intent": oid("intent", "widget-report"), "reason": "Replaced."})
    );
    run(
        &mut f,
        &with(
            writer("end_delegation", "e1"),
            json!({"request": "q-deleg", "stopped_by": "q-stop"}),
        ),
    );
    let p = &f.applies().last().unwrap()["parameters"];
    assert_eq!(
        *p,
        json!({"request": oid("request", "q-deleg"), "stopped_by": oid("request", "q-stop")})
    );
}

// spec: specs/ap/intent.md#R16
#[test]
fn r16_confirm_has_exactly_one_of_by_and_delegation() {
    let base = with(writer("confirm", "c1"), json!({"intent": "widget-report"}));
    for (q, field) in [
        (base.clone(), "by"),
        (
            with(
                base.clone(),
                json!({"by": "q-yes", "delegation": "q-deleg", "reason": "r"}),
            ),
            "delegation",
        ),
        (
            with(base.clone(), json!({"by": "q-yes", "reason": "r"})),
            "reason",
        ),
        (
            with(base.clone(), json!({"delegation": "q-deleg"})),
            "reason",
        ),
    ] {
        let mut f = led();
        let e = refusal(&mut f, &q);
        assert_eq!(
            (e.code.as_str(), e.field.as_str()),
            ("invalid_input", field)
        );
        assert!(f.calls.is_empty());
    }
    // `by` reads the criteria (R32) and applies confirm_intent without `expected` and without reading the Lead.
    let mut f = led();
    f.route("q-yes", "widget-report");
    run(&mut f, &with(base.clone(), json!({"by": "q-yes"})));
    assert_eq!(
        f.names(),
        ["search criterion", "apply confirm_intent", "get intent"]
    );
    assert!(f.applies()[0].get("expected").is_none());
    assert_eq!(f.o("widget-report")["confirmed_delegated"], false);
    // An order said before the last amendment does not confirm.
    let mut f = led();
    f.route("q-old", "widget-report");
    assert_eq!(
        refusal(&mut f, &with(base, json!({"by": "q-old"}))).code,
        "by_older_than_amendment"
    );
}

// spec: specs/ap/intent.md#R17
#[test]
fn r17_criterion_adds_checks_and_waives() {
    let mut f = led();
    let add = with(
        writer("criterion", "k1"),
        json!({"do": "add", "intent": "widget-report", "statement": "S", "check": "C", "baseline": "0"}),
    );
    run(&mut f, &add);
    assert_eq!(
        f.applies()[0]["parameters"],
        json!({"intent": oid("intent", "widget-report"), "statement": "S", "check": "C", "baseline": "0"})
    );
    for (q, field) in [
        (with(add.clone(), json!({"statement": ""})), "statement"),
        (
            with(add.clone(), json!({"check": "c".repeat(801)})),
            "check",
        ),
        (with(add.clone(), json!({"criterion": "cr1"})), "criterion"),
    ] {
        assert_eq!(refusal(&mut f, &q).field, field);
    }
    let check = with(
        writer("criterion", "k2"),
        json!({"do": "check", "criterion": "cr1", "state": "fail", "evidence": "1 of 2"}),
    );
    assert_eq!(run(&mut f, &check)["state"], "fail");
    assert_eq!(f.o("cr1")["evidence"], "1 of 2");
    let waive = with(
        writer("criterion", "k3"),
        json!({"do": "waive", "criterion": "cr1", "by": "q-free", "reason": "r"}),
    );
    assert_eq!(refusal(&mut f, &waive).code, "by_not_routed_here");
    let waive = with(waive, json!({"request_id": "k4", "by": "q-name"}));
    let v = run(&mut f, &waive);
    assert_eq!(
        v,
        json!({"criterion": "cr1", "intent": "widget-report", "outcome": "applied", "state": "waived"})
    );
    let names: Vec<_> = f
        .applies()
        .iter()
        .map(|b| b["action_type"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "add_criterion",
            "check_criterion",
            "waive_criterion",
            "waive_criterion"
        ]
    );
}

fn show(f: &mut F) -> Value {
    run(f, &json!({"op": "show", "intent": "widget-report"}))
}
// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_reads_the_intent_its_criteria_and_its_requests_and_writes_nothing() {
    let mut f = led();
    f.route("q-yes", "widget-report");
    f.route("q-two", "other-one");
    // Schema 24: a request routed to the intent as its subject is shown too; one routed to a unit of the same key is not.
    f.route_subject("q-free", oid("intent", "widget-report"));
    f.route_subject("q-stop", oid("unit", "widget-report"));
    f.route_subject("q-waive", oid("intent", "other-one"));
    f.calls.clear();
    let v = show(&mut f);
    assert_eq!(f.calls.len(), 1);
    assert_eq!(f.calls[0].0, ["read"]);
    assert_eq!(f.calls[0].1["domain"], "work");
    let reads = f.calls[0].1["reads"].as_array().unwrap();
    assert_eq!(reads.len(), 5);
    assert_eq!(
        reads[1]["request"]["where"],
        json!({"all": [{"eq": ["intent", oid("intent", "widget-report")]}]})
    );
    assert_eq!(reads[1]["request"]["limit"], 100);
    assert_eq!(
        reads[2]["request"]["where"],
        json!({"all": [{"eq": ["intent", oid("intent", "widget-report")]}, {"eq": ["status", "current"]}, {"eq": ["route", "intent"]}]})
    );
    assert_eq!(
        reads[2]["request"]["select"],
        json!(["intent", "topic", "kind", "said_at", "words_verified"])
    );
    assert_eq!(reads[2]["request"]["limit"], 1000);
    assert_eq!(
        reads[3]["request"]["where"],
        json!({"all": [{"eq": ["subject", oid("intent", "widget-report")]}, {"eq": ["status", "current"]}, {"eq": ["route", "subject"]}]})
    );
    assert_eq!(
        reads[3]["request"]["select"],
        json!(["subject", "topic", "kind", "said_at", "words_verified"])
    );
    assert_eq!(reads[3]["request"]["limit"], 1000);
    assert_eq!(reads[4]["request"]["param_intent_key"], "widget-report");
    assert!(f.applies().is_empty());
    let keys = |v: &Value, k: &str| {
        v[k].as_array()
            .unwrap()
            .iter()
            .map(|c| {
                c[if k == "criteria" {
                    "criterion"
                } else {
                    "request"
                }]
                .clone()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&v, "criteria"), [json!("cr1"), json!("cr2")]);
    // Only the requests routed to this intent, by the time they were said.
    assert_eq!(
        keys(&v, "requests"),
        [
            json!("q-start"),
            json!("q-name"),
            json!("q-yes"),
            json!("q-free")
        ]
    );
    // Every page via the fallback single-call path, sorted by time then key.
    let mut f = led();
    for i in 0..20 {
        let at = if i % 2 == 0 {
            "2026-11-17T09:00:00Z"
        } else {
            "2026-11-17T08:00:00Z"
        };
        f.put(
            &format!("zc{i:02}"),
            json!({"object_type": "criterion", "intent": oid("intent", "widget-report"),
            "statement": "S", "check": "C", "state": "open", "added_at": at}),
        );
    }
    f.read_override = Some(ReadOverride::json(
        false,
        json!({"status": "refused", "code": "invalid_argument"}),
    ));
    f.calls.clear();
    let v = show(&mut f);
    assert_eq!(
        f.names()
            .iter()
            .filter(|n| *n == "search criterion")
            .count(),
        2
    );
    let got = keys(&v, "criteria");
    assert_eq!(got.len(), 22);
    assert_eq!(got[0], "zc01");
    assert_eq!(got[9], "zc19");
    assert_eq!(got[10], "zc00");
    assert_eq!(&got[20..], [json!("cr1"), json!("cr2")]);
    // Unqualified is refused; an intent that does not exist is unknown.
    let mut f = led();
    f.unqualified = true;
    let e = refusal(&mut f, &json!({"op": "show", "intent": "widget-report"}));
    assert_eq!(
        (e.code.as_str(), e.field.as_str()),
        ("store_answer_unqualified", "criteria")
    );
    let e = refusal(
        &mut F::new(),
        &json!({"op": "show", "intent": "widget-report"}),
    );
    assert_eq!(e.code, "unknown_intent");
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_prints_the_criteria_of_a_draft_in_the_order_it_listed_them() {
    // Three criteria of one call: the same second, and keys (hashes) in another order than the draft's.
    let mut f = F::new();
    f.keys = vec!["k-zz", "k-aa", "k-mm"];
    let q = with(
        draft(),
        json!({"criteria": [{"statement": "First.", "check": "c1"}, {"statement": "Second.", "check": "c2"},
            {"statement": "First use: third.", "check": "c3"}]}),
    );
    run(&mut f, &q);
    let keys = |v: &Value| {
        let found = v["criteria"].as_array().unwrap().iter();
        found.map(|c| c["criterion"].clone()).collect::<Vec<_>>()
    };
    // The log is read to its end, a page at a time when `ont read` lacks a criterion.
    for page in [200, 1] {
        f.page = page;
        f.calls.clear();
        let v = show(&mut f);
        assert_eq!(keys(&v), [json!("k-zz"), json!("k-aa"), json!("k-mm")]);
        let logs = f.calls.iter().filter(|c| c.0[0] == "log").count();
        assert_eq!(logs, if page == 1 { 3 } else { 0 });
        if page == 200 {
            assert_eq!(f.calls.len(), 1);
            assert_eq!(f.calls[0].0, ["read"]);
        }
        assert!(f.applies().is_empty());
    }
    let text = text_of(&show(&mut f));
    let at = |w: &str| text.find(w).unwrap();
    assert!(
        at("[open] First.") < at("[open] Second.")
            && at("[open] Second.") < at("[open] First use: third.")
    );
    // A criterion added later comes last.
    run(
        &mut f,
        &with(
            writer("criterion", "k9"),
            json!({"do": "add", "intent": "widget-report", "statement": "Later.", "check": "c4"}),
        ),
    );
    assert_eq!(
        keys(&show(&mut f)),
        [json!("k-zz"), json!("k-aa"), json!("k-mm"), json!("cr4")]
    );
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_skips_log_for_zero_or_one_criterion_and_preserves_unlogged_before_logged() {
    let keys = |v: &Value| {
        v["criteria"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["criterion"].clone())
            .collect::<Vec<_>>()
    };
    // 0 criteria: zero `ont log` calls.
    let mut f = F::new();
    f.put(
        "widget-report",
        json!({"object_type": "intent", "status": "draft", "outcome": "O", "first_user": "U"}),
    );
    f.calls.clear();
    let v = show(&mut f);
    assert!(keys(&v).is_empty());
    assert_eq!(f.calls.iter().filter(|c| c.0[0] == "log").count(), 0);

    // 1 criterion: zero `ont log` calls.
    f.put(
        "k-only",
        json!({"object_type": "criterion", "intent": oid("intent", "widget-report"),
            "statement": "One.", "check": "c1", "state": "open", "added_at": "2026-11-17T12:00:01Z"}),
    );
    f.calls.clear();
    let v = show(&mut f);
    assert_eq!(keys(&v), [json!("k-only")]);
    assert_eq!(f.calls.iter().filter(|c| c.0[0] == "log").count(), 0);

    // R18 contract: an unlogged criterion with a LATER distinct `added_at` MUST still sort ahead
    // of a logged criterion with an earlier `added_at`.
    let mut f = F::new();
    f.keys = vec!["c-logged"];
    f.now = "2026-11-17T12:00:01Z".into();
    run(
        &mut f,
        &with(
            draft(),
            json!({"criteria": [{"statement": "First use: logged.", "check": "c1"}]}),
        ),
    );
    // Inject an unlogged criterion with a strictly later distinct timestamp.
    f.put(
        "c-unlogged",
        json!({"object_type": "criterion", "intent": oid("intent", "widget-report"),
            "statement": "Unlogged.", "check": "c2", "state": "open", "added_at": "2026-11-17T12:00:02Z"}),
    );
    f.calls.clear();
    let v = show(&mut f);
    assert_eq!(
        keys(&v),
        [json!("c-unlogged"), json!("c-logged")],
        "R18 requires unlogged criteria ahead of logged criteria even with distinct timestamps"
    );
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_breaks_early_once_all_criteria_found_without_reading_trailing_log_pages() {
    let mut f = F::new();
    // Seed 5 older unrelated `add_criterion` log rows that sit on trailing pages.
    for i in 0..5 {
        f.rows.push(json!({
            "action_type": "add_criterion",
            "outcome": "applied",
            "parameters": {"intent": oid("intent", "other-intent")},
            "edits": [{"change": "initial", "id": oid("criterion", &format!("old-{i}"))}]
        }));
    }
    // Draft with one early criterion at 12:00:01Z, then two tied at 12:00:02Z (`k-zz`, `k-aa`),
    // then one later distinct criterion at 12:00:03Z (`c-late`).
    f.keys = vec!["c-early", "k-zz", "k-aa", "c-late"];
    f.now = "2026-11-17T12:00:01Z".into();
    run(
        &mut f,
        &with(
            draft(),
            json!({"criteria": [{"statement": "First use: early.", "check": "c0"}]}),
        ),
    );
    f.now = "2026-11-17T12:00:02Z".into();
    run(
        &mut f,
        &with(
            writer("criterion", "t1"),
            json!({"do": "add", "intent": "widget-report", "statement": "Tie1.", "check": "c1"}),
        ),
    );
    run(
        &mut f,
        &with(
            writer("criterion", "t2"),
            json!({"do": "add", "intent": "widget-report", "statement": "Tie2.", "check": "c2"}),
        ),
    );
    f.now = "2026-11-17T12:00:03Z".into();
    run(
        &mut f,
        &with(
            writer("criterion", "t3"),
            json!({"do": "add", "intent": "widget-report", "statement": "Late.", "check": "c3"}),
        ),
    );

    // Total log rows = 5 older + 4 of widget-report = 9 pages when page = 1.
    // Newest-first pages: [c-late], [k-aa], [k-zz], [c-early], [old-4..old-0].
    // Must stop after page 4 once all 4 criteria are found, without scanning pages 5..9!
    f.page = 1;
    f.calls.clear();
    let v = show(&mut f);
    let got: Vec<Value> = v["criteria"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["criterion"].clone())
        .collect();
    assert_eq!(
        got,
        [
            json!("c-early"),
            json!("k-zz"),
            json!("k-aa"),
            json!("c-late")
        ]
    );
    let log_calls: Vec<&Value> = f
        .calls
        .iter()
        .filter(|c| c.0[0] == "log")
        .map(|c| &c.1)
        .collect();
    assert_eq!(
        log_calls.len(),
        4,
        "must stop paging ont log as soon as all intent criteria are found"
    );
    assert_eq!(log_calls[0]["limit"], 1000);
    assert_eq!(log_calls[0]["param_intent_key"], "widget-report");
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_pushes_param_intent_key_and_selects_request_fields_with_exact_ordering() {
    let mut f = F::new();
    // Seed 50 newer unrelated `add_criterion` log rows after our intent's criteria;
    // with `param_intent_key` pushdown, `ont log` returns only `widget-report`'s rows
    // in a single page without scanning unrelated intents.
    f.keys = vec!["k-zz", "k-aa", "k-mm"];
    f.now = "2026-11-17T12:00:01Z".into();
    run(
        &mut f,
        &with(
            draft(),
            json!({"criteria": [
                {"statement": "First.", "check": "c1"},
                {"statement": "Second.", "check": "c2"},
                {"statement": "First use: third.", "check": "c3"}
            ]}),
        ),
    );
    for i in 0..50 {
        f.rows.push(json!({
            "action_type": "add_criterion",
            "outcome": "applied",
            "parameters": {"intent": oid("intent", "other-intent")},
            "edits": [{"change": "initial", "id": oid("criterion", &format!("other-{i}"))}]
        }));
    }
    f.route("q-old", "widget-report");
    f.route_subject("q-free", oid("intent", "widget-report"));
    f.route("q-two", "other-intent");
    f.page = 10;
    f.calls.clear();

    let v = show(&mut f);
    let criteria: Vec<&str> = v["criteria"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["criterion"].as_str().unwrap())
        .collect();
    assert_eq!(criteria, ["k-zz", "k-aa", "k-mm"]);
    let requests: Vec<&str> = v["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["request"].as_str().unwrap())
        .collect();
    assert_eq!(requests, ["q-start", "q-old", "q-free"]);
    let reads = f.calls[0].1["reads"].as_array().unwrap();
    assert_eq!(f.calls.len(), 1);
    assert_eq!(f.calls[0].0, ["read"]);
    assert_eq!(
        reads[2]["request"]["where"],
        json!({"all": [{"eq": ["intent", oid("intent", "widget-report")]}, {"eq": ["status", "current"]}, {"eq": ["route", "intent"]}]})
    );
    assert_eq!(
        reads[2]["request"]["select"],
        json!(["intent", "topic", "kind", "said_at", "words_verified"])
    );
    assert_eq!(reads[2]["request"]["limit"], 1000);
    assert_eq!(
        reads[3]["request"]["where"],
        json!({"all": [{"eq": ["subject", oid("intent", "widget-report")]}, {"eq": ["status", "current"]}, {"eq": ["route", "subject"]}]})
    );
    assert_eq!(
        reads[3]["request"]["select"],
        json!(["subject", "topic", "kind", "said_at", "words_verified"])
    );
    assert_eq!(reads[3]["request"]["limit"], 1000);
    assert_eq!(
        reads[4]["request"]["param_intent_key"], "widget-report",
        "pushdown must skip unrelated intents"
    );
}

// spec: specs/ap/intent.md#R19
#[test]
fn r19_show_answers_the_intent_as_stored_and_how_it_was_confirmed() {
    let mut f = led();
    let v = show(&mut f);
    for (k, x) in f.o("widget-report").as_object().unwrap() {
        if k != "object_type" {
            assert_eq!(&v[k], x, "{k}");
        }
    }
    assert_eq!(v["intent"], "widget-report");
    assert_eq!(v["confirmed"], "no");
    assert_eq!(
        v["criteria"][1],
        json!({"criterion": "cr2", "statement": "First use: a reader has built it.", "check": "make report", "baseline": "none",
            "state": "open", "evidence": null, "checked_at": null})
    );
    assert_eq!(
        v["requests"][0],
        json!({"request": "q-start", "topic": "walk/one", "kind": "order", "said_at": "2026-11-17T11:00:00Z", "words_verified": true})
    );
    run(&mut f, &delegated("s-lead"));
    assert_eq!(show(&mut f)["confirmed"], "by delegation");
    let mut f = led();
    f.route("q-yes", "widget-report");
    run(
        &mut f,
        &with(
            writer("confirm", "c1"),
            json!({"intent": "widget-report", "by": "q-yes"}),
        ),
    );
    assert_eq!(show(&mut f)["confirmed"], "by the user");
    for c in ["cr1", "cr2"] {
        f.modify(c, json!({"state": "pass"}));
    }
    run(
        &mut f,
        &with(
            writer("close", "x1"),
            json!({"intent": "widget-report", "reason": "Passed."}),
        ),
    );
    assert_eq!(show(&mut f)["confirmed"], "by the user");
}

// spec: specs/ap/intent.md#R20
#[test]
fn r20_show_text_prints_plain_lines() {
    let mut f = led();
    let amend = with(
        writer("amend", "m1"),
        json!({"intent": "widget-report", "not_included": "No charts.",
            "questions": [{"question": "Which format?", "default": "Markdown"}]}),
    );
    run(&mut f, &amend);
    run(
        &mut f,
        &with(
            writer("note", "n1"),
            json!({"intent": "widget-report", "notes": "Next: the report."}),
        ),
    );
    f.modify("cr1", json!({"state": "pass"}));
    run(&mut f, &assume("s-lead"));
    assert_eq!(
        text_of(&show(&mut f)),
        "widget-report assumed (assumed: The user is away.)\noutcome: Every widget is listed.\nfirst user: An invented reader.\n\
         not included: No charts.\nquestion: Which format? (default: Markdown; answer: )\n\
         [pass] All listed. — count rows\n[open] First use: a reader has built it. — make report\nnotes: Next: the report.\n"
    );
    let mut f = led();
    run(&mut f, &delegated("s-lead"));
    let text = text_of(&show(&mut f));
    assert!(
        text.starts_with("widget-report confirmed (confirmed by delegation)\noutcome: "),
        "{text}"
    );
    assert!(
        !text.contains("not included") && !text.contains("notes:") && !text.contains("question:")
    );
}

// spec: specs/ap/intent.md#R21
#[test]
fn r21_store_busy_is_asked_again_five_times_and_nothing_else_is() {
    let mut f = F::new();
    f.busy = 5;
    run(&mut f, &draft());
    assert_eq!(f.pauses, 5);
    let mut f = F::new();
    f.busy = 6;
    let e = refusal(&mut f, &draft());
    assert_eq!((e.code.as_str(), f.calls.len()), ("store_busy", 6));
    let mut f = led();
    let e = refusal(
        &mut f,
        &with(
            writer("close", "x1"),
            json!({"intent": "widget-report", "reason": "r"}),
        ),
    );
    assert_eq!(
        (e.code.as_str(), f.calls.len(), f.pauses),
        ("intent_not_confirmed", 2, 0)
    );
}

// spec: specs/ap/intent.md#R22
#[test]
fn r22_only_the_schema_actions_of_the_verb_write() {
    let mut f = led();
    f.route("q-yes", "widget-report");
    for q in [
        with(
            writer("amend", "m1"),
            json!({"intent": "widget-report", "why": "w"}),
        ),
        with(
            writer("note", "n1"),
            json!({"intent": "widget-report", "notes": "n"}),
        ),
        assume("s-lead"),
        delegated("s-lead"),
        with(
            writer("criterion", "k1"),
            json!({"do": "check", "criterion": "cr1", "state": "pass", "evidence": "ok"}),
        ),
        with(
            writer("criterion", "k2"),
            json!({"do": "waive", "criterion": "cr2", "by": "q-yes", "reason": "r"}),
        ),
        with(
            writer("close", "x1"),
            json!({"intent": "widget-report", "reason": "r"}),
        ),
        with(
            writer("end_delegation", "e1"),
            json!({"request": "q-deleg", "stopped_by": "q-stop"}),
        ),
        json!({"op": "show", "intent": "widget-report"}),
    ] {
        run(&mut f, &q);
    }
    // The fake asserts every apply is one of the verb's actions and panics on any other program or command.
    assert!(
        f.applies()
            .iter()
            .all(|b| WRITERS.contains(&b["action_type"].as_str().unwrap()))
    );
    assert!(
        f.calls
            .iter()
            .all(|c| ["action", "get", "search", "read", "log"].contains(&c.0[0].as_str()))
    );
    assert_eq!(f.o("widget-report")["status"], "met");
}

/// A confirmed intent `widget-report` with three questions, the first answered, its Lead `s-lead`.
fn asked() -> F {
    let mut f = F::new();
    let questions = json!([{"question": "Which?", "default": "a", "answer": "b"},
        {"question": "When?", "default": "now"}, {"question": "Who?", "default": "me"}]);
    run(&mut f, &with(draft(), json!({"questions": questions})));
    f.route("q-name", "widget-report");
    f.route("q-yes", "widget-report");
    for q in [
        with(
            writer("lead", "l1"),
            json!({"intent": "widget-report", "lead_session": "s-lead", "by": "q-name"}),
        ),
        with(
            writer("confirm", "c1"),
            json!({"intent": "widget-report", "by": "q-yes"}),
        ),
    ] {
        run(&mut f, &q);
    }
    f.route("q-free", "widget-report");
    f.calls.clear();
    f.log.clear();
    f
}
fn answer(rid: &str, answers: Value) -> Value {
    with(
        writer("answer", rid),
        json!({"intent": "widget-report", "by": "q-free", "answers": answers}),
    )
}

// spec: specs/ap/intent.md#R24
#[test]
fn r24_answer_questions_changes_only_the_named_answers_and_keeps_the_confirmation() {
    let mut f = asked();
    let before = f.o("widget-report").clone();
    assert_eq!(before["status"], "confirmed");
    let q = answer(
        "a1",
        json!([{"question": 3, "answer": "you"}, {"question": 2, "answer": "later"}]),
    );
    let v = run(&mut f, &q);
    assert_eq!(
        v,
        json!({"intent": "widget-report", "outcome": "applied", "status": "confirmed"})
    );
    // One read, one apply, one read back.
    assert_eq!(
        f.names(),
        ["get intent", "apply answer_questions", "get intent"]
    );
    let b = &f.applies()[0];
    assert_eq!(b["request_id"], "a1-answer");
    assert_eq!(
        (&b["role"], &b["agent"], &b["session"]),
        (&json!("lead"), &json!("lead"), &json!("s-lead"))
    );
    assert!(b.get("expected").is_none());
    assert_eq!(
        b["parameters"],
        json!({"intent": oid("intent", "widget-report"), "by": oid("request", "q-free"),
            "questions": [{"question": "Which?", "default": "a", "answer": "b"},
                {"question": "When?", "default": "now", "answer": "later"},
                {"question": "Who?", "default": "me", "answer": "you"}]})
    );
    // Nothing but the answers changed: the status and the confirmation are as they were.
    let after = f.o("widget-report");
    for k in [
        "status",
        "amended_at",
        "confirmed_by",
        "confirmed_delegated",
        "confirmed_at",
    ] {
        assert_eq!(after[k], before[k], "{k}");
    }
    assert_eq!(after["questions"][1]["answer"], "later");
    assert_eq!(after["questions"][0], before["questions"][0]);
    // The same request repeated applies nothing again; an amendment still clears the confirmation.
    assert_eq!(run(&mut f, &q)["outcome"], "already_applied");
    let amend = with(
        writer("amend", "m1"),
        json!({"intent": "widget-report", "why": "w"}),
    );
    assert_eq!(run(&mut f, &amend)["status"], "draft");
    assert!(f.o("widget-report")["confirmed_by"].is_null());
}

// spec: specs/ap/intent.md#R23
#[test]
fn r23_answer_questions_refuses_a_bad_shape_or_position_before_any_apply() {
    let mut f = asked();
    let one = json!({"question": 1, "answer": "x"});
    // A shape the request itself breaks: no call at all.
    for (answers, field) in [
        (json!([]), "answers"),
        (json!({"question": 1}), "answers"),
        (json!([one, one, one, one, one, one]), "answers"),
        (
            json!([{"question": 0, "answer": "x"}]),
            "answers.0.question",
        ),
        (
            json!([{"question": "1", "answer": "x"}]),
            "answers.0.question",
        ),
        (
            json!([{"question": 1.5, "answer": "x"}]),
            "answers.0.question",
        ),
        (
            json!([{"question": -1, "answer": "x"}]),
            "answers.0.question",
        ),
        (json!([{"question": 1}]), "answers.0.answer"),
        (json!([{"question": 1, "answer": ""}]), "answers.0.answer"),
        (
            json!([{"question": 1, "answer": "é".repeat(301)}]),
            "answers.0.answer",
        ),
        (
            json!([{"question": 1, "answer": "x", "default": "y"}]),
            "answers.0.default",
        ),
        (json!([one, {"question": 1, "answer": "y"}]), "answers"),
    ] {
        let e = refusal(&mut f, &answer("a1", answers.clone()));
        assert_eq!(
            (e.code.as_str(), e.field.as_str()),
            ("invalid_input", field),
            "{answers}"
        );
        assert!(e.after.is_none());
        assert!(f.calls.is_empty(), "{answers}");
    }
    let e = refusal(&mut f, &without(answer("a1", json!([one])), "by"));
    assert_eq!((e.code.as_str(), e.field.as_str()), ("invalid_input", "by"));
    let e = refusal(
        &mut f,
        &with(answer("a1", json!([one])), json!({"extra": 1})),
    );
    assert_eq!(e.field, "extra");
    assert!(f.calls.is_empty());
    // 600 bytes are fine; a position the stored list does not have is refused after the read, before any apply.
    let e = refusal(
        &mut f,
        &answer("a2", json!([one, {"question": 4, "answer": "x"}])),
    );
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), &e.detail),
        ("invalid_input", "answers", &json!({"question": 4}))
    );
    assert!(e.after.is_none());
    assert_eq!(f.names(), ["get intent"]);
    assert!(f.log.is_empty());
    let long = json!([{"question": 2, "answer": "x".repeat(600)}]);
    assert_eq!(run(&mut f, &answer("a3", long))["outcome"], "applied");
    // An intent the store does not have.
    let e = refusal(
        &mut f,
        &with(answer("a4", json!([one])), json!({"intent": "nothing"})),
    );
    assert_eq!(
        (e.code.as_str(), e.intent.as_deref()),
        ("unknown_intent", Some("nothing"))
    );
}

// spec: specs/ap/intent.md#R24
#[test]
fn r24_answer_questions_passes_on_the_store_refusals_and_ont_role_refuses_it() {
    for (by, code) in [
        ("q-stop", "by_not_the_users_word"),
        ("q-two", "by_not_routed_here"),
    ] {
        let mut f = asked();
        let q = with(
            answer("a1", json!([{"question": 2, "answer": "x"}])),
            json!({"by": by}),
        );
        let e = refusal(&mut f, &q);
        assert_eq!((e.code.as_str(), e.after.as_deref()), (code, None), "{by}");
        assert_eq!(f.o("widget-report")["questions"][1]["answer"], "");
    }
    let mut f = asked();
    run(
        &mut f,
        &with(
            writer("retire", "x1"),
            json!({"intent": "widget-report", "reason": "r"}),
        ),
    );
    let e = refusal(
        &mut f,
        &answer("a1", json!([{"question": 2, "answer": "x"}])),
    );
    assert_eq!(
        (e.code.as_str(), e.after.as_deref()),
        ("intent_closed", None)
    );
    let mut f = asked();
    f.env = vec![("ONT_ROLE".into(), "lead".into())];
    let e = refusal(
        &mut f,
        &answer("a1", json!([{"question": 2, "answer": "x"}])),
    );
    assert_eq!(e.code, "role_in_environment");
    assert!(f.calls.is_empty());
}

// spec: specs/ap/intent.md#R25
#[test]
fn r25_a_design_named_by_its_absolute_path_keeps_the_intent() {
    let mut f = led();
    let design = "/invented/nowhere/DESIGN.md";
    f.files.insert(design.into(), TABLE.as_bytes().to_vec());
    let before = f.o("widget-report").clone();
    let q = with(
        writer("design", "g1"),
        json!({"intent": "widget-report", "design": design}),
    );
    let v = run(&mut f, &q);
    assert_eq!(
        v,
        json!({
            "intent": "widget-report",
            "outcome": "applied",
            "status": before["status"],
            "warnings": [{"code": "design_null_hypothesis_missing", "field": "design", "detail": Value::Null}],
        })
    );
    let b = f.applies()[0].clone();
    assert_eq!(
        (&b["action_type"], &b["request_id"], &b["role"]),
        (&json!("name_design"), &json!("g1-design"), &json!("lead"))
    );
    assert_eq!(
        b["parameters"],
        json!({"intent": oid("intent", "widget-report"), "design": design})
    );
    assert!(b.get("expected").is_none());
    // The intent has no unit yet: its lane is `objective`, and its design's section `## Ontology` was read.
    assert_eq!(
        f.names()[..2],
        ["render units_of_intent", "apply name_design"]
    );
    // The status, the amendment and the confirmation stay.
    let after = f.o("widget-report");
    assert_eq!(after["design"], design);
    for k in [
        "status",
        "amended_at",
        "confirmed_by",
        "confirmed_delegated",
    ] {
        assert_eq!(after[k], before[k], "{k}");
    }
    // A path that is not absolute, has a component `..`, is longer than 300 bytes, is empty or is no string.
    let long = format!("/{}", "x".repeat(300));
    for bad in [
        json!("invented/DESIGN.md"),
        json!("/invented/../DESIGN.md"),
        json!("/invented/.."),
        json!(long),
        json!(""),
        json!(7),
        Value::Null,
    ] {
        f.calls.clear();
        let mut q = with(writer("design", "g2"), json!({"intent": "widget-report"}));
        if !bad.is_null() {
            q["design"] = bad.clone();
        }
        let e = refusal(&mut f, &q);
        assert_eq!(
            (e.code.as_str(), e.field.as_str(), e.after.as_deref()),
            ("invalid_input", "design", None),
            "{bad}"
        );
        assert!(f.calls.is_empty(), "{bad}");
    }
    let q = with(
        writer("design", "g3"),
        json!({"intent": "widget-report", "design": design, "notes": "x"}),
    );
    assert_eq!(refusal(&mut f, &q).field, "notes");
    // `show` prints the design and the digest a plan review marked.
    f.modify("widget-report", json!({"plan_design": "a".repeat(64)}));
    let shown = run(&mut f, &json!({"op": "show", "intent": "widget-report"}));
    assert_eq!(
        (&shown["design"], &shown["plan_design"]),
        (&json!(design), &json!("a".repeat(64)))
    );
    let text = text_of(&shown);
    assert!(text.contains(&format!("design: {design}\n")), "{text}");
    assert!(
        text.contains(&format!("plan design: {}\n", "a".repeat(64))),
        "{text}"
    );
    // A retired intent is the store's to refuse, with the code of the other intent actions.
    run(
        &mut f,
        &with(
            writer("retire", "x1"),
            json!({"intent": "widget-report", "reason": "r"}),
        ),
    );
    let q = with(
        writer("design", "g4"),
        json!({"intent": "widget-report", "design": design}),
    );
    let e = refusal(&mut f, &q);
    assert_eq!(
        (e.code.as_str(), e.after.as_deref()),
        ("intent_closed", None)
    );
}

/// A design whose section `## Ontology` is a table of two rows: line 5 the header, 6 the separator, 7 and 8 rows.
const TABLE: &str = "# An invented design\n\n## Ontology\n\n| Decision | Data | Logic | Action | Security | Answered by |\n|---|:---|---:|:-:|---|---|\n| Which stage runs next | unit, wave | the first ready unit | ap run | lead only | `ap status --sql-brief` |\n| Is a widget listed \\| twice | widget | count | none | read | gap widget-count |\n\n## Next\n";
/// The design `TABLE` with line `n` (from 1) replaced by `line`, or cut after line `n - 1` when `line` is None.
fn table_with(n: usize, line: Option<&str>) -> String {
    let mut lines: Vec<&str> = TABLE.split('\n').collect();
    match line {
        Some(l) => lines[n - 1] = l,
        None => lines.truncate(n - 1),
    }
    lines.join("\n")
}
/// The intent `widget-report` of `led()` with a design at `path` of `body`, and the op `design` naming it.
fn designed(body: &str) -> (F, Value) {
    let mut f = led();
    let path = "/invented/DESIGN.md";
    f.files.insert(path.into(), body.as_bytes().to_vec());
    let q = with(
        writer("design", "g1"),
        json!({"intent": "widget-report", "design": path}),
    );
    (f, q)
}
fn unit_of(f: &mut F, key: &str, lane: &str) {
    f.put(
        key,
        json!({"object_type": "unit", "intent": oid("intent", "widget-report"), "lane": lane, "state": "draft"}),
    );
}

// spec: specs/ap/intent.md#R25
#[test]
fn r25_design_ontology_missing_heading_is_refused_with_nothing_applied() {
    for body in [
        "# An invented design\n\nNo section of that name.\n",
        "### Ontology\n\nnone: a heading of another level\n",
        "",
    ] {
        let (mut f, q) = designed(body);
        let e = refusal(&mut f, &q);
        assert_eq!(
            (e.code.as_str(), e.field.as_str(), e.after.as_deref()),
            ("design_ontology_missing", "design", None),
            "{body:?}"
        );
        assert!(f.applies().is_empty(), "{body:?}");
        assert!(f.o("widget-report").get("design").is_none());
    }
    // A file the port cannot read is `design_unreadable`; so is a repo-relative design of an objective intent.
    let (mut f, _) = designed(TABLE);
    let q = with(
        writer("design", "g1"),
        json!({"intent": "widget-report", "design": "/invented/elsewhere.md"}),
    );
    assert_eq!(refusal(&mut f, &q).code, "design_unreadable");
    let q = with(
        writer("design", "g1"),
        json!({"intent": "widget-report", "design": "owner/repo:DESIGN.md"}),
    );
    assert_eq!(refusal(&mut f, &q).code, "design_unreadable");
    assert!(f.applies().is_empty());
}

// spec: specs/ap/intent.md#R25
#[test]
fn r25_design_ontology_malformed_table_names_the_line() {
    let row = |cells: &str| format!("| {cells} |");
    for (body, line) in [
        (
            table_with(
                5,
                Some("| Decision | Data | Logic | Action | Answered by |"),
            ),
            5,
        ),
        (table_with(5, Some("Some prose instead.")), 5),
        (
            table_with(6, Some(&row("a | b | c | d | e | ap status"))),
            6,
        ),
        (table_with(6, Some("|---|---|---|---|---|")), 6),
        (table_with(7, Some(&row(" | b | c | d | e | ap status"))), 7),
        (
            table_with(7, Some(&row("a | b | c | d | e | ask the user"))),
            7,
        ),
        (table_with(7, Some(&row("a | b | c | d | e | ont fn"))), 7),
        (
            table_with(7, Some(&row("a | b | c | d | e | ap status | f"))),
            7,
        ),
        (table_with(7, Some("| a | b | c | d | e | ap status")), 7),
        (
            table_with(8, Some(&row("a | b | c | d | e | gap Widget_Count"))),
            8,
        ),
        (table_with(7, None), 7),
        (table_with(7, Some("")), 7),
        (table_with(5, Some("none:  ")), 5),
    ] {
        let e = ap::intent::ontology(body.as_bytes()).unwrap_err();
        assert_eq!(
            (e.code, e.field.as_str(), &e.detail),
            ("design_ontology_malformed", "design", &json!(line)),
            "{body}"
        );
    }
    // Through the op: the refusal names the line, and nothing is applied.
    let (mut f, q) = designed(&table_with(
        7,
        Some(&row("a | b | c | d | e | ask the user")),
    ));
    let e = refusal(&mut f, &q);
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), &e.detail),
        ("design_ontology_malformed", "design", &json!(7))
    );
    assert!(f.applies().is_empty());
    // Over 1 MiB is not read for its form.
    let big = format!("{TABLE}{}", " ".repeat(1_048_577));
    assert_eq!(
        ap::intent::ontology(big.as_bytes()).unwrap_err().code,
        "design_unreadable"
    );
}

// spec: specs/ap/intent.md#R25
#[test]
fn r25_design_ontology_none_line_is_accepted() {
    let body =
        "# An invented design\n\n## Ontology\n\nnone: this work makes no recurring decision.\n";
    assert_eq!(ap::intent::ontology(body.as_bytes()).unwrap(), ("none", 0));
    let (mut f, q) = designed(body);
    unit_of(&mut f, "widget-one", "objective");
    let v = run(&mut f, &q);
    assert_eq!(v["outcome"], "applied");
    assert_eq!(f.o("widget-report")["design"], "/invented/DESIGN.md");
}

// spec: specs/ap/intent.md#R25
#[test]
fn r25_design_ontology_table_is_accepted_and_a_small_lane_is_not_read() {
    assert_eq!(
        ap::intent::ontology(TABLE.as_bytes()).unwrap(),
        ("table", 2)
    );
    for answered in [
        "ap status",
        "`ont fn cost`",
        "ont render units_of_intent",
        "ont search finding",
        "gap widget-count",
    ] {
        let body = table_with(7, Some(&format!("| a | b | c | d | e | {answered} |")));
        assert_eq!(
            ap::intent::ontology(body.as_bytes()).unwrap(),
            ("table", 2),
            "{answered}"
        );
    }
    let (mut f, q) = designed(TABLE);
    unit_of(&mut f, "widget-one", "small");
    unit_of(&mut f, "widget-two", "objective");
    let v = run(&mut f, &q);
    assert_eq!(v["outcome"], "applied");
    // An intent whose units are all of the lane `small` is not checked: its design is not read.
    let (mut f, q) = designed("No section at all.");
    unit_of(&mut f, "widget-one", "small");
    f.files.clear();
    let v = run(&mut f, &q);
    assert_eq!(v["outcome"], "applied");
    assert_eq!(f.names()[0], "render units_of_intent");
}

/// A new empty directory under the temporary directory, removed when dropped.
struct Dir(std::path::PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("ap-intent-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn file(&self, name: &str, body: &[u8]) -> String {
        let p = self.0.join(name);
        std::fs::write(&p, body).unwrap();
        p.to_str().unwrap().to_owned()
    }
    /// Every entry with its length and modification time.
    fn listing(&self) -> Vec<(String, u64, std::time::SystemTime)> {
        let mut l: Vec<_> = std::fs::read_dir(&self.0)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                let m = e.metadata().unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    m.len(),
                    m.modified().unwrap(),
                )
            })
            .collect();
        l.sort();
        l
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn check_design(args: &[&str]) -> (Option<i32>, Value) {
    let mut all = vec!["check-design"];
    all.extend(args);
    let (status, out, err) = ap(&all, b"{\"op\": \"show\"}");
    assert_eq!(err, Value::Null, "nothing on standard error");
    (status, serde_json::from_slice(&out).unwrap())
}

// spec: specs/ap/intent.md#R26
#[test]
fn r25_check_design_is_ok_on_a_table_and_on_a_none_line() {
    let dir = Dir::new("ok");
    let path = dir.file("DESIGN.md", TABLE.as_bytes());
    assert_eq!(
        check_design(&[&path]),
        (
            Some(0),
            json!({
                "status": "ok",
                "path": path,
                "ontology": "table",
                "rows": 2,
                "null_hypothesis": {"ok": false, "code": "design_null_hypothesis_missing"},
                "warnings": [{"code": "design_null_hypothesis_missing", "field": "design", "detail": Value::Null}],
            })
        )
    );
    let path = dir.file("NONE.md", b"## Ontology\nnone: no recurring decision\n");
    assert_eq!(
        check_design(&[&path]),
        (
            Some(0),
            json!({
                "status": "ok",
                "path": path,
                "ontology": "none",
                "rows": 0,
                "null_hypothesis": {"ok": false, "code": "design_null_hypothesis_missing"},
                "warnings": [{"code": "design_null_hypothesis_missing", "field": "design", "detail": Value::Null}],
            })
        )
    );
}

// spec: specs/ap/intent.md#R26
#[test]
fn r26_check_design_strict_null_hypothesis_and_commonmark_fences() {
    let dir = Dir::new("null-hyp");
    let onto = "## Ontology\nnone: no recurring decision\n\n";

    // Valid forms: exact heading, numbered heading, Alternatives heading, CRLF, Korean prose.
    for (name, body) in [
        (
            "exact.md",
            format!(
                "{onto}## Null Hypothesis & Alternatives Rejected\n| Scope | Null | Verdict |\n| --- | --- | --- |\n| Core | `NO` do not build | REJECTED |\n"
            ),
        ),
        (
            "numbered.md",
            format!("{onto}## 2. Null Hypothesis\r\n- `NO` (legacy): **HELD**\r\n"),
        ),
        (
            "alternatives.md",
            format!("{onto}## Alternatives Rejected\n- 검토: construct=none 유지 -> ACCEPTED\n"),
        ),
        (
            "short_heading.md",
            format!("{onto}## Null Hypothesis\n한국어 설명 `NO` 유지: ACCEPTED.\n"),
        ),
    ] {
        let p = dir.file(name, body.as_bytes());
        let (st, v) = check_design(&["--strict", &p]);
        assert_eq!(st, Some(0), "{name}: {v}");
        assert_eq!(v["status"], "ok", "{name}: {v}");
        assert_eq!(v["null_hypothesis"]["ok"], true, "{name}: {v}");
        assert_eq!(v["null_hypothesis"]["code"], Value::Null, "{name}: {v}");
        assert_eq!(v["warnings"], json!([]), "{name}: {v}");
    }

    // Fenced heading ignored (backtick, tilde, mismatched closer, shorter closer, backtick in info string).
    let fenced_heading = format!(
        "{onto}````markdown\n## Null Hypothesis\n| A | `NO` | REJECTED |\n```\n~~~~\n````\n"
    );
    let p_fh = dir.file("fenced_heading.md", fenced_heading.as_bytes());
    let (st, v) = check_design(&["--strict", &p_fh]);
    assert_eq!(st, Some(2), "{v}");
    assert_eq!(v["status"], "design_null_hypothesis_missing", "{v}");

    // Non-strict warns and exits 0 on missing heading.
    let (st_warn, v_warn) = check_design(&[&p_fh]);
    assert_eq!(st_warn, Some(0), "{v_warn}");
    assert_eq!(v_warn["null_hypothesis"]["ok"], false);
    assert_eq!(
        v_warn["null_hypothesis"]["code"],
        "design_null_hypothesis_missing"
    );
    assert_eq!(v_warn["warnings"].as_array().unwrap().len(), 1);

    // Backtick inside info string does NOT open a CommonMark fence.
    let info_bt = format!("{onto}```foo`bar\n## Null Hypothesis\n- `NO` | REJECTED\n");
    let p_info = dir.file("info_bt.md", info_bt.as_bytes());
    assert_eq!(check_design(&["--strict", &p_info]).0, Some(0));

    // Empty / divider-only section -> design_null_hypothesis_empty.
    let empty_sec =
        format!("{onto}## Null Hypothesis\n\n| --- | --- |\n\n## Next\n- `NO` REJECTED\n");
    let p_empty = dir.file("empty.md", empty_sec.as_bytes());
    let (st, v) = check_design(&["--strict", &p_empty]);
    assert_eq!(st, Some(2), "{v}");
    assert_eq!(v["status"], "design_null_hypothesis_empty", "{v}");

    // Markers solely inside a fence inside the section do NOT count as substantive rows.
    let fenced_body = format!("{onto}## Null Hypothesis\n~~~text\n| `NO` | REJECTED |\n~~\n~~~\n");
    let p_fb = dir.file("fenced_body.md", fenced_body.as_bytes());
    let (st, v) = check_design(&["--strict", &p_fb]);
    assert_eq!(st, Some(2), "{v}");
    assert_eq!(v["status"], "design_null_hypothesis_empty", "{v}");

    // Positive recovery: valid heading right after a properly closed fence passes strict.
    let recovery = format!(
        "{onto}```markdown\n## Null Hypothesis\n| A | `NO` | REJECTED |\n```\n\n## Null Hypothesis\n- `NO` | REJECTED\n"
    );
    let p_rec = dir.file("recovery.md", recovery.as_bytes());
    let (st, v) = check_design(&["--strict", &p_rec]);
    assert_eq!(st, Some(0), "{v}");
    assert_eq!(v["null_hypothesis"]["rows"], 1, "{v}");

    // Independent shorter-closer and mismatched-closer regression fixtures (fence stays open).
    let shorter_closer =
        format!("{onto}````markdown\n```\n## Null Hypothesis\n- `NO` REJECTED\n````\n");
    let p_sc = dir.file("shorter_closer.md", shorter_closer.as_bytes());
    let (st, v) = check_design(&["--strict", &p_sc]);
    assert_eq!(st, Some(2), "{v}");
    assert_eq!(v["status"], "design_null_hypothesis_missing", "{v}");

    let mismatched_closer =
        format!("{onto}```markdown\n~~~\n## Null Hypothesis\n- `NO` REJECTED\n```\n");
    let p_mc = dir.file("mismatched_closer.md", mismatched_closer.as_bytes());
    let (st, v) = check_design(&["--strict", &p_mc]);
    assert_eq!(st, Some(2), "{v}");
    assert_eq!(v["status"], "design_null_hypothesis_missing", "{v}");

    // Top-level fence MUST NOT be closed early by a `> ``` ` line inside it (CommonMark §4.5).
    let top_bq_inside =
        format!("{onto}```markdown\n> ```\n## Null Hypothesis\n- `NO` REJECTED\n```\n");
    let p_tbq = dir.file("top_bq_inside.md", top_bq_inside.as_bytes());
    let (st, v) = check_design(&["--strict", &p_tbq]);
    assert_eq!(st, Some(2), "{v}");
    assert_eq!(v["status"], "design_null_hypothesis_missing", "{v}");

    // Non-ASCII whitespace after `## ` is NOT stripped (R26 ASCII space/tab only).
    let nbsp_heading = format!("{onto}## \u{00A0}Null Hypothesis\n- `NO` REJECTED\n");
    let p_nbsp = dir.file("nbsp_heading.md", nbsp_heading.as_bytes());
    let (st, v) = check_design(&["--strict", &p_nbsp]);
    assert_eq!(st, Some(2), "{v}");
    assert_eq!(v["status"], "design_null_hypothesis_missing", "{v}");

    // Tab after `##` ends the section so the next section's verdict is not counted.
    let tab_boundary = format!("{onto}## Null Hypothesis\n##\tImplementation\n- `NO` REJECTED\n");
    let p_tab = dir.file("tab_boundary.md", tab_boundary.as_bytes());
    let (st, v) = check_design(&["--strict", &p_tab]);
    assert_eq!(st, Some(2), "{v}");
    assert_eq!(v["status"], "design_null_hypothesis_empty", "{v}");

    // Divider-only pipe table without outer pipes -> design_null_hypothesis_empty.
    let no_outer_pipe = format!("{onto}## Null Hypothesis\n--- | ---\n");
    let p_nop = dir.file("no_outer_pipe.md", no_outer_pipe.as_bytes());
    let (st, v) = check_design(&["--strict", &p_nop]);
    assert_eq!(st, Some(2), "{v}");
    assert_eq!(v["status"], "design_null_hypothesis_empty", "{v}");

    // Bare English prose ("there is no ..."), missing verdict, lowercase verdict, split rows,
    // construct=none prefix match, and non-ASCII word boundary fail.
    for (name, body) in [
        (
            "bare_no.md",
            format!("{onto}## Null Hypothesis\nthere is no better option.\n"),
        ),
        (
            "lowercase_verdict.md",
            format!("{onto}## Null Hypothesis\n`NO` rejected\n"),
        ),
        (
            "split_lines.md",
            format!("{onto}## Null Hypothesis\n`NO`\nREJECTED\n"),
        ),
        (
            "word_boundary.md",
            format!("{onto}## Null Hypothesis\n`NO` UNREJECTED\n"),
        ),
        (
            "construct_prefix.md",
            format!("{onto}## Null Hypothesis\nconstruct=nonexistent REJECTED\n"),
        ),
        (
            "unicode_word_boundary.md",
            format!("{onto}## Null Hypothesis\n`NO` éREJECTEDé\n"),
        ),
    ] {
        let p = dir.file(name, body.as_bytes());
        let (st, v) = check_design(&["--strict", &p]);
        assert_eq!(st, Some(2), "{name}: {v}");
        assert_eq!(
            v["status"], "design_null_hypothesis_no_option",
            "{name}: {v}"
        );
    }

    // Bad flags -> usage (exit 2).
    for bad_args in [
        vec!["--strict"],
        vec!["--unknown", &p_fh],
        vec!["--strict", "rel.md"],
    ] {
        let (st, v) = check_design(&bad_args);
        assert_eq!(st, Some(2), "{bad_args:?}: {v}");
        assert_eq!(v["status"], "usage", "{bad_args:?}: {v}");
    }
}

// spec: specs/ap/intent.md#R26
#[test]
fn r26_null_hypothesis_rejects_over_limit_bytes() {
    let big = vec![b'a'; 1_048_577];
    let err = ap::intent::null_hypothesis(&big).unwrap_err();
    assert_eq!(err.code, "design_unreadable");
}

// spec: specs/ap/intent.md#R26
#[test]
fn r25_check_design_refuses_each_case_with_its_code() {
    let dir = Dir::new("refusals");
    let good = dir.file("DESIGN.md", TABLE.as_bytes());
    let missing = dir.file("MISSING.md", b"# No section\n");
    let bad = dir.file("BAD.md", table_with(6, Some("| a |")).as_bytes());
    let big = dir.file("BIG.md", &vec![b' '; 1_048_577]);
    let sub = dir.0.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let sub = sub.to_str().unwrap().to_owned();
    let nowhere = format!("{sub}/nowhere.md");
    for (args, code, field) in [
        (vec![], "usage", "args"),
        (vec![good.as_str(), good.as_str()], "usage", "args"),
        (vec!["DESIGN.md"], "usage", "args"),
        (vec![nowhere.as_str()], "design_unreadable", "path"),
        (vec![sub.as_str()], "design_unreadable", "path"),
        (vec![big.as_str()], "design_unreadable", "path"),
        (vec![missing.as_str()], "design_ontology_missing", "design"),
        (vec![bad.as_str()], "design_ontology_malformed", "design"),
    ] {
        let (status, v) = check_design(&args);
        assert_eq!(status, Some(2), "{args:?}");
        assert_eq!(
            (&v["status"], &v["field"]),
            (&json!(code), &json!(field)),
            "{args:?} {v}"
        );
        assert!(v.get("detail").is_some(), "{v}");
    }
    let (_, v) = check_design(&[&bad]);
    assert_eq!(v["detail"], 6);
}

// spec: specs/ap/intent.md#R26
#[test]
fn r25_check_design_writes_nothing_and_calls_no_store() {
    let dir = Dir::new("writes");
    let path = dir.file("DESIGN.md", TABLE.as_bytes());
    let bad = dir.file("BAD.md", b"## Ontology\n| x |\n");
    let before = dir.listing();
    // `PATH` names no program: a call of the store would fail, and the answers are the file's verdicts.
    assert_eq!(check_design(&[&path]).0, Some(0));
    assert_eq!(check_design(&[&bad]).0, Some(2));
    assert_eq!(dir.listing(), before);
}

/// The statements of the criteria the store holds, in the order their applies were made.
fn statements(f: &F) -> Vec<String> {
    let added = f.applies().into_iter();
    let added = added.filter(|b| b["action_type"] == "add_criterion");
    added
        .map(|b| b["parameters"]["statement"].as_str().unwrap().to_owned())
        .collect()
}

// spec: specs/ap/intent.md#R30
#[test]
fn r30_a_draft_without_a_first_use_gets_one_after_its_criteria() {
    const OWN: &str =
        "First use: An invented reader has used it once for real, and what it showed is recorded";
    let given = json!([{"statement": "All listed.", "check": "count rows"}]);
    let q = with(draft(), json!({"criteria": given}));
    let mut f = F::new();
    let v = run(&mut f, &q);
    assert_eq!(v["criteria"], json!(["cr1", "cr2"]));
    assert_eq!(statements(&f), ["All listed.", OWN]);
    assert_eq!(f.applies()[2]["request_id"], "d1-criterion-2");
    assert!(!f.o("cr2")["check"].as_str().unwrap().is_empty());
    // The same call again writes nothing.
    let before = f.objects.clone();
    assert_eq!(run(&mut f, &q)["criteria"], v["criteria"]);
    assert_eq!(f.objects, before);
    // A draft without criteria gets it too.
    let mut f = F::new();
    run(&mut f, &without(draft(), "criteria"));
    assert_eq!(statements(&f), [OWN]);
    // The Lead's own, wherever it stands, takes its place; one that only mentions a first use does not.
    let own = json!([{"statement": "First use: the reader finds a widget.", "check": "ask"},
        {"statement": "All listed.", "check": "count rows"}]);
    let mut f = F::new();
    run(&mut f, &with(draft(), json!({"criteria": own})));
    assert_eq!(
        statements(&f),
        ["First use: the reader finds a widget.", "All listed."]
    );
    let near = json!([{"statement": "The First use: is planned.", "check": "ask"}]);
    let mut f = F::new();
    run(&mut f, &with(draft(), json!({"criteria": near})));
    assert_eq!(statements(&f), ["The First use: is planned.", OWN]);
}

// spec: specs/ap/intent.md#R30
#[test]
fn r30_the_statement_keeps_the_bound_of_the_store_for_a_long_first_user() {
    // 600 bytes of three-byte characters: the longest first user the draft admits.
    let long = with(
        without(draft(), "criteria"),
        json!({"first_user": "\u{3042}".repeat(200)}),
    );
    let mut f = F::new();
    run(&mut f, &long);
    let said = statements(&f).remove(0);
    assert!((597..=600).contains(&said.len()), "{}", said.len());
    assert!(said.starts_with("First use: \u{3042}"), "{said}");
    assert!(
        said.ends_with("\u{3042}... has used it once for real, and what it showed is recorded"),
        "{said}"
    );
}

// spec: specs/ap/intent.md#R30
#[test]
fn r30_an_intent_does_not_close_as_met_before_its_first_use() {
    let mut f = F::new();
    let q = json!({"criteria": [{"statement": "All listed.", "check": "count rows"}]});
    run(&mut f, &with(draft(), q));
    f.route("q-yes", "widget-report");
    let confirm = json!({"intent": "widget-report", "by": "q-yes"});
    run(&mut f, &with(writer("confirm", "c1"), confirm));
    let check = |rid: &str, key: &str| {
        with(
            writer("criterion", rid),
            json!({"do": "check", "criterion": key, "state": "pass", "evidence": "seen"}),
        )
    };
    let close = |rid: &str| {
        with(
            writer("close", rid),
            json!({"intent": "widget-report", "reason": "Met."}),
        )
    };
    run(&mut f, &check("k1", "cr1"));
    // Only the first use is open; the refusal is the store's (`ontology/rehearsal.sh` shows it on the engine).
    let e = refusal(&mut f, &close("x1"));
    assert_eq!(e.code, "criterion_not_passed");
    assert_eq!(f.o("widget-report")["status"], "confirmed");
    run(&mut f, &check("k2", "cr2"));
    assert_eq!(run(&mut f, &close("x2"))["status"], "met");
}

/// A drafted intent `widget-report` with the `given` criteria and the one `draft` adds, its Lead `s-lead`,
/// and `q-yes` routed to it.
fn to_confirm(given: Value) -> F {
    let q = match given.as_array().is_some_and(Vec::is_empty) {
        true => without(draft(), "criteria"),
        false => with(draft(), json!({"criteria": given})),
    };
    let mut f = F::new();
    run(&mut f, &q);
    f.route("q-name", "widget-report");
    let lead = json!({"intent": "widget-report", "lead_session": "s-lead", "by": "q-name"});
    run(&mut f, &with(writer("lead", "l1"), lead));
    f.route("q-yes", "widget-report");
    f.calls.clear();
    f
}
fn by_word(rid: &str, intent: &str) -> Value {
    with(
        writer("confirm", rid),
        json!({"intent": intent, "by": "q-yes"}),
    )
}
/// `confirm` of `q` is refused because only the first use stands, and nothing is applied.
fn only_the_first_use(f: &mut F, q: &Value) {
    let before = f.objects.clone();
    f.calls.clear();
    let e = refusal(f, q);
    assert_eq!(
        (e.code.as_str(), e.field.as_str()),
        ("no_criterion", "intent")
    );
    assert_eq!(e.after, None);
    let message = e.detail["message"].as_str().unwrap();
    assert!(message.contains("first use"), "{message}");
    let hint = e.detail["hint"].as_str().unwrap();
    assert!(
        hint.contains("`criterion`") && hint.contains("`add`"),
        "{hint}"
    );
    assert!(f.applies().is_empty());
    assert_eq!(f.objects, before);
}

// spec: specs/ap/intent.md#R32
#[test]
fn r32_the_first_use_alone_confirms_no_intent_in_either_way() {
    // By the user's word and under a delegation, from `draft` and from `assumed`.
    let mut f = to_confirm(json!([]));
    only_the_first_use(&mut f, &by_word("c1", "widget-report"));
    only_the_first_use(&mut f, &delegated("s-lead"));
    run(&mut f, &assume("s-lead"));
    only_the_first_use(&mut f, &by_word("c2", "widget-report"));
    only_the_first_use(&mut f, &delegated("s-lead"));
    // A first use the Lead wrote stands for no success criterion either, and two of them do not.
    let own = json!([{"statement": "First use: the reader finds a widget.", "check": "ask"},
        {"statement": "First use: a second reader too.", "check": "ask"}]);
    only_the_first_use(&mut to_confirm(own), &by_word("c1", "widget-report"));
    // Another criterion that is waived is none, as the store's gate has it.
    let mut f = to_confirm(json!([{"statement": "All listed.", "check": "count rows"}]));
    f.modify("cr1", json!({"state": "waived"}));
    only_the_first_use(&mut f, &by_word("c1", "widget-report"));
}

// spec: specs/ap/intent.md#R32
#[test]
fn r32_one_criterion_beside_the_first_use_confirms_as_before() {
    let given = json!([{"statement": "All listed.", "check": "count rows"}]);
    let v = run(
        &mut to_confirm(given.clone()),
        &by_word("c1", "widget-report"),
    );
    assert_eq!(v["status"], "confirmed");
    let mut f = to_confirm(given);
    assert_eq!(run(&mut f, &delegated("s-lead"))["status"], "confirmed");
    // The same call again is the store's to answer, also when the other criterion was waived since.
    f.modify("cr1", json!({"state": "waived"}));
    assert_eq!(
        run(&mut f, &delegated("s-lead"))["outcome"],
        "already_applied"
    );
    // An intent from before R30: no first use, one other criterion.
    let mut f = F::new();
    f.put(
        "old-one",
        json!({"object_type": "intent", "status": "draft", "outcome": "O", "first_user": "U",
            "amended_at": "2026-11-17T11:00:00Z"}),
    );
    f.put(
        "old-criterion",
        json!({"object_type": "criterion", "intent": oid("intent", "old-one"), "statement": "All listed.",
            "check": "count rows", "state": "open", "added_at": "2026-11-17T11:00:00Z"}),
    );
    f.route("q-yes", "old-one");
    assert_eq!(
        run(&mut f, &by_word("c1", "old-one"))["status"],
        "confirmed"
    );
    // One with no criterion at all is refused by the store, in its own words.
    let mut f = F::new();
    f.put(
        "bare",
        json!({"object_type": "intent", "status": "draft", "outcome": "O", "first_user": "U",
            "amended_at": "2026-11-17T11:00:00Z"}),
    );
    f.route("q-yes", "bare");
    let e = refusal(&mut f, &by_word("c1", "bare"));
    assert_eq!(e.code, "no_criterion");
    assert_eq!(e.detail["failed"], json!(["no_criterion"]));
}

/// A finding of `f` in `state`, with the references `more`.
fn finding(f: &mut F, key: &str, state: &str, more: Value) {
    let base = json!({"object_type": "finding", "kind": "drift", "severity": "act", "state": state,
        "summary": "Invented."});
    f.put(key, with(base, more));
}
fn retire(rid: &str) -> Value {
    with(
        writer("retire", rid),
        json!({"intent": "widget-report", "reason": "No longer wanted."}),
    )
}

// spec: specs/ap/intent.md#R31
#[test]
fn r31_retire_names_the_findings_left_and_applies_nothing() {
    let here = || json!({"intent": oid("intent", "widget-report")});
    let mut f = led();
    finding(&mut f, "fd-b", "planned", here());
    finding(&mut f, "fd-a", "open", here());
    // None of these is left on the intent.
    finding(&mut f, "fd-closed", "closed", here());
    finding(&mut f, "fd-dismissed", "dismissed", here());
    let elsewhere = json!({"intent": oid("intent", "other-report")});
    finding(&mut f, "fd-elsewhere", "planned", elsewhere);
    let about = json!({"subject": oid("intent", "widget-report")});
    finding(&mut f, "fd-about", "open", about);
    let e = refusal(&mut f, &retire("r1"));
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), e.after.as_deref()),
        ("findings_left", "intent", None)
    );
    assert_eq!(e.intent.as_deref(), Some("widget-report"));
    assert_eq!(e.detail["count"], 2);
    assert_eq!(e.detail["findings"], json!(["fd-a", "fd-b"]));
    // Each action the hint names is one the schema has, and takes a finding.
    let schema = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../ontology/work.schema.json"
    );
    let schema: Value = serde_json::from_slice(&std::fs::read(schema).unwrap()).unwrap();
    for action in ["plan_finding_as_intent", "close_finding", "dismiss_finding"] {
        assert!(e.detail["hint"].as_str().unwrap().contains(action));
        assert!(schema["action_types"][action]["parameters"]["finding"].is_object());
    }
    assert!(f.applies().is_empty());
    assert_eq!(f.o("widget-report")["status"], "draft");
    // One moved, one dismissed: the intent retires, and its open criteria do not hold it.
    f.modify("fd-b", json!({"intent": oid("intent", "other-report")}));
    f.modify("fd-a", json!({"state": "dismissed"}));
    assert_eq!(f.o("cr1")["state"], "open");
    assert_eq!(run(&mut f, &retire("r1"))["status"], "retired");
    // The same call answers as before, though a finding came back to the ended intent.
    f.modify("fd-a", json!({"state": "open"}));
    assert_eq!(run(&mut f, &retire("r1"))["outcome"], "already_applied");
    assert_eq!(refusal(&mut f, &retire("r2")).code, "intent_closed");
}

// spec: specs/ap/intent.md#R31
#[test]
fn r31_the_keys_are_bounded_and_every_page_is_read() {
    let mut f = led();
    for i in 0..1_005 {
        let here = json!({"intent": oid("intent", "widget-report")});
        finding(&mut f, &format!("fd-{i:04}"), "planned", here);
    }
    let e = refusal(&mut f, &retire("r1"));
    assert_eq!(e.detail["count"], 1_005);
    let keys = e.detail["findings"].as_array().unwrap();
    assert_eq!((keys.len(), &keys[19]), (20, &json!("fd-0019")));
    // A search the store does not vouch for is no proof that nothing is left.
    f.unqualified = true;
    let e = refusal(&mut f, &retire("r1"));
    assert_eq!(e.code, "store_answer_unqualified");
    assert!(f.applies().is_empty());
}

// spec: specs/ap/intent.md#R7
#[test]
fn r7_refusal_of_superseded_request_reports_current_key() {
    struct FailSearch(F);
    impl System for FailSearch {
        fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
            if args.first().map(String::as_str) == Some("search") {
                return Err(Failure {
                    code: "process_failed",
                    field: "ont".into(),
                    detail: Value::Null,
                });
            }
            self.0.call(program, args, input, ms)
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.0.read(path)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.0.pause(d);
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.0.environment()
        }
    }

    let mut f = led();
    f.put(
        "rq-1",
        json!({"object_type": "request", "status": "superseded", "kind": "order", "route": "subject",
            "subject": oid("intent", "widget-report"), "said_at": "2026-11-16T01:00:00Z"}),
    );
    f.put(
        "rq-2",
        json!({"object_type": "request", "status": "superseded", "kind": "order", "supersedes": oid("request", "rq-1"),
            "route": "subject", "subject": oid("intent", "widget-report"), "said_at": "2026-11-16T01:00:00Z"}),
    );
    f.put(
        "rq-3",
        json!({"object_type": "request", "status": "current", "kind": "order", "supersedes": oid("request", "rq-2"),
            "route": "subject", "subject": oid("intent", "widget-report"), "said_at": "2026-11-16T01:00:00Z"}),
    );
    // Current request of wrong kind (not superseded) must not get detail.current.
    f.put(
        "rq-pref",
        json!({"object_type": "request", "status": "current", "kind": "preference",
            "route": "subject", "subject": oid("intent", "widget-report"), "said_at": "2026-11-16T01:00:00Z"}),
    );

    // 1. op lead with superseded `by` -> by_not_the_users_word with detail.current = rq-3.
    let e = refusal(
        &mut f,
        &with(
            writer("lead", "ld-old"),
            json!({"intent": "widget-report", "lead_session": "s-new", "by": "rq-1"}),
        ),
    );
    assert_eq!(e.code, "by_not_the_users_word");
    assert_eq!(e.detail["current"], "rq-3");

    // 2. op draft with superseded `origin` -> origin_not_current with detail.current = rq-3.
    let e = refusal(
        &mut f,
        &with(
            draft(),
            json!({"request_id": "dr-old", "intent": "other-report", "origin": "rq-1"}),
        ),
    );
    assert_eq!(e.code, "origin_not_current");
    assert_eq!(e.detail["current"], "rq-3");

    // 3. op end_delegation with superseded `request` -> not_a_delegation with detail.current = rq-del-2.
    f.put(
        "rq-del-1",
        json!({"object_type": "request", "status": "superseded", "kind": "delegation",
            "route": "unrouted", "said_at": "2026-11-16T01:00:00Z"}),
    );
    f.put(
        "rq-del-2",
        json!({"object_type": "request", "status": "current", "kind": "delegation", "supersedes": oid("request", "rq-del-1"),
            "route": "unrouted", "said_at": "2026-11-16T01:00:00Z"}),
    );
    let e = refusal(
        &mut f,
        &with(
            writer("end_delegation", "ed-old"),
            json!({"request": "rq-del-1", "stopped_by": "rq-3"}),
        ),
    );
    assert_eq!(e.code, "not_a_delegation");
    assert_eq!(e.detail["current"], "rq-del-2");

    // 3b. op confirm with superseded `delegation` -> not_a_delegation with detail.current = rq-del-2.
    let e = refusal(
        &mut f,
        &with(
            writer("confirm", "cf-old-del"),
            json!({"intent": "widget-report", "delegation": "rq-del-1", "reason": "standing delegation"}),
        ),
    );
    assert_eq!(e.code, "not_a_delegation");
    assert_eq!(e.detail["current"], "rq-del-2");

    // 3c. op end_delegation with superseded `stopped_by` -> by_not_the_users_word with detail.current = rq-3.
    let e = refusal(
        &mut f,
        &with(
            writer("end_delegation", "ed-old-stop"),
            json!({"request": "rq-del-2", "stopped_by": "rq-1"}),
        ),
    );
    assert_eq!(e.code, "by_not_the_users_word");
    assert_eq!(e.detail["current"], "rq-3");

    // 4. end_delegation where stopped_by is wrong kind must NOT attach request's successor.
    let e = refusal(
        &mut f,
        &with(
            writer("end_delegation", "ed-bad-stop"),
            json!({"request": "rq-del-2", "stopped_by": "rq-pref"}),
        ),
    );
    assert_eq!(e.code, "by_not_the_users_word");
    assert!(e.detail.get("current").is_none(), "{:?}", e.detail);

    // 5. Non-superseded wrong-kind `by` leaves detail without current.
    let e = refusal(
        &mut f,
        &with(
            writer("lead", "ld-pref"),
            json!({"intent": "widget-report", "lead_session": "s-new", "by": "rq-pref"}),
        ),
    );
    assert_eq!(e.code, "by_not_the_users_word");
    assert!(e.detail.get("current").is_none(), "{:?}", e.detail);

    // 6. Failed store read leaves refusal detail unchanged.
    let mut failing = FailSearch(f);
    let e = ap::intent::execute(
        &mut failing,
        None,
        &with(
            writer("lead", "ld-fail"),
            json!({"intent": "widget-report", "lead_session": "s-new", "by": "rq-1"}),
        ),
    )
    .expect_err("refused");
    assert_eq!(e.code, "by_not_the_users_word");
    assert!(e.detail.get("current").is_none(), "{:?}", e.detail);
}

fn rich_show_fixture() -> F {
    let mut f = F::new();
    f.keys = vec!["k-zz", "k-aa", "k-mm"];
    f.now = "2026-11-17T12:00:01Z".into();
    run(
        &mut f,
        &with(
            draft(),
            json!({"criteria": [
                {"statement": "First.", "check": "c1"},
                {"statement": "Second.", "check": "c2"},
                {"statement": "First use: third.", "check": "c3"}
            ]}),
        ),
    );
    f.route("q-old", "widget-report");
    f.route_subject("q-free", oid("intent", "widget-report"));
    f.route_subject("q-stop", oid("unit", "widget-report"));
    f.put(
        "q-aside",
        json!({"object_type": "request", "kind": "order", "said_at": "2026-11-17T12:00:10Z",
            "status": "set_aside", "route": "intent", "intent": oid("intent", "widget-report"),
            "topic": "t", "words_verified": true}),
    );
    f.put(
        "q-miss",
        json!({"object_type": "request", "kind": "order", "said_at": "2026-11-17T12:00:11Z",
            "status": "set_aside", "route": "intent", "intent": {"kind": "missing"},
            "topic": "t", "words_verified": true}),
    );
    f
}

fn good_read_answers(f: &mut F) -> Vec<Value> {
    let req = json!({"domain": "work", "reads": [
        {"op": "get", "request": {"id": oid("intent", "widget-report")}},
        {"op": "search", "request": {"object_type": "criterion", "where": {"all": [{"eq": ["intent", oid("intent", "widget-report")]}]}, "limit": 100}},
        {"op": "search", "request": {"object_type": "request", "where": {"all": [{"eq": ["intent", oid("intent", "widget-report")]}, {"eq": ["status", "current"]}, {"eq": ["route", "intent"]}]}, "select": ["intent", "topic", "kind", "said_at", "words_verified"], "limit": 1000}},
        {"op": "search", "request": {"object_type": "request", "where": {"all": [{"eq": ["subject", oid("intent", "widget-report")]}, {"eq": ["status", "current"]}, {"eq": ["route", "subject"]}]}, "select": ["subject", "topic", "kind", "said_at", "words_verified"], "limit": 1000}},
        {"op": "log", "request": {"action_type": "add_criterion", "outcome": "applied", "parameters": true, "param_intent_key": "widget-report", "limit": 1000}},
    ]});
    let ans = f.read_list(&req).unwrap();
    serde_json::from_slice::<Value>(&ans.bytes).unwrap()["answers"]
        .as_array()
        .unwrap()
        .clone()
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_read_list_good_matches_old_show_in_one_call() {
    let mut old_f = rich_show_fixture();
    old_f.read_override = Some(ReadOverride::json(
        false,
        json!({"status": "refused", "code": "invalid_argument"}),
    ));
    let old_v = show(&mut old_f);
    let mut new_f = rich_show_fixture();
    new_f.calls.clear();
    new_f.bounds.clear();
    let new_v = show(&mut new_f);
    assert_eq!(
        serde_json::to_vec(&new_v).unwrap(),
        serde_json::to_vec(&old_v).unwrap()
    );
    assert_eq!(new_f.calls.len(), 1);
    assert_eq!(new_f.calls[0].0, ["read"]);
    assert_eq!(new_f.bounds, [10_000]);
    assert_eq!(
        new_v["criteria"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["criterion"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["k-zz", "k-aa", "k-mm"]
    );
    assert_eq!(
        new_v["requests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["request"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["q-start", "q-old", "q-free"]
    );
    // Check that the fake `ont read` sets qualified=true on set_aside + missing, and false on current + missing.
    let mut mf = rich_show_fixture();
    mf.put(
        "q-cur-miss",
        json!({"object_type": "request", "kind": "order", "said_at": "2026-11-17T12:00:12Z",
            "status": "current", "route": "intent", "intent": {"kind": "missing"},
            "topic": "t", "words_verified": true}),
    );
    mf.calls.clear();
    let mv = show(&mut mf);
    assert_eq!(mv, old_v);
    assert_eq!(mf.calls[0].0, ["read"]);
    assert_eq!(
        &mf.names()[1..],
        [
            "get intent",
            "search criterion",
            "search request",
            "search request",
            "log add_criterion"
        ]
    );
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_read_list_bad_falls_back_to_old_calls_and_errors() {
    let old_call_names = [
        "get intent",
        "search criterion",
        "search request",
        "search request",
        "log add_criterion",
    ];
    let mut base = rich_show_fixture();
    let good = good_read_answers(&mut base);
    let mut old_f = rich_show_fixture();
    old_f.read_override = Some(ReadOverride::json(
        false,
        json!({"status": "refused", "code": "invalid_argument"}),
    ));
    let old_ok = serde_json::to_vec(&show(&mut old_f)).unwrap();

    let mut cases: Vec<(&str, ReadOverride)> = vec![
        (
            "command_unknown",
            ReadOverride::json(
                false,
                json!({"status": "refused", "code": "invalid_argument"}),
            ),
        ),
        (
            "whole_store_busy",
            ReadOverride::json(false, json!({"status": "refused", "code": "store_busy"})),
        ),
        (
            "whole_unknown_domain",
            ReadOverride::json(
                false,
                json!({"status": "refused", "code": "unknown_domain"}),
            ),
        ),
        ("timeout", ReadOverride::Timeout),
        (
            "unreadable_body",
            ReadOverride::Reply(true, b"not-json".to_vec()),
        ),
        (
            "one_answer_too_few",
            ReadOverride::json(true, json!({"status": "ok", "answers": &good[..4]})),
        ),
    ];
    for (name, idx, item) in [
        (
            "item_store_busy",
            1,
            json!({"exit": 2, "answer": {"status": "refused", "code": "store_busy"}}),
        ),
        (
            "item_read_list_timeout",
            2,
            json!({"exit": 2, "answer": {"status": "refused", "code": "read_list_timeout"}}),
        ),
        (
            "item_result_too_large",
            3,
            json!({"exit": 2, "answer": {"status": "refused", "code": "result_too_large"}}),
        ),
        (
            "item_internal_exit_1",
            1,
            json!({"exit": 1, "answer": {"status": "internal", "code": "boom@x:1"}}),
        ),
    ] {
        let mut a = good.clone();
        a[idx] = item;
        cases.push((
            name,
            ReadOverride::json(true, json!({"status": "ok", "answers": a})),
        ));
    }
    let mut exit_ok = good.clone();
    exit_ok[1]["exit"] = json!(1);
    cases.push((
        "item_exit_nonzero_with_ok",
        ReadOverride::json(true, json!({"status": "ok", "answers": exit_ok})),
    ));

    let mut not_qual = good.clone();
    not_qual[2]["answer"]["result"]["basis"]["qualified"] = json!(false);
    cases.push((
        "item_not_qualified",
        ReadOverride::json(true, json!({"status": "ok", "answers": not_qual})),
    ));

    let mut paged = good.clone();
    paged[1]["answer"]["result"]["continuation"] = json!("1");
    cases.push((
        "item_continuation",
        ReadOverride::json(true, json!({"status": "ok", "answers": paged})),
    ));

    let mut other_id = good.clone();
    other_id[0]["answer"]["result"]["objects"][0]["id"] = oid("intent", "other-intent");
    cases.push((
        "other_id",
        ReadOverride::json(true, json!({"status": "ok", "answers": other_id})),
    ));

    let mut short_log = good.clone();
    let rows = short_log[4]["answer"]["result"]["rows"]
        .as_array_mut()
        .unwrap();
    rows.truncate(rows.len() - 1);
    cases.push((
        "log_lacks_criterion",
        ReadOverride::json(true, json!({"status": "ok", "answers": short_log})),
    ));

    for (name, bad_ans) in cases {
        let mut f = rich_show_fixture();
        f.read_override = Some(bad_ans.clone());
        f.calls.clear();
        let got = serde_json::to_vec(&show(&mut f)).unwrap();
        assert_eq!(got, old_ok, "{name}: bytes mismatch");
        assert_eq!(f.calls[0].0, ["read"], "{name}");
        assert_eq!(&f.names()[1..], old_call_names, "{name}: fallback calls");
        // Verify refusal parity too on an unqualified criterion store.
        let mut uf_old = rich_show_fixture();
        uf_old.unqualified = true;
        uf_old.read_override = Some(ReadOverride::json(
            false,
            json!({"status": "refused", "code": "invalid_argument"}),
        ));
        let old_e = refusal(
            &mut uf_old,
            &json!({"op": "show", "intent": "widget-report"}),
        );
        let mut uf = rich_show_fixture();
        uf.unqualified = true;
        uf.read_override = Some(bad_ans);
        uf.calls.clear();
        let new_e = refusal(&mut uf, &json!({"op": "show", "intent": "widget-report"}));
        assert_eq!(
            (new_e.code, new_e.field, new_e.detail),
            (old_e.code, old_e.field, old_e.detail),
            "{name}: refusal mismatch"
        );
        assert_eq!(uf.calls[0].0, ["read"], "{name}");
        assert_eq!(
            &uf.names()[1..],
            ["get intent", "search criterion"],
            "{name}"
        );
    }
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_read_list_ignores_refused_log_with_zero_or_one_criterion() {
    for count in [0, 1] {
        let mut f = F::new();
        f.put(
            "widget-report",
            json!({"object_type": "intent", "status": "draft", "outcome": "O", "first_user": "U"}),
        );
        if count == 1 {
            f.put(
                "k-only",
                json!({"object_type": "criterion", "intent": oid("intent", "widget-report"),
                    "statement": "One.", "check": "c1", "state": "open", "added_at": "2026-11-17T12:00:01Z"}),
            );
        }
        let mut ans = good_read_answers(&mut f);
        ans[4] = json!({"exit": 2, "answer": {"status": "refused", "code": "store_busy"}});
        f.read_override = Some(ReadOverride::json(
            true,
            json!({"status": "ok", "answers": ans}),
        ));
        f.calls.clear();
        let v = show(&mut f);
        assert_eq!(v["criteria"].as_array().unwrap().len(), count);
        assert_eq!(f.calls.len(), 1, "count={count}: must not fall back");
        assert_eq!(f.calls[0].0, ["read"]);
    }
}

// spec: specs/ap/intent.md#R18
#[test]
#[ignore = "needs the real ont engine (ONT_BIN or PATH)"]
fn r18_read_list_real_engine_matches_old_way() {
    use std::process::{Command, Stdio};
    let ont = std::env::var("ONT_BIN").unwrap_or_else(|_| "ont".to_owned());
    let schema = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../ontology/work.schema.json"
    );
    let root = std::env::temp_dir().join(format!("ap-real-intent-show-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let store = root.join("store");
    let store_s = store.to_str().unwrap();
    std::fs::create_dir_all(&store).unwrap();
    let ont_call = |args: &[&str], stdin: &str| {
        use std::io::Write;
        let mut child = Command::new(&ont)
            .args(["--store", store_s])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        drop(child.stdin.take());
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let install = ont_call(&["schema", "install", schema], "");
    assert_eq!(install["status"], "ok");
    roles_file::put(
        &store,
        &serde_json::from_str(include_str!("../../../ontology/work.schema.json")).unwrap(),
    );
    let apply = |action: &str, rid: &str, p: Value| {
        let body = json!({"action_type": action, "request_id": rid, "agent": "lead", "session": "s1", "role": "lead", "parameters": p});
        ont_call(&["action", "apply", "--client", "ap"], &body.to_string())
    };
    let req_body = |rid: &str, topic: &str| {
        let p = json!({"words": "w", "words_verified": true, "reading": "r", "kind": "order", "topic": topic, "said_at": "2026-11-17T10:00:00Z"});
        let body = json!({"action_type": "record_request", "request_id": rid, "agent": "lead", "session": "s1", "role": "lead", "parameters": p});
        ont_call(&["action", "apply", "--client", "ap"], &body.to_string())["result"]["edits"][0]["id"]["native_key"].as_str().unwrap().to_owned()
    };
    let rq_orig = req_body("r-orig", "orig");
    let rq_sub = req_body("r-sub", "sub");
    let rq_aside = req_body("r-aside", "aside");
    apply(
        "draft_intent",
        "r-d",
        json!({"intent": oid("intent", "real-i"), "outcome": "O", "first_user": "U", "origin": oid("request", &rq_orig)}),
    );
    for (i, st) in ["First.", "Second.", "First use: third."]
        .iter()
        .enumerate()
    {
        apply(
            "add_criterion",
            &format!("r-c{i}"),
            json!({"intent": oid("intent", "real-i"), "statement": st, "check": "c"}),
        );
    }
    apply(
        "route_request",
        "r-rt",
        json!({"request": oid("request", &rq_sub), "subject": oid("intent", "real-i")}),
    );
    apply(
        "set_request_aside",
        "r-sa",
        json!({"request": oid("request", &rq_aside), "reason": "noise"}),
    );
    struct Wrap {
        no_read: bool,
        calls: Vec<String>,
        ont: String,
    }
    impl System for Wrap {
        fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
            let op = args.first().map_or("", String::as_str).to_owned();
            self.calls.push(op.clone());
            if self.no_read && op == "read" {
                return refused(json!({"code": "invalid_argument"}));
            }
            ap::host::Host.call(
                if program == "ont" { &self.ont } else { program },
                args,
                input,
                ms,
            )
        }
        fn environment(&self) -> Vec<(String, String)> {
            vec![]
        }
    }
    let q = json!({"op": "show", "intent": "real-i"});
    let mut old_s = Wrap {
        no_read: true,
        calls: vec![],
        ont: ont.clone(),
    };
    let old_v = execute(&mut old_s, Some(store_s), &q).unwrap();
    let mut new_s = Wrap {
        no_read: false,
        calls: vec![],
        ont: ont.clone(),
    };
    let new_v = execute(&mut new_s, Some(store_s), &q).unwrap();
    assert_eq!(
        serde_json::to_vec(&new_v).unwrap(),
        serde_json::to_vec(&old_v).unwrap()
    );
    assert_eq!(new_s.calls, ["read"]);

    let st_call = ap::status::Call::Key("real-i".into());
    let mut old_st = Wrap {
        no_read: true,
        calls: vec![],
        ont: ont.clone(),
    };
    let old_st_v = ap::status::execute(&mut old_st, Some(store_s), &st_call).unwrap();
    let mut new_st = Wrap {
        no_read: false,
        calls: vec![],
        ont: ont.clone(),
    };
    let new_st_v = ap::status::execute(&mut new_st, Some(store_s), &st_call).unwrap();
    assert_eq!(old_st_v["criteria"], new_st_v["criteria"]);
    assert_eq!(old_st_v["requests"], new_st_v["requests"]);
    assert_eq!(new_st.calls.iter().filter(|c| *c == "read").count(), 1);

    let rd = json!({"op": "readiness", "intent": "real-i", "for": "close", "agent": "lead", "session": "s1", "reason": "done"});
    let mut old_rd = Wrap {
        no_read: true,
        calls: vec![],
        ont: ont.clone(),
    };
    let old_rd_v = execute(&mut old_rd, Some(store_s), &rd).unwrap();
    let mut new_rd = Wrap {
        no_read: false,
        calls: vec![],
        ont,
    };
    let new_rd_v = execute(&mut new_rd, Some(store_s), &rd).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(
        serde_json::to_vec(&new_rd_v).unwrap(),
        serde_json::to_vec(&old_rd_v).unwrap()
    );
    assert_eq!(new_rd.calls.iter().filter(|c| *c == "read").count(), 1);
}

// spec: specs/ap/intent.md#R15
#[test]
fn r15_amend_metadata_sets_priority_checks_design_and_stamps_notes() {
    let mut f = led();
    // Non-integer priority is refused before any store call.
    let e = refusal(
        &mut f,
        &with(
            writer("amend", "pr-bad"),
            json!({"intent": "widget-report", "priority": "high"}),
        ),
    );
    assert_eq!(
        (e.code.as_str(), e.field.as_str()),
        ("invalid_input", "priority")
    );
    assert!(f.calls.is_empty());

    // Priority alone uses amend_intent_metadata and preserves status.
    let v = run(
        &mut f,
        &with(
            writer("amend", "pr1"),
            json!({"intent": "widget-report", "priority": 2}),
        ),
    );
    assert_eq!(v["outcome"], "applied");
    assert_eq!(f.o("widget-report")["priority"], 2);
    assert_eq!(f.o("widget-report")["status"], "draft");

    // Supplying design on an objective intent runs ## Ontology check before any apply.
    let bad_path = "/invented/bad-amend.md";
    f.files
        .insert(bad_path.into(), b"# No ontology section\n".to_vec());
    let calls_before = f.applies().len();
    let e = refusal(
        &mut f,
        &with(
            writer("amend", "d-bad"),
            json!({"intent": "widget-report", "design": bad_path}),
        ),
    );
    assert_eq!(e.code, "design_ontology_missing");
    assert!(e.after.is_none());
    assert_eq!(f.applies().len(), calls_before);

    // Valid design without null hypothesis succeeds with warning; changed notes routes through note_intent and stamps noted_at.
    let ok_path = "/invented/ok-amend.md";
    f.files.insert(ok_path.into(), TABLE.as_bytes().to_vec());
    let v = run(
        &mut f,
        &with(
            writer("amend", "dn1"),
            json!({"intent": "widget-report", "design": ok_path, "notes": "Updated note."}),
        ),
    );
    assert_eq!(v["outcome"], "applied");
    assert_eq!(f.o("widget-report")["design"], ok_path);
    assert_eq!(f.o("widget-report")["notes"], "Updated note.");
    assert!(f.o("widget-report")["noted_at"].is_string());
    assert_eq!(v["warnings"][0]["code"], "design_null_hypothesis_missing");
    assert!(
        f.applies()
            .iter()
            .any(|a| a["action_type"] == "note_intent")
    );
    let meta_apply = f
        .applies()
        .into_iter()
        .find(|a| a["request_id"] == "dn1-amend")
        .unwrap();
    assert!(meta_apply["parameters"].get("notes").is_none());
}

// spec: specs/ap/intent.md#R23
#[test]
fn r23_answer_accepts_25_positions_and_refuses_26() {
    let mut f = F::new();
    let qs: Vec<Value> = (1..=25)
        .map(|i| json!({"question": format!("Q{i}?"), "default": "d"}))
        .collect();
    run(&mut f, &with(draft(), json!({"questions": qs})));
    f.route("q-free", "widget-report");
    let ans25: Vec<Value> = (1..=25)
        .map(|i| json!({"question": i, "answer": format!("A{i}")}))
        .collect();
    let v = run(&mut f, &answer("a25", Value::from(ans25)));
    assert_eq!(v["outcome"], "applied");
    assert_eq!(f.o("widget-report")["questions"][24]["answer"], "A25");

    let ans26: Vec<Value> = (1..=26)
        .map(|i| json!({"question": i, "answer": format!("A{i}")}))
        .collect();
    let calls_before = f.calls.len();
    let e = refusal(&mut f, &answer("a26", Value::from(ans26)));
    assert_eq!(
        (e.code.as_str(), e.field.as_str()),
        ("invalid_input", "answers")
    );
    assert_eq!(f.calls.len(), calls_before);
}

// spec: specs/ap/intent.md#R25
// spec: specs/ap/intent.md#R27
#[test]
fn r25_r27_design_and_readiness_surface_null_hypothesis_warnings() {
    let (mut f, q) = designed(TABLE);
    unit_of(&mut f, "widget-one", "objective");
    let v = run(&mut f, &q);
    assert_eq!(v["outcome"], "applied");
    assert_eq!(v["warnings"][0]["code"], "design_null_hypothesis_missing");
    assert_eq!(v["warnings"][0]["field"], "design");

    let rd = json!({
        "op": "readiness",
        "intent": "widget-report",
        "for": "design",
        "agent": "agy",
        "session": "s-lead",
        "design": "/invented/DESIGN.md",
    });
    let rv = run(&mut f, &rd);
    assert_eq!(rv["ready"], true);
    let adv = rv["advisories"].as_array().unwrap();
    assert!(
        adv.iter()
            .any(|a| a["code"] == "design_null_hypothesis_missing" && a["field"] == "design"),
        "expected null_hypothesis advisory: {rv}"
    );

    // When a valid ## Null Hypothesis section is present, no warning/advisory is emitted.
    let with_nh = format!(
        "{TABLE}\n## Null Hypothesis\n\n| Option | Construct | Verdict |\n| --- | --- | --- |\n| Baseline | `NO` | REJECTED |\n"
    );
    f.files
        .insert("/invented/DESIGN.md".into(), with_nh.into_bytes());
    let v2 = run(&mut f, &with(q, json!({"request_id": "d2"})));
    assert!(v2.get("warnings").is_none(), "{v2}");
    let rv2 = run(&mut f, &rd);
    assert!(
        !rv2["advisories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["code"]
                .as_str()
                .is_some_and(|c| c.starts_with("design_null_hypothesis"))),
        "{rv2}"
    );
}

// spec: specs/ap/intent.md#R28
// spec: specs/ap/intent.md#R29
#[test]
fn r28_r29_clarify_focus_and_draft_entry_mode_warnings() {
    let mut f = F::new();
    let dv = run(&mut f, &draft());
    assert_eq!(dv["warnings"][0]["code"], "missing_entry_mode");
    assert_eq!(dv["warnings"][0]["field"], "entry_mode");

    f.route("q-name", "widget-report");
    run(
        &mut f,
        &with(
            writer("lead", "l1"),
            json!({"intent": "widget-report", "lead_session": "s-lead", "by": "q-name"}),
        ),
    );
    let cv = run(
        &mut f,
        &with(
            writer("clarify", "c1"),
            json!({
                "intent": "widget-report",
                "questions": [
                    {"question": "Q1?", "default": "d1"},
                    {"question": "Q2?", "default": "d2", "focus": "bogus_axis"},
                    {"question": "Q3?", "default": "d3", "focus": "niche_problem"}
                ]
            }),
        ),
    );
    let ws = cv["warnings"].as_array().unwrap();
    assert_eq!(ws.len(), 2, "{cv}");
    assert_eq!(ws[0]["code"], "missing_focus");
    assert_eq!(ws[1]["code"], "non_canonical_focus");
}

// spec: specs/ap/intent.md#R33
#[test]
fn r33_close_and_readiness_block_open_findings_with_close_hint() {
    let mut f = led();
    f.route("q-yes", "widget-report");
    run(
        &mut f,
        &with(
            writer("confirm", "cf1"),
            json!({"intent": "widget-report", "by": "q-yes"}),
        ),
    );
    run(
        &mut f,
        &with(
            writer("criterion", "ck1"),
            json!({"do": "check", "criterion": "cr1", "state": "pass", "evidence": "ok"}),
        ),
    );
    run(
        &mut f,
        &with(
            writer("criterion", "ck2"),
            json!({"do": "check", "criterion": "cr2", "state": "pass", "evidence": "ok"}),
        ),
    );
    let here = json!({"intent": oid("intent", "widget-report")});
    finding(&mut f, "fd-close-1", "open", here.clone());
    finding(&mut f, "fd-close-2", "planned", here);

    // `close` refuses findings_left with close hint and applies nothing.
    let calls_before = f.applies().len();
    let e = refusal(
        &mut f,
        &with(
            writer("close", "cl1"),
            json!({"intent": "widget-report", "reason": "done"}),
        ),
    );
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), e.after.as_deref()),
        ("findings_left", "intent", None)
    );
    assert_eq!(e.detail["count"], 2);
    assert_eq!(e.detail["findings"], json!(["fd-close-1", "fd-close-2"]));
    assert!(
        e.detail["hint"]
            .as_str()
            .unwrap()
            .ends_with("then close the intent."),
        "{}",
        e.detail["hint"]
    );
    assert_eq!(f.applies().len(), calls_before);

    // `readiness(for: "close")` exits 0 with ready: false and blocker findings_left.
    let rv = run(
        &mut f,
        &json!({
            "op": "readiness",
            "intent": "widget-report",
            "for": "close",
            "agent": "agy",
            "session": "s-lead",
            "reason": "done",
        }),
    );
    assert_eq!(rv["ready"], false, "{rv}");
    assert_eq!(rv["blockers"][0]["code"], "findings_left", "{rv}");
    assert!(
        rv["blockers"][0]["detail"]["hint"]
            .as_str()
            .unwrap()
            .ends_with("then close the intent."),
        "{rv}"
    );

    // Once findings are closed/dismissed, close succeeds.
    f.modify("fd-close-1", json!({"state": "closed"}));
    f.modify("fd-close-2", json!({"state": "dismissed"}));
    assert_eq!(
        run(
            &mut f,
            &with(
                writer("close", "cl2"),
                json!({"intent": "widget-report", "reason": "done"}),
            ),
        )["status"],
        "met"
    );
}

// spec: specs/ap/intent.md#R34
#[test]
fn r34_sync_accepts_interview_envelope_with_diagnostics_and_auto_routes_by() {
    let mut f = F::new();
    let req = json!({
        "sync": {
            "op": "sync",
            "request_id": "sy1",
            "agent": "agy",
            "session": "s-lead",
            "intent": "sync-demo",
            "round": 1,
            "origin": "q-start",
            "outcome": "Sync works end to end.",
            "first_user": "the owner",
            "entry_mode": "requirements_first",
            "priority": 1,
            "notes": "Round 1 notes.",
            "questions": [
                {"question": "[r1/q1] Which mode?", "default": "auto", "answer": "", "round": 1, "focus": "niche_problem"}
            ],
            "by": "q-free",
            "answers": [{"question": 1, "answer": "[owner:q-free] manual"}],
            "criteria": [{"statement": "It runs once.", "check": "See log."}],
        },
        "diagnostics": {"ready_to_assume": true, "open_first": []},
    });
    let v = run(&mut f, &req);
    assert_eq!(v["intent"], "sync-demo");
    assert_eq!(v["status"], "draft");
    assert_eq!(v["answered"], 1);
    assert_eq!(v["criteria"].as_array().unwrap().len(), 2); // given + synthesized First use:
    assert_eq!(f.o("q-free")["route"], "subject");
    assert_eq!(f.o("q-free")["subject"], oid("intent", "sync-demo"));
    assert_eq!(
        f.o("sync-demo")["questions"][0]["answer"],
        "[owner:q-free] manual"
    );
    assert_eq!(f.o("sync-demo")["priority"], 1);
    assert_eq!(f.o("sync-demo")["notes"], "Round 1 notes.");
    assert!(f.o("sync-demo")["noted_at"].is_string());
    assert!(
        f.applies()
            .iter()
            .any(|a| a["action_type"] == "route_request" && a["request_id"] == "sy1-route-by")
    );

    // Direct flat `{"op":"sync",...,"diagnostics":...}` form also remains accepted.
    let mut flat = req["sync"].clone();
    flat["request_id"] = json!("sy1-flat");
    flat["intent"] = json!("sync-demo-flat");
    flat["diagnostics"] = json!({"ready_to_assume": true});
    flat.as_object_mut().unwrap().remove("by");
    flat.as_object_mut().unwrap().remove("answers");
    let vf = run(&mut f, &flat);
    assert_eq!(vf["intent"], "sync-demo-flat");
    assert_eq!(vf["status"], "draft");
}

// spec: specs/ap/intent.md#R34
#[test]
fn r34_sync_envelope_refuses_op_smuggling_extra_outer_keys_and_bad_diagnostics() {
    let mut f = F::new();
    let base_sync = json!({
        "op": "sync",
        "request_id": "env-bad",
        "agent": "agy",
        "session": "s-lead",
        "intent": "sync-bad",
        "origin": "q-start",
        "outcome": "Refused.",
        "first_user": "the owner",
    });

    // Non-sync op smuggled inside {"sync": ...} must be refused on field "op".
    let mut retire_inner = base_sync.clone();
    retire_inner["op"] = json!("retire");
    let e = refusal(&mut f, &json!({"sync": retire_inner}));
    assert_eq!(e.code, "invalid_input");
    assert_eq!(e.field, "op");
    assert!(e.after.is_none());

    // Unknown outer key on the envelope must be refused.
    let e = refusal(&mut f, &json!({"sync": base_sync, "extra": 1}));
    assert_eq!(e.code, "invalid_input");
    assert_eq!(e.field, "extra");
    assert!(e.after.is_none());

    // Non-object/non-null outer diagnostics must be refused.
    let e = refusal(&mut f, &json!({"sync": base_sync, "diagnostics": "bad"}));
    assert_eq!(e.code, "invalid_input");
    assert_eq!(e.field, "diagnostics");
    assert!(e.after.is_none());

    // Non-object sync value must be refused on field "sync".
    let e = refusal(&mut f, &json!({"sync": "bad"}));
    assert_eq!(e.code, "invalid_input");
    assert_eq!(e.field, "sync");
    assert!(e.after.is_none());

    assert!(f.applies().is_empty());
}

// spec: specs/ap/intent.md#R34
#[test]
fn r34_sync_multi_round_merges_tagged_questions_shifts_answers_and_archives_defaults_above_25() {
    let mut f = F::new();
    let r1_qs: Vec<Value> = (1..=24)
        .map(|i| {
            json!({
                "question": format!("[r1/q{i}] Question {i}?"),
                "default": "d",
                "answer": if i == 24 { "[owner:q-start] keep me" } else { "[default_taken]" },
                "round": 1,
                "focus": "niche_problem",
            })
        })
        .collect();
    run(
        &mut f,
        &json!({
            "op": "sync",
            "request_id": "mr1",
            "agent": "agy",
            "session": "s-lead",
            "intent": "multi-round",
            "round": 1,
            "origin": "q-start",
            "outcome": "Multi round.",
            "first_user": "the owner",
            "questions": r1_qs,
            "criteria": [{"statement": "First use: owner tried it.", "check": "Log."}],
        }),
    );

    // Round 2 updates q24 (must NOT overwrite owner answer) and adds 3 new questions (total 27 -> archive 2 oldest defaults).
    let r2 = json!({
        "op": "sync",
        "request_id": "mr2",
        "agent": "agy",
        "session": "s-lead",
        "intent": "multi-round",
        "round": 2,
        "questions": [
            {"question": "[r1/q24] Question 24?", "default": "d2", "answer": "[default_taken]", "round": 1, "focus": "niche_problem"},
            {"question": "[r2/a] New A?", "default": "x", "answer": "", "round": 2, "focus": "edge_failure"},
            {"question": "[r2/b] New B?", "default": "y", "answer": "", "round": 2, "focus": "edge_failure"},
            {"question": "[r2/c] New C?", "default": "z", "answer": "", "round": 2, "focus": "criteria_lock"},
        ],
        "by": "q-free",
        "answers": [{"question": 3, "answer": "[owner:q-free] pick B"}],
    });
    let v = run(&mut f, &r2);
    assert_eq!(v["answered"], 1);
    let ws = v["warnings"].as_array().unwrap();
    assert!(
        ws.iter().any(|w| w["code"] == "questions_archived_at_cap"
            && w["kept"] == 25
            && w["archived_defaults"] == 2),
        "{v}"
    );
    let stored = f.o("multi-round")["questions"].as_array().unwrap();
    assert_eq!(stored.len(), 25);
    assert_eq!(stored[0]["question"], "[r1/q3] Question 3?"); // q1 and q2 archived
    let q24 = stored
        .iter()
        .find(|q| q["question"].as_str().unwrap().starts_with("[r1/q24]"))
        .unwrap();
    assert_eq!(q24["answer"], "[owner:q-start] keep me");
    let qb = stored
        .iter()
        .find(|q| q["question"].as_str().unwrap().starts_with("[r2/b]"))
        .unwrap();
    assert_eq!(qb["answer"], "[owner:q-free] pick B");
}

// spec: specs/ap/intent.md#R34
#[test]
fn r34_sync_archiving_clears_stale_clarify_rounds_to_empty_array() {
    let mut f = F::new();
    let r1_qs: Vec<Value> = (1..=25)
        .map(|i| {
            let mut q = json!({
                "question": format!("[r1/q{i}] Question {i}?"),
                "default": "d",
                "answer": "[default_taken]",
            });
            if i == 1 {
                q["round"] = json!(1);
                q["focus"] = json!("niche_problem");
            }
            q
        })
        .collect();
    run(
        &mut f,
        &json!({
            "op": "sync",
            "request_id": "cr1",
            "agent": "agy",
            "session": "s-lead",
            "intent": "clear-rounds",
            "origin": "q-start",
            "outcome": "Clear stale clarify_rounds.",
            "first_user": "the owner",
            "questions": r1_qs,
            "criteria": [{"statement": "First use: owner tried it.", "check": "Log."}],
        }),
    );
    assert_eq!(
        f.o("clear-rounds")["clarify_rounds"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Round 2 adds one question without round/focus, archiving q1 and emptying merged_rounds.
    let v = run(
        &mut f,
        &json!({
            "op": "sync",
            "request_id": "cr2",
            "agent": "agy",
            "session": "s-lead",
            "intent": "clear-rounds",
            "questions": [
                {"question": "[r2/new] Follow up?", "default": "x", "answer": ""},
            ],
        }),
    );
    assert!(
        v["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "questions_archived_at_cap")
    );
    let clarify_call = f
        .applies()
        .into_iter()
        .find(|a| a["request_id"] == "cr2-clarify")
        .expect("cr2-clarify applied");
    assert_eq!(clarify_call["parameters"]["clarify_rounds"], json!([]));
    assert_eq!(f.o("clear-rounds")["clarify_rounds"], json!([]));
}

// spec: specs/ap/intent.md#R34
#[test]
fn r34_sync_content_hashed_criteria_replay_idempotently_after_mid_loop_failure() {
    let mut f = F::new();
    f.cut = Some(("add_criterion", 1)); // fail on the 2nd criterion
    let req = json!({
        "op": "sync",
        "request_id": "hc1",
        "agent": "agy",
        "session": "s-lead",
        "intent": "hash-replay",
        "origin": "q-start",
        "outcome": "Hash replay.",
        "first_user": "the owner",
        "criteria": [
            {"statement": "Criterion Alpha.", "check": "Check A."},
            {"statement": "Criterion Beta.", "check": "Check B."},
            {"statement": "First use: owner used it.", "check": "Check F."},
        ],
    });
    let err = refusal(&mut f, &req);
    assert_eq!(err.code, "process_failed");
    assert_eq!(err.criteria.len(), 1);
    assert!(err.after.as_deref().unwrap().starts_with("c-"));

    // Replay with the same request_id succeeds cleanly and adds only the 2 missing criteria.
    let v = run(&mut f, &req);
    assert_eq!(v["outcome"], "applied");
    assert_eq!(v["criteria"].as_array().unwrap().len(), 2);
    assert_eq!(f.criteria_of("hash-replay").len(), 3);

    // Every add_criterion request_id used content hash `hc1-c-<12 hex>` (<= 59 bytes).
    for a in f
        .applies()
        .into_iter()
        .filter(|a| a["action_type"] == "add_criterion")
    {
        let rid = a["request_id"].as_str().unwrap();
        assert!(rid.starts_with("hc1-c-") && rid.len() == 18, "{rid}");
    }

    // Third replay is a complete no-op on criteria.
    let v3 = run(&mut f, &req);
    assert_eq!(v3["criteria"], json!([]));
    assert_eq!(f.criteria_of("hash-replay").len(), 3);
}

// spec: specs/ap/intent.md#R34
#[test]
fn r34_sync_unchanged_substance_preserves_assumed_status_and_amended_at_and_dedupes_first_use() {
    let mut f = F::new();
    run(
        &mut f,
        &json!({
            "op": "sync",
            "request_id": "ua1",
            "agent": "agy",
            "session": "s-lead",
            "intent": "keep-assumed",
            "origin": "q-start",
            "outcome": "Keep assumed.",
            "first_user": "the owner",
            "why": "Because.",
        }),
    );
    f.route("q-name", "keep-assumed");
    run(
        &mut f,
        &with(
            writer("lead", "l1"),
            json!({"intent": "keep-assumed", "lead_session": "s-lead", "by": "q-name"}),
        ),
    );
    run(
        &mut f,
        &with(
            writer("assume", "as1"),
            json!({"intent": "keep-assumed", "reason": "Waiting on reply."}),
        ),
    );
    assert_eq!(f.o("keep-assumed")["status"], "assumed");
    let before_amended = f.o("keep-assumed")["amended_at"].clone();
    let crit_before = f.criteria_of("keep-assumed").len();
    assert_eq!(crit_before, 1); // synthesized First use:

    f.now = "2026-12-29T12:00:00Z".into();
    let v = run(
        &mut f,
        &json!({
            "op": "sync",
            "request_id": "ua2",
            "agent": "agy",
            "session": "s-lead",
            "intent": "keep-assumed",
            "outcome": "Keep assumed.",
            "first_user": "the owner",
            "why": "Because.",
            "questions": [{"question": "[r2/q1] Follow up?", "default": "yes"}],
        }),
    );
    assert_eq!(v["status"], "assumed");
    assert_eq!(f.o("keep-assumed")["amended_at"], before_amended);
    assert_eq!(f.criteria_of("keep-assumed").len(), 1); // First use: NOT duplicated
    assert!(!f.applies().iter().any(|a| a["request_id"] == "ua2-amend"));
}

// spec: specs/ap/intent.md#R34
#[test]
fn r34_sync_protects_confirmed_substance_and_preserves_passed_and_waived_criteria() {
    let mut f = F::new();
    run(
        &mut f,
        &json!({
            "op": "sync",
            "request_id": "cf1",
            "agent": "agy",
            "session": "s-lead",
            "intent": "conf-keep",
            "origin": "q-start",
            "outcome": "Original outcome.",
            "first_user": "the owner",
            "criteria": [
                {"statement": "Passes later.", "check": "Check P."},
                {"statement": "Waived later.", "check": "Check W."},
            ],
        }),
    );
    f.route("q-yes", "conf-keep");
    run(
        &mut f,
        &with(
            writer("confirm", "c1"),
            json!({"intent": "conf-keep", "by": "q-yes"}),
        ),
    );
    run(
        &mut f,
        &with(
            writer("criterion", "ck1"),
            json!({"do": "check", "criterion": "cr1", "state": "pass", "evidence": "ok"}),
        ),
    );
    run(
        &mut f,
        &with(
            writer("criterion", "wv1"),
            json!({"do": "waive", "criterion": "cr2", "by": "q-yes", "reason": "r"}),
        ),
    );

    // Changing substance on confirmed intent without allow_unconfirm is refused before any apply.
    let applies_before = f.applies().len();
    let e = refusal(
        &mut f,
        &json!({
            "op": "sync",
            "request_id": "cf2",
            "agent": "agy",
            "session": "s-lead",
            "intent": "conf-keep",
            "outcome": "Changed outcome.",
        }),
    );
    assert_eq!(e.code, "intent_already_confirmed");
    assert!(e.after.is_none());
    assert_eq!(f.applies().len(), applies_before);

    // Syncing unchanged substance with same passed criterion + new criterion preserves confirmed, pass, and waived.
    let v = run(
        &mut f,
        &json!({
            "op": "sync",
            "request_id": "cf3",
            "agent": "agy",
            "session": "s-lead",
            "intent": "conf-keep",
            "outcome": "Original outcome.",
            "criteria": [
                {"statement": "Passes later.", "check": "Check P."},
                {"statement": "Added later.", "check": "Check N."},
            ],
        }),
    );
    assert_eq!(v["status"], "confirmed");
    assert_eq!(v["criteria"].as_array().unwrap().len(), 1);
    assert_eq!(f.o("cr1")["state"], "pass");
    assert_eq!(f.o("cr2")["state"], "waived");
}
