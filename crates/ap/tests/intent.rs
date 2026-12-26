//! `ap intent` (README "One intent", `specs/ap/intent.md`) against a fake of `ont` that answers as the
//! engine does: the schema's actions on `intent`, `criterion` and `end_delegation` with their refusals,
//! request ids replayed as `already_applied`, the actor's role from the request member `role` or else
//! from `ONT_ROLE`, `expected` revisions, and searches qualified as the engine qualifies them.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
mod roles_file;
use ap::{
    host::{Answer, Failure, Reply, System},
    intent::{execute, text_of},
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
const WRITERS: [&str; 17] = [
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
];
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
    /// Number of upcoming `ont read` calls to refuse as an older engine (`invalid_argument` at `command`).
    no_read: usize,
    /// Optional custom refusal for the next `ont read` call itself.
    refuse_read: Option<Value>,
    /// Optional refusal for one item index of the next `ont read` call (`(index, exit, body)`).
    refuse_item: Option<(usize, u64, Value)>,
    /// If true, returns an unreadable `ont read` envelope (`answers` missing).
    unreadable_read: bool,
    /// Per-call search page cap for simulating continuation after `ont read` page 1.
    search_page_cap: Option<usize>,
    /// When set, items from this index onward in `ont read` return exit 2 `read_list_timeout`.
    timeout_from: Option<usize>,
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
            no_read: 0,
            refuse_read: None,
            refuse_item: None,
            unreadable_read: false,
            search_page_cap: None,
            timeout_from: None,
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
    /// Clears `intent` to `{"kind": "missing"}` as `ontology/work.schema.json` does.
    fn route_subject(&mut self, request: &str, to: Value) {
        self.modify(
            request,
            json!({"route": "subject", "subject": to, "intent": {"kind": "missing"}}),
        );
    }
    /// Sets a request aside (`set_request_aside`), clearing `intent` and `subject` to
    /// `{"kind": "missing"}` as `ontology/work.schema.json` does.
    fn set_aside(&mut self, request: &str, reason: &str) {
        self.modify(
            request,
            json!({
                "route": "aside",
                "route_reason": reason,
                "intent": {"kind": "missing"},
                "subject": {"kind": "missing"},
            }),
        );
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
            "read" => "read".into(),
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
                    "note_intent" => json!({"notes": p["notes"]}),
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
                let fv = if *v == json!({"kind": "missing"}) {
                    v.clone()
                } else {
                    json!({"kind": "value", "value": v})
                };
                (k.clone(), fv)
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
        let kind = body["object_type"].as_str().unwrap();
        let all = body["where"]["all"].as_array().unwrap();
        let on = |c: &Value| {
            let field = c["eq"][0].as_str().or(c["in"][0].as_str());
            field.unwrap().to_owned()
        };
        let eval_clause = |o: &Value, c: &Value| -> (Option<bool>, bool) {
            let p = on(c);
            let is_missing = o.get(&p) == Some(&json!({"kind": "missing"}));
            if is_missing {
                return (None, true);
            }
            let val = o.get(&p).unwrap_or(&Value::Null);
            let matched = match c["in"][1].as_array() {
                Some(any) => any.contains(val),
                None => *val == c["eq"][1],
            };
            (Some(matched), false)
        };
        // Match `engine/specs/ont/read-sql.md` R11: absent optional refs on an Ontology-owned type
        // are null (not unknown) and stay qualified; an explicit non-value `{"kind": "missing"}`
        // stays unknown, and sets `qualified: false` only when the filter's three-valued verdict
        // for that object is not false.
        let mut qualified = !self.unqualified;
        let mut found = Vec::new();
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
        for (k, o) in &self.objects {
            if o["object_type"] != kind {
                continue;
            }
            let mut any_false = false;
            let mut any_unknown = false;
            let mut used_unresolved = false;
            for c in all {
                let (v, unres) = eval_clause(o, c);
                if unres {
                    used_unresolved = true;
                }
                match v {
                    Some(false) => any_false = true,
                    None => any_unknown = true,
                    Some(true) => {}
                }
            }
            if !any_false && used_unresolved {
                qualified = false;
            }
            if !any_false && !any_unknown {
                found.push(json!({"id": oid(kind, k), "head": {"fields": fields_for(o)}}));
            }
        }
        let from: usize = body["continuation"]
            .as_str()
            .map_or(0, |c| c.parse().unwrap());
        let mut page = body["limit"].as_u64().unwrap() as usize;
        if let Some(cap) = self.search_page_cap {
            page = page.min(cap);
        }
        let to = (from + page).min(found.len());
        let next = (to < found.len()).then(|| to.to_string());
        ok(
            json!({"basis": {"qualified": qualified}, "objects": found[from..to], "continuation": next}),
        )
    }
    fn read_list(&mut self, body: &Value) -> Answer {
        if self.no_read > 0 {
            self.no_read -= 1;
            return refused(json!({"code": "invalid_argument", "field": "command"}));
        }
        if let Some(r) = self.refuse_read.take() {
            return refused(r);
        }
        if self.unreadable_read {
            return reply(true, json!({"status": "ok"}));
        }
        assert_eq!(body["domain"], "work");
        let reads = body["reads"].as_array().unwrap();
        assert!((1..=32).contains(&reads.len()));
        let refuse_item = self.refuse_item.take();
        let timeout_from = self.timeout_from.take();
        let mut answers = Vec::with_capacity(reads.len());
        for (i, item) in reads.iter().enumerate() {
            if timeout_from.is_some_and(|from| i >= from) {
                answers.push(json!({
                    "exit": 2,
                    "answer": {"status": "refused", "code": "read_list_timeout"},
                }));
                continue;
            }
            if let Some((idx, exit, ref ans)) = refuse_item
                && idx == i
            {
                answers.push(json!({"exit": exit, "answer": ans}));
                continue;
            }
            let req = &item["request"];
            let ans = match item["op"].as_str().unwrap() {
                "get" => self.get(req),
                "search" => self.search(req),
                "log" => self.log(req),
                other => panic!("ont read op {other}"),
            }
            .unwrap();
            let parsed: Value = serde_json::from_slice(&ans.bytes).unwrap();
            let exit = if ans.success { 0 } else { 2 };
            answers.push(json!({"exit": exit, "answer": parsed}));
        }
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
        if self.busy > 0 {
            self.busy -= 1;
            return refused(json!({"code": "store_busy"}));
        }
        match args[0].as_str() {
            "action" => {
                assert_eq!(args, ["action", "apply", "--client", "ap"]);
                self.apply(input)
            }
            "get" => self.get(input),
            "search" => self.search(input),
            "log" => self.log(input),
            "render" => self.render(input),
            "read" => self.read_list(input),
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
    assert_eq!(f.names(), ["read"]);
    let reads = f.calls[0].1["reads"].as_array().unwrap();
    assert_eq!(reads.len(), 5);
    assert_eq!(reads[0]["op"], "get");
    assert_eq!(reads[0]["request"]["id"], oid("intent", "widget-report"));
    assert_eq!(reads[1]["op"], "search");
    assert_eq!(reads[1]["request"]["object_type"], "criterion");
    assert_eq!(
        reads[1]["request"]["where"],
        json!({"all": [{"eq": ["intent", oid("intent", "widget-report")]}]})
    );
    assert_eq!(reads[2]["op"], "search");
    assert_eq!(reads[2]["request"]["object_type"], "request");
    assert_eq!(
        reads[2]["request"]["where"],
        json!({"all": [
            {"eq": ["intent", oid("intent", "widget-report")]},
            {"eq": ["status", "current"]},
            {"eq": ["route", "intent"]}
        ]})
    );
    assert_eq!(
        reads[2]["request"]["select"],
        json!(["intent", "topic", "kind", "said_at", "words_verified"])
    );
    assert_eq!(reads[2]["request"]["limit"], 1000);
    assert_eq!(reads[3]["op"], "search");
    assert_eq!(reads[3]["request"]["object_type"], "request");
    assert_eq!(
        reads[3]["request"]["where"],
        json!({"all": [
            {"eq": ["subject", oid("intent", "widget-report")]},
            {"eq": ["status", "current"]},
            {"eq": ["route", "subject"]}
        ]})
    );
    assert_eq!(
        reads[3]["request"]["select"],
        json!(["subject", "topic", "kind", "said_at", "words_verified"])
    );
    assert_eq!(reads[3]["request"]["limit"], 1000);
    assert_eq!(reads[4]["op"], "log");
    assert_eq!(reads[4]["request"]["action_type"], "add_criterion");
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
    // Every page, sorted by time then key.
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
    f.calls.clear();
    let v = show(&mut f);
    assert_eq!(f.names(), ["read", "search criterion"]);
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
    // The log is read to its end, a page at a time.
    for page in [200, 1] {
        f.page = page;
        f.calls.clear();
        let v = show(&mut f);
        assert_eq!(keys(&v), [json!("k-zz"), json!("k-aa"), json!("k-mm")]);
        // First page comes in `ont read`; remaining pages continue with single `ont log` calls.
        let single_logs = f.calls.iter().filter(|c| c.0[0] == "log").count();
        assert_eq!(f.calls[0].0[0], "read");
        assert_eq!(single_logs, if page == 1 { 2 } else { 0 });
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
    // Page 1 came from `ont read`, so pages 2..=4 are three single `ont log` calls; pages 5..9 are skipped.
    assert_eq!(f.calls[0].0[0], "read");
    assert_eq!(
        log_calls.len(),
        3,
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
    assert_eq!(f.names(), ["read"]);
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
    assert_eq!(reads.len(), 5);
    let req_searches: Vec<&Value> = reads
        .iter()
        .filter(|r| r["op"] == "search" && r["request"]["object_type"] == "request")
        .map(|r| &r["request"])
        .collect();
    assert_eq!(req_searches.len(), 2);
    assert_eq!(
        req_searches[0]["where"],
        json!({"all": [
            {"eq": ["intent", oid("intent", "widget-report")]},
            {"eq": ["status", "current"]},
            {"eq": ["route", "intent"]}
        ]})
    );
    assert_eq!(
        req_searches[0]["select"],
        json!(["intent", "topic", "kind", "said_at", "words_verified"])
    );
    assert_eq!(req_searches[0]["limit"], 1000);
    assert_eq!(
        req_searches[1]["where"],
        json!({"all": [
            {"eq": ["subject", oid("intent", "widget-report")]},
            {"eq": ["status", "current"]},
            {"eq": ["route", "subject"]}
        ]})
    );
    assert_eq!(
        req_searches[1]["select"],
        json!(["subject", "topic", "kind", "said_at", "words_verified"])
    );
    assert_eq!(req_searches[1]["limit"], 1000);
    assert_eq!(reads[4]["op"], "log");
    assert_eq!(reads[4]["request"]["action_type"], "add_criterion");
    assert_eq!(reads[4]["request"]["param_intent_key"], "widget-report");
    assert_eq!(
        f.calls.iter().filter(|c| c.0[0] == "log").count(),
        0,
        "pushdown must skip unrelated intents in the single ont read call"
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
        ("intent_not_confirmed", 1, 0)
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
            .all(|c| ["action", "get", "search", "log", "read"].contains(&c.0[0].as_str()))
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
        json!({"intent": "widget-report", "outcome": "applied", "status": before["status"]})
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

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_old_and_new_paths_match_byte_for_byte_with_rich_intent_and_refusal() {
    let mut f = led();
    // Questions on the intent.
    f.modify(
        "widget-report",
        json!({"questions": [
            {"question": "Who reads it?", "default": "Leads", "answer": "Every Lead"},
            {"question": "Deadline?", "default": "Friday", "answer": ""}
        ]}),
    );
    // Requests of both forms (old `route: intent` and v24+ `route: subject`), plus noise.
    f.route("q-yes", "widget-report");
    f.route("q-two", "other-one");
    f.route_subject("q-free", oid("intent", "widget-report"));
    f.route_subject("q-stop", oid("unit", "widget-report"));
    f.route_subject("q-waive", oid("intent", "other-one"));
    // Related findings, holds, and units present in the store (must not leak into `show`).
    f.put(
        "f-1",
        json!({"object_type": "finding", "state": "open", "intent": oid("intent", "widget-report"),
            "severity": "act", "summary": "Sample finding"}),
    );
    f.put(
        "h-1",
        json!({"object_type": "hold", "status": "active", "subject": oid("intent", "widget-report"),
            "effect": "Sample hold"}),
    );
    f.put(
        "u-1",
        json!({"object_type": "unit", "state": "ready", "intent": oid("intent", "widget-report"),
            "lane": "objective"}),
    );
    // Extra unlogged criterion (must sort before logged criteria) and another logged one.
    f.put(
        "cr-unlogged",
        json!({"object_type": "criterion", "intent": oid("intent", "widget-report"),
            "statement": "Unlogged.", "check": "check u", "state": "open", "added_at": "2026-11-17T12:05:00Z"}),
    );

    f.calls.clear();
    let old_val = ap::store::intent_show_single(&mut f, None, "widget-report").unwrap();
    let old_bytes = serde_json::to_vec(&old_val).unwrap();
    let old_calls = f.calls.len();
    assert_eq!(old_calls, 5, "old single path makes get + 3 search + log");

    f.calls.clear();
    let new_val = show(&mut f);
    let new_bytes = serde_json::to_vec(&new_val).unwrap();
    assert_eq!(f.names(), ["read"], "new path makes one ont read start");
    assert_eq!(new_bytes, old_bytes, "JSON output must match byte for byte");

    // Refused read in the middle (`requests` route=intent at index 2): same refusal on both paths.
    f.refuse_item = Some((2, 2, json!({"status": "refused", "code": "not_granted"})));
    let err_new = refusal(&mut f, &json!({"op": "show", "intent": "widget-report"}));
    assert_eq!(
        (err_new.code.as_str(), err_new.field.as_str()),
        ("not_granted", "requests")
    );

    struct RefuseSecondRequestSearch(F);
    impl System for RefuseSecondRequestSearch {
        fn call(&mut self, p: &str, a: &[String], i: &Value, ms: u64) -> Answer {
            if a.first().map(String::as_str) == Some("search") && i["object_type"] == "request" {
                return refused(json!({"code": "not_granted"}));
            }
            self.0.call(p, a, i, ms)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.0.pause(d);
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.0.environment()
        }
    }
    let mut wrapped = RefuseSecondRequestSearch(f);
    let err_old = ap::store::intent_show_single(&mut wrapped, None, "widget-report").unwrap_err();
    assert_eq!(
        (ap::store::code(&err_old), err_old.field.as_str()),
        (err_new.code.clone(), err_new.field.as_str())
    );
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_request_filters_match_client_filter_for_older_schema_heads() {
    let mut f = led();
    // Simulate a pre-v24 request head: route=intent, no `subject` key at all.
    f.put(
        "q-pre-v24",
        json!({"object_type": "request", "kind": "order", "said_at": "2026-11-17T11:20:00Z",
            "status": "current", "route": "intent", "intent": oid("intent", "widget-report"),
            "topic": "legacy", "words_verified": true}),
    );
    // Simulate a head with route=intent and absent `intent` (must be treated as null, not unqualified).
    f.put(
        "q-intent-absent",
        json!({"object_type": "request", "kind": "order", "said_at": "2026-11-17T11:21:00Z",
            "status": "current", "route": "intent", "topic": "no-intent", "words_verified": true}),
    );
    // Simulate a v24+ head routed to a unit of the same key (must not match intent).
    f.route_subject("q-stop", oid("unit", "widget-report"));
    // Simulate a v24+ head routed to this intent via `subject`.
    f.route_subject("q-free", oid("intent", "widget-report"));
    // Simulate a request set aside (`intent` and `subject` both explicitly `{"kind": "missing"}`).
    f.put(
        "q-aside",
        json!({"object_type": "request", "kind": "order", "said_at": "2026-11-17T11:21:30Z",
            "status": "current", "route": "unrouted", "topic": "aside-topic", "words_verified": true}),
    );
    f.set_aside("q-aside", "answered directly");

    let v = show(&mut f);
    let reqs: Vec<&str> = v["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["request"].as_str().unwrap())
        .collect();
    assert_eq!(reqs, ["q-start", "q-pre-v24", "q-name", "q-free"]);

    // Explicit `{"kind": "missing"}` on optional `subject` with `route: "aside"` gives verdict
    // false for both request filters, so it stays qualified (no refusal).
    f.put(
        "q-subj-missing-aside",
        json!({"object_type": "request", "kind": "order", "said_at": "2026-11-17T11:22:00Z",
            "status": "current", "route": "aside", "subject": {"kind": "missing"},
            "topic": "missing-subj-aside", "words_verified": true}),
    );
    let v2 = show(&mut f);
    assert_eq!(v2["requests"], v["requests"]);

    // Explicit `{"kind": "missing"}` on optional `subject` with `route: "subject"` and
    // `status: "current"` makes the `ont read` request search unqualified; `show` falls back once
    // to the filter-free single calls and excludes it.
    f.put(
        "q-subj-missing",
        json!({"object_type": "request", "kind": "order", "said_at": "2026-11-17T11:22:30Z",
            "status": "current", "route": "subject", "subject": {"kind": "missing"},
            "topic": "missing-subj", "words_verified": true}),
    );
    f.calls.clear();
    let v3 = show(&mut f);
    assert_eq!(v3["requests"], v["requests"]);
    assert_eq!(
        f.calls.iter().map(|c| c.0[0].as_str()).collect::<Vec<_>>(),
        ["read", "get", "search", "search", "search", "log"]
    );
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_continues_paginated_request_searches_with_single_calls() {
    let mut f = led();
    f.route("q-yes", "widget-report");
    f.route_subject("q-free", oid("intent", "widget-report"));
    f.route_subject("q-waive", oid("intent", "widget-report"));
    f.search_page_cap = Some(1);
    f.calls.clear();

    let v = show(&mut f);
    assert_eq!(f.calls[0].0[0], "read", "first pages come from ont read");
    assert!(
        f.calls.iter().skip(1).all(|c| c.0[0] == "search"),
        "continuations must use single ont search calls: {:?}",
        f.names()
    );
    let reqs: Vec<&str> = v["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["request"].as_str().unwrap())
        .collect();
    assert_eq!(reqs, ["q-start", "q-name", "q-yes", "q-free", "q-waive"]);
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_unreadable_read_list_and_refused_items() {
    let mut f = led();
    // Unreadable envelope fails without falling back.
    f.unreadable_read = true;
    let e = refusal(&mut f, &json!({"op": "show", "intent": "widget-report"}));
    assert_eq!(e.code, "store_answer_unreadable");
    assert_eq!(f.names(), ["read"]);

    // Non-`read_list_timeout` refusal inside an item propagates without falling back or retrying.
    f.unreadable_read = false;
    f.refuse_item = Some((1, 2, json!({"status": "refused", "code": "not_granted"})));
    f.calls.clear();
    let e = refusal(&mut f, &json!({"op": "show", "intent": "widget-report"}));
    assert_eq!(
        (e.code.as_str(), e.field.as_str()),
        ("not_granted", "criteria")
    );
    assert_eq!(f.names(), ["read"]);

    // With >1 criteria, refused `log` item returns error at `criteria`.
    f.refuse_item = Some((4, 2, json!({"status": "refused", "code": "not_granted"})));
    f.calls.clear();
    let e = refusal(&mut f, &json!({"op": "show", "intent": "widget-report"}));
    assert_eq!(
        (e.code.as_str(), e.field.as_str()),
        ("not_granted", "criteria")
    );

    // With 0 or 1 criteria, refused `log` item is ignored.
    let mut f1 = F::new();
    f1.put(
        "only-one",
        json!({"object_type": "intent", "status": "draft", "outcome": "O", "first_user": "U"}),
    );
    f1.put(
        "c-1",
        json!({"object_type": "criterion", "intent": oid("intent", "only-one"),
            "statement": "S", "check": "C", "state": "open", "added_at": "2026-11-17T12:00:01Z"}),
    );
    f1.refuse_item = Some((4, 2, json!({"status": "refused", "code": "not_granted"})));
    let v = run(&mut f1, &json!({"op": "show", "intent": "only-one"}));
    assert_eq!(v["criteria"].as_array().unwrap().len(), 1);
}

// spec: specs/ap/intent.md#R21
#[test]
fn r21_read_list_fallback_is_one_shot_for_unknown_command_and_retries_busy() {
    let mut f = led();
    // 1. Old `ont` refuses `read` with `invalid_argument` at `command`: falls back once.
    f.no_read = 1;
    f.calls.clear();
    let v = show(&mut f);
    assert_eq!(v["intent"], "widget-report");
    assert_eq!(f.calls[0].0[0], "read");
    assert_eq!(f.calls[1].0[0], "get");
    assert!(f.calls.iter().skip(1).all(|c| c.0[0] != "read"));

    // 2. Next call tries `ont read` again (not permanently disabled).
    f.calls.clear();
    let v2 = show(&mut f);
    assert_eq!(v2, v);
    assert_eq!(f.names(), ["read"]);

    // 3. `store_busy` on `ont read` retries `ont read` (does not fall back).
    f.busy = 2;
    f.pauses = 0;
    f.calls.clear();
    let v3 = show(&mut f);
    assert_eq!(v3, v);
    assert_eq!(f.pauses, 2);
    assert_eq!(f.names(), ["read", "read", "read"]);

    // 4. Non-unknown-command refusal (`invalid_request` at `domain`) does NOT fall back.
    f.refuse_read = Some(json!({"code": "invalid_request", "field": "domain"}));
    f.calls.clear();
    let e = refusal(&mut f, &json!({"op": "show", "intent": "widget-report"}));
    assert_eq!(e.code, "invalid_request");
    assert_eq!(f.names(), ["read"]);

    // 5. Door service refusal (`invalid_request` at `op`) falls back once to single calls.
    struct OldDoor(F, bool);
    impl System for OldDoor {
        fn call(&mut self, p: &str, a: &[String], i: &Value, ms: u64) -> Answer {
            if self.1 && a.first().map(String::as_str) == Some("read") {
                self.1 = false;
                self.0.calls.push((a.to_vec(), i.clone()));
                return Err(Failure {
                    code: "invalid_request",
                    field: "op".into(),
                    detail: json!({"code": "invalid_request"}),
                });
            }
            self.0.call(p, a, i, ms)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.0.pause(d);
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.0.environment()
        }
    }
    let mut old_door = OldDoor(f, true);
    old_door.0.calls.clear();
    let v4 = execute(
        &mut old_door,
        None,
        &json!({"op": "show", "intent": "widget-report"}),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_vec(&v4).unwrap(),
        serde_json::to_vec(&v).unwrap()
    );
    assert_eq!(
        old_door
            .0
            .calls
            .iter()
            .map(|c| c.0[0].as_str())
            .collect::<Vec<&str>>(),
        ["read", "get", "search", "search", "search", "log"]
    );
    old_door.0.calls.clear();
    let v5 = execute(
        &mut old_door,
        None,
        &json!({"op": "show", "intent": "widget-report"}),
    )
    .unwrap();
    assert_eq!(v5, v);
    assert_eq!(old_door.0.names(), ["read"]);
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_read_list_timeout_at_get_reasks_each_by_single_call() {
    let mut f = led();
    let full = show(&mut f);
    let full_bytes = serde_json::to_vec(&full).unwrap();

    f.timeout_from = Some(0);
    f.calls.clear();
    let retried = show(&mut f);
    let retried_bytes = serde_json::to_vec(&retried).unwrap();
    assert_eq!(retried_bytes, full_bytes);
    assert_eq!(
        f.calls
            .iter()
            .map(|c| c.0[0].as_str())
            .collect::<Vec<&str>>(),
        ["read", "get", "search", "search", "search", "log"]
    );
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_read_list_timeout_at_log_only_reasks_log() {
    let mut f = led();
    let full = show(&mut f);
    let full_bytes = serde_json::to_vec(&full).unwrap();

    f.timeout_from = Some(4);
    f.calls.clear();
    let retried = show(&mut f);
    let retried_bytes = serde_json::to_vec(&retried).unwrap();
    assert_eq!(retried_bytes, full_bytes);
    assert_eq!(
        f.calls
            .iter()
            .map(|c| c.0[0].as_str())
            .collect::<Vec<&str>>(),
        ["read", "log"]
    );
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_read_list_timeout_at_log_skips_retry_for_zero_or_one_criterion() {
    struct FailSingleLog(F);
    impl System for FailSingleLog {
        fn call(&mut self, p: &str, a: &[String], i: &Value, ms: u64) -> Answer {
            if a.first().map(String::as_str) == Some("log") {
                self.0.calls.push((a.to_vec(), i.clone()));
                return refused(json!({"code": "not_granted"}));
            }
            self.0.call(p, a, i, ms)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.0.pause(d);
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.0.environment()
        }
    }

    for (name, with_criterion) in [("zero-crit", false), ("one-crit", true)] {
        let mut f = F::new();
        f.put(
            name,
            json!({"object_type": "intent", "status": "draft", "outcome": "O", "first_user": "U"}),
        );
        if with_criterion {
            f.put(
                "c-1",
                json!({"object_type": "criterion", "intent": oid("intent", name),
                    "statement": "S", "check": "C", "state": "open", "added_at": "2026-11-17T12:00:01Z"}),
            );
        }
        f.timeout_from = Some(4);
        f.calls.clear();
        let mut g = FailSingleLog(f);
        let v = execute(&mut g, None, &json!({"op": "show", "intent": name}))
            .expect("must not retry unneeded log item");
        assert_eq!(
            v["criteria"].as_array().unwrap().len(),
            usize::from(with_criterion)
        );
        assert_eq!(g.0.names(), ["read"], "{name}: {:?}", g.0.names());
    }
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_read_list_timeout_does_not_loop_and_refuses_other_codes() {
    struct LoopGuard(F, bool);
    impl System for LoopGuard {
        fn call(&mut self, p: &str, a: &[String], i: &Value, ms: u64) -> Answer {
            if self.1 && a.first().map(String::as_str) == Some("search") {
                self.1 = false;
                self.0.calls.push((a.to_vec(), i.clone()));
                return refused(json!({"code": "read_list_timeout"}));
            }
            self.0.call(p, a, i, ms)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.0.pause(d);
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.0.environment()
        }
    }
    let mut f = led();
    f.refuse_item = Some((
        1,
        2,
        json!({"status": "refused", "code": "read_list_timeout"}),
    ));
    let mut g = LoopGuard(f, true);
    let e = execute(
        &mut g,
        None,
        &json!({"op": "show", "intent": "widget-report"}),
    )
    .expect_err("must stop after one retry");
    assert_eq!(
        (e.code.as_str(), e.field.as_str()),
        ("read_list_timeout", "criteria")
    );
    assert_eq!(
        g.0.calls
            .iter()
            .map(|c| c.0[0].as_str())
            .collect::<Vec<&str>>(),
        ["read", "search"]
    );
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_output_too_large_and_door_bound_fall_back_once() {
    struct FaultRead {
        inner: F,
        fault: Option<Failure>,
    }
    impl System for FaultRead {
        fn call(&mut self, p: &str, a: &[String], i: &Value, ms: u64) -> Answer {
            if a.first().map(String::as_str) == Some("read")
                && let Some(err) = self.fault.take()
            {
                self.inner.calls.push((a.to_vec(), i.clone()));
                return Err(err);
            }
            self.inner.call(p, a, i, ms)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d);
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }

    let mut f = led();
    let full = show(&mut f);
    let full_bytes = serde_json::to_vec(&full).unwrap();

    // 1. `output_too_large` (> 8 MiB combined `ont read` stdout) falls back once to single calls.
    let mut s1 = FaultRead {
        inner: f,
        fault: Some(Failure {
            code: "process_failed",
            field: "ont".into(),
            detail: json!({"cause": "output_too_large", "stream": "stdout", "ms": 1, "bound_ms": 30000}),
        }),
    };
    s1.inner.calls.clear();
    let v1 = execute(
        &mut s1,
        None,
        &json!({"op": "show", "intent": "widget-report"}),
    )
    .unwrap();
    assert_eq!(serde_json::to_vec(&v1).unwrap(), full_bytes);
    assert_eq!(s1.inner.calls[0].0[0], "read");
    assert_eq!(s1.inner.calls[1].0[0], "get");
    assert!(s1.inner.calls.iter().skip(1).all(|c| c.0[0] != "read"));
    s1.inner.calls.clear();
    let v1_next = execute(
        &mut s1,
        None,
        &json!({"op": "show", "intent": "widget-report"}),
    )
    .unwrap();
    assert_eq!(serde_json::to_vec(&v1_next).unwrap(), full_bytes);
    assert_eq!(s1.inner.names(), ["read"]);

    // 2. Door `bound` (> 2 MiB `SERVICE_STREAM_MAX`) falls back once to single calls.
    s1.fault = Some(Failure {
        code: "no_door",
        field: "AP_DOOR_SERVICE".into(),
        detail: json!("bound"),
    });
    s1.inner.calls.clear();
    let v2 = execute(
        &mut s1,
        None,
        &json!({"op": "show", "intent": "widget-report"}),
    )
    .unwrap();
    assert_eq!(serde_json::to_vec(&v2).unwrap(), full_bytes);
    assert_eq!(s1.inner.calls[0].0[0], "read");
    assert_eq!(s1.inner.calls[1].0[0], "get");
    assert!(s1.inner.calls.iter().skip(1).all(|c| c.0[0] != "read"));
    s1.inner.calls.clear();
    let v2_next = execute(
        &mut s1,
        None,
        &json!({"op": "show", "intent": "widget-report"}),
    )
    .unwrap();
    assert_eq!(serde_json::to_vec(&v2_next).unwrap(), full_bytes);
    assert_eq!(s1.inner.names(), ["read"]);
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_read_list_timeout_search_halves_on_output_too_large() {
    struct HalveOnBig {
        inner: F,
        limits: Vec<u64>,
        fail_above: u64,
    }
    impl System for HalveOnBig {
        fn call(&mut self, p: &str, a: &[String], i: &Value, ms: u64) -> Answer {
            if a.first().map(String::as_str) == Some("search") && i["object_type"] == "request" {
                let limit = i["limit"].as_u64().unwrap();
                self.limits.push(limit);
                if limit > self.fail_above {
                    return Err(Failure {
                        code: "process_failed",
                        field: "ont".into(),
                        detail: json!({"cause": "output_too_large", "stream": "stdout", "ms": 1, "bound_ms": ms}),
                    });
                }
            }
            self.inner.call(p, a, i, ms)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d);
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }

    let mut f = led();
    f.route("q-yes", "widget-report");
    let full = show(&mut f);
    let full_bytes = serde_json::to_vec(&full).unwrap();

    f.search_page_cap = Some(1);
    f.refuse_item = Some((
        2,
        2,
        json!({"status": "refused", "code": "read_list_timeout"}),
    ));
    f.calls.clear();
    let mut g = HalveOnBig {
        inner: f,
        limits: vec![],
        fail_above: 500,
    };
    let got = execute(
        &mut g,
        None,
        &json!({"op": "show", "intent": "widget-report"}),
    )
    .unwrap();
    assert_eq!(serde_json::to_vec(&got).unwrap(), full_bytes);
    assert_eq!(g.limits[0], 1000);
    assert_eq!(g.limits[1], 500);
    assert!(
        g.limits.iter().skip(1).all(|&l| l == 500),
        "continuation keeps the halved limit: {:?}",
        g.limits
    );
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_whole_list_refusal_names_single_call_field() {
    let mut f = led();
    f.refuse_read = Some(json!({"code": "not_granted"}));
    let err_show = refusal(&mut f, &json!({"op": "show", "intent": "widget-report"}));
    assert_eq!(
        (err_show.code.as_str(), err_show.field.as_str()),
        ("not_granted", "intent")
    );

    let intent_fields = f.o("widget-report").clone();
    f.refuse_read = Some(json!({"code": "not_granted"}));
    let err_shown =
        ap::store::intent_shown(&mut f, None, "widget-report", intent_fields).unwrap_err();
    assert_eq!(
        (
            ap::store::code(&err_shown).as_str(),
            err_shown.field.as_str()
        ),
        ("not_granted", "criteria")
    );
}

// spec: specs/ap/intent.md#R18
#[test]
#[ignore = "needs the engine in ONT_BIN as uid 0; run by hand: sudo env ONT_BIN=/path/to/ont cargo test --locked -p ap --test intent engine_r18_show_with_routed_other_subject_and_aside_request -- --ignored"]
fn engine_r18_show_with_routed_other_subject_and_aside_request() {
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    let ont = PathBuf::from(std::env::var("ONT_BIN").expect("ONT_BIN names the engine"));
    let dir = std::env::temp_dir().join(format!("ap-intent-r18-engine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = dir.join("store");
    std::fs::create_dir_all(&store).unwrap();
    let schema_path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ontology/work.schema.json");
    let schema: Value =
        serde_json::from_str(&std::fs::read_to_string(&schema_path).unwrap()).unwrap();
    let ont_call = |args: &[&str], now: Option<&str>, input: &str| -> Value {
        let mut cmd = Command::new(&ont);
        cmd.arg("--store").arg(&store);
        if let Some(n) = now {
            cmd.args(["--now", n]);
        }
        let mut child = cmd
            .args(args)
            .env_remove("ONT_ROLE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "ont {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    let installed = ont_call(
        &["schema", "install", schema_path.to_str().unwrap()],
        None,
        "",
    );
    assert_eq!(installed["status"], "ok", "{installed}");
    roles_file::put(&store, &schema);

    let now = "1794917400"; // 2026-11-17T12:10:00Z
    let apply = |action: &str, rid: &str, parameters: Value| -> Value {
        let body = json!({
            "action_type": action,
            "request_id": rid,
            "agent": "r18-test",
            "role": "lead",
            "parameters": parameters,
        });
        let v = ont_call(
            &["action", "apply", "--client", "ap"],
            Some(now),
            &body.to_string(),
        );
        assert_eq!(v["result"]["outcome"], "applied", "{v}");
        v
    };
    let created = |v: &Value, kind: &str| -> Value {
        v["result"]["edits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"]["object_type"] == kind && e["change"] == "initial")
            .unwrap()["id"]
            .clone()
    };

    let q1 = created(
        &apply(
            "record_request",
            "r18-req-intent",
            json!({"words": "Build widget report", "words_verified": true, "reading": "build widget",
                "kind": "order", "topic": "widget", "said_at": "2026-11-17T12:00:00Z"}),
        ),
        "request",
    );
    apply(
        "draft_intent",
        "r18-draft-widget",
        json!({"intent": oid("intent", "widget-report"), "outcome": "Widget report works",
            "first_user": "Lead", "origin": q1}),
    );
    let q2 = created(
        &apply(
            "record_request",
            "r18-req-other",
            json!({"words": "Build other thing", "words_verified": true, "reading": "build other",
                "kind": "order", "topic": "other", "said_at": "2026-11-17T12:01:00Z"}),
        ),
        "request",
    );
    apply(
        "draft_intent",
        "r18-draft-other",
        json!({"intent": oid("intent", "other-intent"), "outcome": "Other works",
            "first_user": "Lead", "origin": q2}),
    );
    let q3 = created(
        &apply(
            "record_request",
            "r18-req-routed-other",
            json!({"words": "For other subject", "words_verified": true, "reading": "other subject",
                "kind": "order", "topic": "other", "said_at": "2026-11-17T12:02:00Z"}),
        ),
        "request",
    );
    apply(
        "route_request",
        "r18-route-other",
        json!({"request": q3, "subject": oid("intent", "other-intent")}),
    );
    let q4 = created(
        &apply(
            "record_request",
            "r18-req-aside",
            json!({"words": "Just a remark", "words_verified": true, "reading": "remark",
                "kind": "order", "topic": "misc", "said_at": "2026-11-17T12:03:00Z"}),
        ),
        "request",
    );
    apply(
        "set_request_aside",
        "r18-set-aside",
        json!({"request": q4, "reason": "noted"}),
    );

    let path = format!(
        "{}:{}",
        ont.parent().unwrap().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["intent", "--store", store.to_str().unwrap()])
        .env("PATH", &path)
        .env_remove("AP_DOOR_SERVICE")
        .env_remove("ONT_ROLE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"op":"show","intent":"widget-report"}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        out.status.code(),
        Some(0),
        "ap intent show failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let want = concat!(
        r#"{"amended_at":"2026-11-17T12:10:00Z","confirmed":"no","criteria":[],"first_user":"Lead","intent":"widget-report","origin":{"namespace":{"account":"root","instance":"vps://palantirkc"},"native_key":"act-rq-e850457a3ba9eaac193bce53ca550e79","object_type":"request"},"outcome":"Widget report works","requests":[{"kind":"order","request":"act-rq-e850457a3ba9eaac193bce53ca550e79","said_at":"2026-11-17T12:00:00Z","topic":"widget","words_verified":true}],"status":"draft"}"#,
        "\n"
    );
    assert_eq!(out.stdout, want.as_bytes());
}

// spec: specs/ap/intent.md#R18
#[test]
fn r18_show_falls_back_to_filter_free_searches_on_pre_1155_engine() {
    struct Pre1155 {
        inner: F,
        knows_read: bool,
        unqualified_criterion: bool,
    }
    impl Pre1155 {
        fn has_missing_request_field(&self, field: &str) -> bool {
            self.inner.objects.values().any(|o| {
                o["object_type"] == "request" && o.get(field) == Some(&json!({"kind": "missing"}))
            })
        }
        fn apply_pre_1155(&self, req: &Value, mut parsed: Value) -> Value {
            let kind = req["object_type"].as_str().unwrap_or_default();
            if self.unqualified_criterion && kind == "criterion" {
                parsed["result"]["basis"]["qualified"] = json!(false);
                return parsed;
            }
            if kind == "request"
                && let Some(all) = req["where"]["all"].as_array()
            {
                let filters_opt_ref = all.iter().any(|c| {
                    let p = c["eq"][0].as_str().or(c["in"][0].as_str());
                    matches!(p, Some(f @ ("intent" | "subject")) if self.has_missing_request_field(f))
                });
                if filters_opt_ref {
                    parsed["result"]["basis"]["qualified"] = json!(false);
                }
            }
            parsed
        }
    }
    impl System for Pre1155 {
        fn call(&mut self, p: &str, a: &[String], i: &Value, ms: u64) -> Answer {
            if a.first().map(String::as_str) == Some("read") {
                if !self.knows_read {
                    self.inner.calls.push((a.to_vec(), i.clone()));
                    return refused(json!({"code": "invalid_argument", "field": "command"}));
                }
                let ans = self.inner.call(p, a, i, ms).unwrap();
                let mut v: Value = serde_json::from_slice(&ans.bytes).unwrap();
                let reads = i["reads"].as_array().unwrap();
                for (req, slot) in reads.iter().zip(v["answers"].as_array_mut().unwrap()) {
                    if req["op"] == "search" && slot["exit"] == 0 {
                        let patched = self.apply_pre_1155(&req["request"], slot["answer"].take());
                        slot["answer"] = patched;
                    }
                }
                return reply(ans.success, v);
            }
            let ans = self.inner.call(p, a, i, ms)?;
            if a.first().map(String::as_str) == Some("search") && ans.success {
                let v: Value = serde_json::from_slice(&ans.bytes).unwrap();
                return reply(true, self.apply_pre_1155(i, v));
            }
            Ok(ans)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d);
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }

    let make = || {
        let mut f = led();
        f.route("q-yes", "widget-report");
        f.route("q-two", "other-one");
        f.route_subject("q-free", oid("intent", "widget-report"));
        f.route_subject("q-stop", oid("unit", "widget-report"));
        f.put(
            "q-aside",
            json!({"object_type": "request", "kind": "order", "said_at": "2026-11-17T12:01:00Z",
                "status": "current", "route": "unrouted", "topic": "aside", "words_verified": true}),
        );
        f.set_aside("q-aside", "remark");
        f.calls.clear();
        f
    };

    let want_bytes = concat!(
        r#"{"amended_at":"2026-11-17T12:00:00Z","confirmed":"no","criteria":["#,
        r#"{"baseline":null,"check":"count rows","checked_at":null,"criterion":"cr1","evidence":null,"state":"open","statement":"All listed."},"#,
        r#"{"baseline":"none","check":"make report","checked_at":null,"criterion":"cr2","evidence":null,"state":"open","statement":"First use: a reader has built it."}"#,
        r#"],"first_user":"An invented reader.","intent":"widget-report","lead_named_by":{"namespace":{"account":"root","instance":"vps://palantirkc"},"native_key":"q-name","object_type":"request"},"lead_session":"s-lead","origin":{"namespace":{"account":"root","instance":"vps://palantirkc"},"native_key":"q-start","object_type":"request"},"outcome":"Every widget is listed.","requests":["#,
        r#"{"kind":"order","request":"q-start","said_at":"2026-11-17T11:00:00Z","topic":"walk/one","words_verified":true},"#,
        r#"{"kind":"order","request":"q-name","said_at":"2026-11-17T11:40:00Z","topic":"walk/one","words_verified":true},"#,
        r#"{"kind":"order","request":"q-yes","said_at":"2026-11-17T12:00:05Z","topic":"walk/one","words_verified":true},"#,
        r#"{"kind":"order","request":"q-free","said_at":"2026-11-17T12:00:06Z","topic":"walk/one","words_verified":true}"#,
        r#"],"status":"draft"}"#
    )
    .as_bytes();

    // 1. Engine refuses `read` and lacks PR #1155: single calls use status/route only and match bytes.
    let mut no_read = Pre1155 {
        inner: make(),
        knows_read: false,
        unqualified_criterion: false,
    };
    let got_no_read = execute(
        &mut no_read,
        None,
        &json!({"op": "show", "intent": "widget-report"}),
    )
    .unwrap();
    assert_eq!(serde_json::to_vec(&got_no_read).unwrap(), want_bytes);
    assert_eq!(
        no_read
            .inner
            .calls
            .iter()
            .map(|c| c.0[0].as_str())
            .collect::<Vec<_>>(),
        ["read", "get", "search", "search", "search", "log"]
    );
    let single_req_searches: Vec<&Value> = no_read
        .inner
        .calls
        .iter()
        .filter(|c| c.0[0] == "search" && c.1["object_type"] == "request")
        .map(|c| &c.1)
        .collect();
    assert_eq!(
        single_req_searches[0]["where"],
        json!({"all": [{"eq": ["status", "current"]}, {"eq": ["route", "intent"]}]})
    );
    assert_eq!(
        single_req_searches[1]["where"],
        json!({"all": [{"eq": ["status", "current"]}, {"eq": ["route", "subject"]}]})
    );

    // 2. Engine knows `read` and lacks PR #1155: falls back once to single calls and matches bytes.
    let mut with_read = Pre1155 {
        inner: make(),
        knows_read: true,
        unqualified_criterion: false,
    };
    let got_with_read = execute(
        &mut with_read,
        None,
        &json!({"op": "show", "intent": "widget-report"}),
    )
    .unwrap();
    assert_eq!(serde_json::to_vec(&got_with_read).unwrap(), want_bytes);
    assert_eq!(
        with_read
            .inner
            .calls
            .iter()
            .map(|c| c.0[0].as_str())
            .collect::<Vec<_>>(),
        ["read", "get", "search", "search", "search", "log"]
    );

    // 3. Unqualified `criterion` search inside `read` stays refused with no fallback.
    let mut bad_crit = Pre1155 {
        inner: make(),
        knows_read: true,
        unqualified_criterion: true,
    };
    let err = execute(
        &mut bad_crit,
        None,
        &json!({"op": "show", "intent": "widget-report"}),
    )
    .unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.field.as_str()),
        ("store_answer_unqualified", "criteria")
    );
    assert_eq!(bad_crit.inner.names(), ["read"]);
}
