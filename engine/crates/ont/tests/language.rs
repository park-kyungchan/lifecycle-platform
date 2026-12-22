//! Language contracts through the command dispatcher and MCP action tools.
//! All objects, schemas and stores are synthetic and disposable.
#![allow(clippy::unwrap_used)]
use ont_core::schema::Schema;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const NOW: u64 = 1_794_441_600; // 2026-11-12T00:00:00Z
const BASE: &[u8] = include_bytes!("fixtures/action-work.json");
fn schema() -> Value {
    let mut s: Value = serde_json::from_slice(BASE).unwrap();
    s["object_types"]["note"]["properties"]["title"]["description"] = json!("The note's title.");
    s["object_types"]["note"]["properties"]["applied_at"] = json!({"type":"string"});
    s["action_types"]["copy_note"] = json!({
        "parameters": {
            "source":{"type":{"ref":"note"},"required":true,"description":"The note to copy."},
            "label":{"type":"string","required":false,"description":"An optional label."}
        },
        "rules":[{"create_object":"note","set":{"title":"$source.title","task":"$source.task","label":"$label","applied_at":"$now"}}]
    });
    s["action_types"]["edit_note"] = json!({
        "parameters":{"note":{"type":{"ref":"note"},"required":true},"title":{"type":"string","required":false},"label":{"type":"string","required":false}},
        "rules":[{"modify_object":"note","set":{"title":"$title","label":"$label"}}]
    });
    s["action_types"]["require_label"] = s["action_types"]["copy_note"].clone();
    s["action_types"]["require_label"]["submission_criteria"] =
        json!([{"code":"label_absent","message":"Supply label.","all":[{"exists":"$label"}]}]);
    s["action_types"]["check_title"] = s["action_types"]["copy_note"].clone();
    s["action_types"]["check_title"]["parameters"]["expected_title"] =
        json!({"type":"string","required":true});
    s["action_types"]["check_title"]["submission_criteria"] = json!([{"code":"title_changed","message":"Title differs.","all":[{"eq":["$expected_title","$source.title"]}]}]);
    s["grants"][0]["actions"].as_array_mut().unwrap().extend([
        json!("copy_note"),
        json!("edit_note"),
        json!("require_label"),
        json!("check_title"),
    ]);
    s
}
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!(
            "ont-language-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(p.join("sql")).unwrap();
        Self(p)
    }
    fn store(&self) -> PathBuf {
        self.0.join("sql")
    }
    fn db(&self) -> PathBuf {
        self.store().join("work.sqlite")
    }
    /// Snapshot of applied action_log seqs and all head rows (type, key, fields).
    fn state(&self) -> (Vec<i64>, Vec<(String, String, String)>) {
        let conn = ont_sql::rusqlite::Connection::open(self.db()).unwrap();
        let mut s1 = conn
            .prepare("SELECT seq FROM action_log WHERE outcome='applied' ORDER BY seq")
            .unwrap();
        let applied: Vec<i64> = s1
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let mut s2 = conn
            .prepare("SELECT type, key, fields FROM heads ORDER BY type, key")
            .unwrap();
        let heads: Vec<(String, String, String)> = s2
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        (applied, heads)
    }
    fn head_obs(
        &self,
        id: &ont_core::Id,
    ) -> Option<(bool, ont_core::Scope, ont_core::Observation)> {
        let store = ont_sql::Store::open(&self.store()).unwrap();
        let snap = store.snapshot("work").unwrap();
        let head = snap.head(&id.object_type, &id.native_key).unwrap()?;
        let row = snap.head_row(&head).unwrap();
        let retracted = matches!(row.change, ont_core::Change::Retraction);
        let obs = ont_core::Observation {
            revision: row.revision,
            source_revision: row.source_revision,
            observed_at: row.observed_at,
            fresh_until: row.fresh_until,
            change: row.change,
            supersedes: row.supersedes,
            coverage: row.coverage,
            fields: head.fields,
            lineage: row.lineage,
        };
        Some((retracted, head.scope, obs))
    }
    fn cli(&self, cmd: &[&str], input: Value, now: u64) -> Value {
        serde_json::from_str(self.cli_line(cmd, input, now).trim()).unwrap()
    }
    fn cli_line(&self, cmd: &[&str], input: Value, now: u64) -> String {
        let mut args = vec![
            "--store".into(),
            self.store().display().to_string(),
            "--now".into(),
            now.to_string(),
        ];
        if cmd.first() == Some(&"action") {
            args.extend(["--client".into(), "language".into()]);
        }
        args.extend(cmd.iter().map(|s| s.to_string()));
        let out = ont::run(&args, input.to_string().as_bytes(), 0, 0);
        assert!(out.stderr.is_empty(), "{}", out.stderr);
        out.stdout
    }
    fn install(&self, s: Value) {
        let p = self.0.join("schema.json");
        std::fs::write(&p, s.to_string()).unwrap();
        assert_eq!(
            self.cli(&["schema", "install", p.to_str().unwrap()], json!({}), NOW)["status"],
            "ok"
        );
    }
    fn call(&self, mcp: bool, op: &str, input: Value, now: u64) -> Value {
        if !mcp {
            if op == "list" {
                return self.cli(&["action", op, "--full"], input, now);
            }
            return self.cli(&["action", op], input, now);
        }
        self.tool(&format!("ont_action_{op}"), input, now)
    }
    fn tool(&self, tool: &str, input: Value, now: u64) -> Value {
        let (text, is_error) = self.tool_line(tool, input, now);
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(is_error, body["status"] != "ok");
        body
    }
    fn tool_line(&self, tool: &str, input: Value, now: u64) -> (String, bool) {
        let mut server = ont::mcp::Server::new(
            ont::mcp::Config {
                store: self.store(),
                now: Some(now),
                client: "language".into(),
                read_only: false,
            },
            &ont::cli::execute,
        );
        let response = server.handle_line(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":input}}).to_string().as_bytes()).unwrap();
        assert!(response.get("error").is_none(), "{response}");
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.len() <= ont::mcp::MAX_RESPONSE);
        (
            text.to_string(),
            response["result"]["isError"].as_bool().unwrap(),
        )
    }
    fn action_line(&self, mcp: bool, op: &str, input: Value, now: u64) -> String {
        if mcp {
            self.tool_line(&format!("ont_action_{op}"), input, now).0
        } else {
            self.cli_line(&["action", op], input, now)
        }
    }
    fn refuses_schema(&self, schema: Value, code: &str, pointer: &str) {
        let p = self.0.join("refused-schema.json");
        std::fs::write(&p, schema.to_string()).unwrap();
        let answer = self.cli(&["schema", "check", p.to_str().unwrap()], json!({}), NOW);
        assert_eq!(answer["code"], "schema_violation", "{answer}");
        assert!(
            answer["violations"]
                .as_array()
                .unwrap()
                .contains(&json!({"code":code,"pointer":pointer})),
            "{answer}"
        );
    }
    fn seed(&self, mcp: bool) -> Value {
        let source = self.call(mcp,"apply",json!({"action_type":"record_note","parameters":{"title":"original","task":task()},"request_id":"seed"}),NOW);
        assert_eq!(source["status"], "ok", "{source}");
        source["result"]["edits"][0]["id"].clone()
    }
    fn fields(&self, id: &Value) -> Value {
        let out = self.cli(&["get"], json!({"id":id}), NOW);
        assert_eq!(out["status"], "ok", "{out}");
        out["result"]["objects"][0]["observations"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["fields"]
            .clone()
    }
    fn logs(&self) -> Vec<(i64, LogRow)> {
        let conn = ont_sql::rusqlite::Connection::open(self.db()).unwrap();
        let mut stmt = conn
            .prepare("SELECT seq, submitted_at, basis, edits FROM action_log WHERE outcome='applied' ORDER BY seq ASC")
            .unwrap();
        stmt.query_map([], |r| {
            let basis: String = r.get(2)?;
            let edits: String = r.get(3)?;
            Ok((
                r.get::<_, i64>(0)?,
                LogRow {
                    submitted_at: r.get::<_, u64>(1)?,
                    basis: serde_json::from_str(&basis).unwrap(),
                    edits: serde_json::from_str(&edits).unwrap(),
                },
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct LogRow {
    submitted_at: u64,
    basis: Value,
    edits: Value,
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn task() -> Value {
    json!({"object_type":"task","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"/synthetic/task"})
}

#[test]
fn reference_properties_now_optional_and_descriptions_cli_and_mcp() {
    // spec: specs/ont/action.md#R45
    // spec: specs/ont/action.md#R52
    // spec: specs/ont/action.md#R53
    // spec: specs/ont/action.md#R74
    for mcp in [false, true] {
        let t = Temp::new();
        t.install(schema());
        let source = t.seed(mcp);
        let request = json!({"action_type":"copy_note","parameters":{"source":source,"label":null},"request_id":"copy"});
        let preview = t.call(mcp, "validate", request.clone(), NOW - 1);
        assert_eq!(preview["result"]["valid"], true, "{preview}");
        assert_eq!(preview["result"]["application_time"], "set_at_application");
        assert_eq!(preview["result"]["basis"][0]["id"], source);
        assert_eq!(t.logs().len(), 1);
        let mut apply_request = request.clone();
        apply_request["expected"] = preview["result"]["basis"].clone();
        let applied = t.call(mcp, "apply", apply_request.clone(), NOW);
        assert_eq!(applied["result"]["outcome"], "applied", "{applied}");
        assert_eq!(applied["result"]["edits"], preview["result"]["edits"]);
        let id = applied["result"]["edits"][0]["id"].clone();
        let fields = t.fields(&id);
        assert_eq!(fields["title"]["value"], "original");
        assert_eq!(fields["task"]["value"], task());
        assert!(fields.get("label").is_none());
        assert_eq!(fields["applied_at"]["value"], "2026-11-12T00:00:00Z");
        let before_state = t.state();
        let retry = t.call(mcp, "apply", apply_request, NOW + 100_000);
        assert_eq!(retry["result"]["outcome"], "already_applied", "{retry}");
        assert_eq!(retry["result"]["edits"], applied["result"]["edits"]);
        assert_eq!(t.fields(&id), fields);
        assert_eq!(t.state(), before_state);
        let logs = t.logs();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[1].1.submitted_at, NOW);
        assert_eq!(logs[1].1.basis, preview["result"]["basis"]);
        let list = t.call(mcp, "list", json!({}), NOW);
        let action = list["result"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == "copy_note")
            .unwrap();
        assert_eq!(action["parameters"][1]["description"], "The note to copy.");
        let described = t.cli(&["describe"], json!({"object_type":"note"}), NOW);
        let note = described["result"]["object_types"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["name"] == "note")
            .unwrap();
        let title = note["properties"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "title")
            .unwrap();
        assert_eq!(title["description"], "The note's title.");
    }
}

#[test]
fn rule_only_reference_basis_conflicts_and_criteria_operands_cli_and_mcp() {
    // spec: specs/ont/action.md#R47
    for mcp in [false, true] {
        let t = Temp::new();
        t.install(schema());
        let source = t.seed(mcp);
        let request =
            json!({"action_type":"copy_note","parameters":{"source":source},"request_id":"copy"});
        let preview = t.call(mcp, "validate", request.clone(), NOW);
        assert_eq!(preview["result"]["basis"].as_array().unwrap().len(), 1);
        let edited=t.call(mcp,"apply",json!({"action_type":"edit_note","parameters":{"note":source,"title":"changed"},"request_id":"edit"}),NOW);
        assert_eq!(edited["status"], "ok", "{edited}");
        let before = t.logs().len();
        let mut stale = request;
        stale["expected"] = preview["result"]["basis"].clone();
        let refused = t.call(mcp, "apply", stale, NOW);
        assert_eq!(refused["code"], "revision_conflict", "{refused}");
        assert_eq!(refused["id"], source);
        let checked = json!({"action_type":"check_title","parameters":{"source":source,"expected_title":"original"},"request_id":"criterion"});
        let refused = t.call(mcp, "apply", checked.clone(), NOW);
        assert_eq!(refused["code"], "submission_criteria", "{refused}");
        assert_eq!(t.logs().len(), before);
        let mut current = json!({"action_type":"copy_note","parameters":{"source":source},"request_id":"current"});
        current.as_object_mut().unwrap().remove("expected");
        let copied = t.call(mcp, "apply", current, NOW);
        assert_eq!(copied["status"], "ok", "{copied}");
        assert_eq!(
            t.fields(&copied["result"]["edits"][0]["id"])["title"]["value"],
            "changed"
        );
        let log = t.logs();
        assert_eq!(
            log.last().unwrap().1.basis[0]["revision"],
            edited["result"]["edits"][0]["revision"]
        );
        let mut good = checked;
        good["parameters"]["expected_title"] = json!("changed");
        assert_eq!(
            t.call(mcp, "validate", good.clone(), NOW)["result"]["valid"],
            true
        );
        assert_eq!(t.call(mcp, "apply", good, NOW)["status"], "ok");
    }
}

#[test]
fn optional_presence_create_and_modify_cli_and_mcp() {
    // spec: specs/ont/action.md#R67
    // spec: specs/ont/action.md#R64
    // spec: specs/ont/action.md#R65
    for mcp in [false, true] {
        let t = Temp::new();
        t.install(schema());
        let source = t.seed(mcp);
        for label in [None, Some(Value::Null)] {
            let mut params = json!({"source":source});
            if let Some(label) = label {
                params["label"] = label;
            }
            let request =
                json!({"action_type":"require_label","parameters":params,"request_id":"absent"});
            assert_eq!(
                t.call(mcp, "validate", request.clone(), NOW)["result"]["valid"],
                false
            );
            assert_eq!(
                t.call(mcp, "apply", request, NOW)["code"],
                "submission_criteria"
            );
        }
        let first=t.call(mcp,"apply",json!({"action_type":"require_label","parameters":{"source":source,"label":"kept"},"request_id":"present"}),NOW);
        assert_eq!(first["status"], "ok", "{first}");
        let id = first["result"]["edits"][0]["id"].clone();
        for (i, params) in [
            json!({"note":id}),
            json!({"note":id,"title":null,"label":null}),
        ]
        .into_iter()
        .enumerate()
        {
            let edit=t.call(mcp,"apply",json!({"action_type":"edit_note","parameters":params,"request_id":format!("skip-{i}")}),NOW);
            assert_eq!(edit["status"], "ok", "{edit}");
            let fields = t.fields(&id);
            assert_eq!(fields["title"]["value"], "original");
            assert_eq!(fields["label"]["value"], "kept");
        }
        let bad = t.call(
            mcp,
            "apply",
            json!({"action_type":"copy_note","parameters":{"source":null},"request_id":"bad"}),
            NOW,
        );
        assert_eq!(bad["code"], "invalid_parameter");
        // Omitted and null optional values are the same request content.
        let omitted =
            json!({"action_type":"copy_note","parameters":{"source":source},"request_id":"same"});
        assert_eq!(
            t.call(mcp, "apply", omitted.clone(), NOW)["result"]["outcome"],
            "applied"
        );
        let mut null = omitted;
        null["parameters"]["label"] = Value::Null;
        assert_eq!(
            t.call(mcp, "apply", null, NOW + 1)["result"]["outcome"],
            "already_applied"
        );
    }
}

#[test]
fn schema_refuses_unsupported_expressions_and_description_bytes() {
    // spec: specs/ont/action.md#R46
    // spec: specs/ont/action.md#R74
    let t = Temp::new();
    for (expression, code) in [
        ("$source.unknown", "unknown_property"),
        ("$source.task.directory", "unknown_property"),
        ("$label.title", "unknown_property"),
        ("$missing.title", "unknown_parameter"),
    ] {
        let mut s = schema();
        s["action_types"]["copy_note"]["rules"][0]["set"]["title"] = json!(expression);
        t.refuses_schema(s, code, "/action_types/copy_note/rules/0/set/title");
    }
    for expression in ["$source.title", "$now"] {
        let mut s = schema();
        s["action_types"]["copy_note"]["rules"][0]["set"]["task"] = json!(expression);
        t.refuses_schema(
            s,
            "invalid_rule",
            "/action_types/copy_note/rules/0/set/task",
        );
    }
    let mut s = schema();
    s["action_types"]["copy_note"]["parameters"]["now"] = json!({"type":"string"});
    t.refuses_schema(s, "invalid_name", "/action_types/copy_note/parameters/now");
    for target in [
        "/object_types/note/properties/title",
        "/action_types/copy_note/parameters/source",
    ] {
        for description in [json!("a".repeat(301)), json!("é".repeat(151)), json!(42)] {
            let mut s = schema();
            s.pointer_mut(target).unwrap()["description"] = description;
            t.refuses_schema(s, "invalid_schema", &format!("{target}/description"));
        }
    }
    let mut s = schema();
    s["object_types"]["note"]["properties"]["title"]["description"] = json!("é".repeat(150));
    let bytes = s.to_string();
    assert!(Schema::check_bytes(bytes.as_bytes(), &BTreeSet::new()).is_ok());
    let checked = Schema::check_bytes(BASE, &BTreeSet::new()).unwrap();
    assert_eq!(checked.pin().sha256, format!("{:x}", Sha256::digest(BASE)));
}

#[test]
fn descriptions_keep_mcp_response_and_tool_list_bounds() {
    let t = Temp::new();
    let mut s = schema();
    for i in 0..800 {
        s["action_types"]["copy_note"]["parameters"][format!("extra_{i}")] =
            json!({"type":"string","description":"x".repeat(300)});
    }
    t.install(s);
    let answer = t.call(true, "list", json!({}), NOW);
    assert_eq!(answer["code"], "response_too_large", "{answer}");
    // `ont_describe` answers within its own bound (read-sql.md R41): the
    // index, and the action that alone passes the bound in its index form
    // with its whole size (R42).
    // spec: specs/ont/read-sql.md#R42
    let described = t.tool("ont_describe", json!({}), NOW);
    assert_eq!(described["status"], "ok", "{described}");
    assert_eq!(described["result"]["form"], "index");
    let one = t.tool("ont_describe", json!({"action_type":"copy_note"}), NOW);
    assert_eq!(one["status"], "ok", "{one}");
    let entry = &one["result"]["action_types"][0];
    assert_eq!(entry["name"], "copy_note", "{one}");
    assert!(entry.get("parameters").is_none(), "{entry}");
    assert!(
        entry["whole_bytes"].as_u64().unwrap() > ont::describe::MAX_ANSWER_BYTES as u64,
        "{entry}"
    );
    assert_eq!(one["result"]["continuation"], Value::Null);
    assert!(one.to_string().len() < ont::describe::MAX_ANSWER_BYTES);
    assert!(ont::mcp::tools_list().to_string().len() <= 6600);
    assert!(t.logs().is_empty());
}

#[test]
fn referenced_rule_values_use_original_basis_across_atomic_rules() {
    // spec: specs/ont/action.md#R45
    // spec: specs/ont/action.md#R47
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = schema();
        s["action_types"]["copy_note"]["rules"]
            .as_array_mut()
            .unwrap()
            .insert(
                0,
                json!({"modify_object":"note","set":{"title":"rewritten"}}),
            );
        t.install(s);
        let source = t.seed(mcp);
        let copied = t.call(
            mcp,
            "apply",
            json!({"action_type":"copy_note","parameters":{"source":source},"request_id":"atomic"}),
            NOW,
        );
        assert_eq!(copied["status"], "ok", "{copied}");
        assert_eq!(t.fields(&source)["title"]["value"], "rewritten");
        let id = &copied["result"]["edits"][1]["id"];
        assert_eq!(t.fields(id)["title"]["value"], "original");
        assert_eq!(
            t.logs()[1].1.basis[0]["revision"],
            t.logs()[0].1.edits[0]["revision"]
        );
    }
}

fn put(t: &Temp, id: Value, keys: &[(&str, &str)], fields: Value, until: u64, retract: bool) {
    use ont_core::{Change, Coverage, Knowledge, Lineage, Observation, Scope};
    let id: ont_core::Id = serde_json::from_value(id).unwrap();
    let old = t.head_obs(&id);
    let supersedes = old.as_ref().map(|(_, _, o)| o.revision.clone());
    let change = if retract {
        Change::Retraction
    } else if old.is_some() {
        Change::Update
    } else {
        Change::Initial
    };
    let fields = fields
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), Knowledge::Value(v.clone())))
        .collect();
    let mut store = ont_sql::Store::open(&t.store()).unwrap();
    store
        .write("work", |w| {
            w.append(&ont_sql::Edit {
                object_type: id.object_type,
                key: id.native_key,
                scope: Scope::domain(
                    id.namespace.clone(),
                    "work",
                    keys.iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                )
                .unwrap(),
                observation: Observation {
                    revision: format!("synthetic-{until}-{retract}"),
                    source_revision: "synthetic".into(),
                    observed_at: NOW - 10,
                    fresh_until: until,
                    change,
                    supersedes,
                    coverage: Coverage::Complete,
                    fields,
                    lineage: Lineage {
                        artifact_sha256: "a".repeat(64),
                        pointer: "/0".into(),
                    },
                },
                ingested_at: NOW,
            })
            .map(|_| ())
        })
        .unwrap();
}

#[test]
fn reference_expressions_require_read_in_every_action_grant() {
    // spec: specs/ont/action.md#R48
    let t = Temp::new();
    let mut s = schema();
    s["grants"][0]["read"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "note");
    t.refuses_schema(
        s.clone(),
        "reference_read_forbidden",
        "/action_types/copy_note/rules/0/set/title",
    );
    t.refuses_schema(
        s,
        "reference_read_forbidden",
        "/action_types/check_title/submission_criteria/0/all/0/eq/1",
    );
    let mut s = schema();
    s["grants"]
        .as_array_mut()
        .unwrap()
        .push(json!({"principal":"another","read":[],"actions":["copy_note"]}));
    t.refuses_schema(
        s,
        "reference_read_forbidden",
        "/action_types/copy_note/rules/0/set/title",
    );
}

#[test]
fn reference_read_scope_and_unavailable_sources_refuse_identically() {
    // spec: specs/ont/action.md#R49
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = schema();
        s["scope_keys"] = json!(["tenant"]);
        s["grants"][0]["scope"] = json!({"tenant":"allowed"});
        s["object_types"]["task"]["owner"] = json!("ontology");
        s["object_types"]["task"]["primary_key"] = json!({"from":"$action_id"});
        for prop in s["object_types"]["task"]["properties"]
            .as_object_mut()
            .unwrap()
            .values_mut()
        {
            prop.as_object_mut().unwrap().remove("from");
        }
        t.install(s);
        for (key, tenant) in [("outside", "blocked"), ("inside", "allowed")] {
            let id = json!({"object_type":"note","namespace":task()["namespace"],"native_key":key});
            put(
                &t,
                id.clone(),
                &[("tenant", tenant)],
                json!({"title":"source","task":task()}),
                ont::action::FRESH_UNTIL_MAX,
                false,
            );
            let req =
                json!({"action_type":"copy_note","parameters":{"source":id},"request_id":key});
            if tenant == "blocked" {
                assert_eq!(
                    t.cli(&["get"], json!({"id":id}), NOW)["code"],
                    "unavailable"
                );
                for op in ["validate", "apply"] {
                    let mut with_expected = req.clone();
                    with_expected["expected"] = json!([{"id":id,"revision":"untrusted-revision"}]);
                    let expected_refusal = t.call(mcp, op, with_expected, NOW);
                    assert_eq!(
                        expected_refusal["code"], "rule_reference_unavailable",
                        "{expected_refusal}"
                    );
                    let refused = t.call(mcp, op, req.clone(), NOW);
                    assert_eq!(refused["code"], "rule_reference_unavailable");
                    for field in ["id", "parameter", "property", "message", "basis"] {
                        assert!(refused.get(field).is_none(), "{refused}");
                    }
                }
                let criterion=t.call(mcp,"apply",json!({"action_type":"check_title","parameters":{"source":id,"expected_title":"source"},"request_id":"hidden-criterion"}),NOW);
                assert_eq!(
                    criterion["code"], "rule_reference_unavailable",
                    "{criterion}"
                );
                assert!(t.logs().is_empty());
            } else {
                let applied = t.call(mcp, "apply", req, NOW);
                assert_eq!(applied["status"], "ok", "{applied}");
                assert_eq!(
                    t.fields(&applied["result"]["edits"][0]["id"])["title"]["value"],
                    "source"
                );
            }
        }
    }
}

#[test]
fn stale_source_rule_and_criterion_fail_preconditions_cli_and_mcp() {
    // spec: specs/ont/action.md#R51
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = schema();
        s["action_types"]["copy_task"] = json!({"parameters":{"source":{"type":{"ref":"task"},"required":true}},"rules":[{"create_object":"tag","set":{"label":"$source.directory"}}]});
        s["action_types"]["check_task"] = json!({"parameters":{"source":{"type":{"ref":"task"},"required":true}},"submission_criteria":[{"code":"directory_changed","message":"Directory differs.","all":[{"eq":["$source.directory","/synthetic/task"]}]}]});
        s["grants"][0]["actions"]
            .as_array_mut()
            .unwrap()
            .extend([json!("copy_task"), json!("check_task")]);
        t.install(s);
        put(
            &t,
            task(),
            &[],
            json!({"directory":"/synthetic/task","state_sha256":"abc","checkpoint_line":"synthetic"}),
            NOW,
            false,
        );
        let boundary = json!({"action_type":"copy_task","parameters":{"source":task()},"request_id":"boundary"});
        assert_eq!(t.call(mcp, "apply", boundary, NOW)["status"], "ok");
        let before = t.logs().len();
        for action in ["copy_task", "check_task"] {
            let req = json!({"action_type":action,"parameters":{"source":task()},"request_id":format!("stale-{action}")});
            let validation = t.call(mcp, "validate", req.clone(), NOW + 1);
            assert_eq!(validation["status"], "ok", "{validation}");
            assert_eq!(validation["result"]["valid"], false);
            assert_eq!(
                validation["result"]["preconditions"],
                json!([{"code":"rule_value_stale","passed":false}])
            );
            assert_eq!(validation["result"]["edits"], json!([]));
            assert_eq!(
                t.call(mcp, "apply", req, NOW + 1)["code"],
                "rule_value_stale"
            );
        }
        assert_eq!(t.logs().len(), before);
        let source = t.seed(mcp);
        let ontology=t.call(mcp,"apply",json!({"action_type":"copy_note","parameters":{"source":source},"request_id":"ontology"}),NOW+86400);
        assert_eq!(ontology["status"], "ok", "{ontology}");
    }
}

#[test]
fn missing_and_retracted_rule_references_have_distinct_refusal() {
    for mcp in [false, true] {
        let t = Temp::new();
        t.install(schema());
        let source = t.seed(mcp);
        let mut absent = source.clone();
        absent["native_key"] = json!("missing");
        for (i, id) in [absent, source.clone()].into_iter().enumerate() {
            if i == 1 {
                let deleted=t.call(mcp,"apply",json!({"action_type":"delete_note","parameters":{"note":source},"request_id":"delete"}),NOW);
                assert_eq!(deleted["status"], "ok");
            }
            let before = t.logs().len();
            for action in ["copy_note", "check_title"] {
                let mut params = json!({"source":id});
                if action == "check_title" {
                    params["expected_title"] = json!("original");
                }
                let req = json!({"action_type":action,"parameters":params,"request_id":format!("unavailable-{i}-{action}")});
                for op in ["validate", "apply"] {
                    let mut with_expected = req.clone();
                    with_expected["expected"] =
                        json!([{"id":id,"revision":"before-disappearance"}]);
                    assert_eq!(
                        t.call(mcp, op, with_expected, NOW)["code"],
                        "rule_reference_unavailable"
                    );
                    assert_eq!(
                        t.call(mcp, op, req.clone(), NOW)["code"],
                        "rule_reference_unavailable"
                    );
                }
            }
            assert_eq!(t.logs().len(), before);
        }
    }
}

#[test]
fn absent_rule_inputs_do_not_change_object_revision_or_conflict() {
    // spec: specs/ont/action.md#R65
    // spec: specs/ont/action.md#R66
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = schema();
        s["action_types"]["optional_link"] = json!({"parameters":{"note":{"type":{"ref":"note"},"required":true},"task":{"type":{"ref":"task"}}},"rules":[{"set_reference":{"object_type":"note","property":"task","value":"$task"}}]});
        s["object_types"]["tag"]["properties"]["label"]["required"] = json!(false);
        s["action_types"]["optional_create"] = json!({"parameters":{"label":{"type":"string"}},"rules":[{"create_object":"tag","set":{"label":"$label"}}]});
        s["grants"][0]["actions"]
            .as_array_mut()
            .unwrap()
            .extend([json!("optional_link"), json!("optional_create")]);
        t.install(s);
        let source = t.seed(mcp);
        let original = t.cli(&["get"], json!({"id":source}), NOW);
        let revision = original["result"]["objects"][0]["head"].clone();
        for action in ["edit_note", "optional_link", "optional_create"] {
            let params = if action == "optional_create" {
                json!({})
            } else {
                json!({"note":source})
            };
            let req = json!({"action_type":action,"parameters":params,"request_id":format!("no-input-{action}")});
            let preview = t.call(mcp, "validate", req.clone(), NOW);
            assert_eq!(preview["result"]["edits"], json!([]), "{preview}");
            let applied = t.call(mcp, "apply", req.clone(), NOW);
            assert_eq!(applied["result"]["outcome"], "applied", "{applied}");
            assert_eq!(applied["result"]["edits"], json!([]));
            assert_eq!(t.logs().last().unwrap().1.edits, json!([]));
            let retry = t.call(mcp, "apply", req.clone(), NOW + 1);
            assert_eq!(retry["result"]["outcome"], "already_applied");
            assert_eq!(retry["result"]["edits"], json!([]));
            let before = t.logs().len();
            let mut changed = req;
            let parameter = match action {
                "edit_note" => "title",
                "optional_link" => "task",
                _ => "label",
            };
            changed["parameters"][parameter] = if action == "optional_link" {
                task()
            } else {
                json!("supplied later")
            };
            let reused = t.call(mcp, "apply", changed, NOW + 1);
            assert_eq!(reused["code"], "request_id_reused", "{reused}");
            assert_eq!(t.logs().len(), before);

            assert_eq!(t.cli(&["get"], json!({"id":source}), NOW), original);
        }
        let conn = ont_sql::rusqlite::Connection::open(t.db()).unwrap();
        let tag_count: i64 = conn
            .query_row("SELECT count(*) FROM heads WHERE type='tag'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(tag_count, 0);
        let other=t.call(mcp,"apply",json!({"action_type":"edit_note","parameters":{"note":source,"title":"another caller"},"expected":[{"id":source,"revision":revision}],"request_id":"other-caller","agent":"another"}),NOW);
        assert_eq!(other["status"], "ok", "{other}");
    }
}

#[test]
fn optional_required_create_and_incompatible_now_patterns_refuse_schema() {
    // spec: specs/ont/action.md#R56
    // spec: specs/ont/action.md#R66
    let t = Temp::new();
    for mode in ["create_object", "create_or_modify_object"] {
        let mut s = schema();
        s["action_types"]["create_tag"]["parameters"]["label"]["required"] = json!(false);
        s["action_types"]["create_tag"]["rules"][0] = json!({mode:"tag","set":{"label":"$label"}});
        t.refuses_schema(
            s,
            "invalid_rule",
            "/action_types/create_tag/rules/0/set/label",
        );
    }
    let mut s = schema();
    s["action_types"]["copy_note"]["parameters"]["source"]["required"] = json!(false);
    t.refuses_schema(
        s,
        "invalid_rule",
        "/action_types/copy_note/rules/0/set/title",
    );
    let mut s = schema();
    s["value_types"]["day_only"] = json!({"base":"string","pattern":"[0-9]{4}-[0-9]{2}-[0-9]{2}"});
    s["object_types"]["note"]["properties"]["applied_at"]["type"] =
        json!({"value_type":"day_only"});
    t.refuses_schema(
        s.clone(),
        "invalid_rule",
        "/action_types/copy_note/rules/0/set/applied_at",
    );
    s["value_types"]["day_only"]["pattern"] =
        json!("[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z");
    t.install(s);
    let source = t.seed(false);
    assert_eq!(t.call(false,"apply",json!({"action_type":"copy_note","parameters":{"source":source},"request_id":"full-time"}),NOW)["status"],"ok");
}

#[test]
fn exists_optional_reference_empty_string_and_reference_array_presence() {
    // spec: specs/ont/action.md#R78
    // spec: specs/ont/action.md#R68
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = schema();
        for (name, param) in [
            ("has_reference", json!({"type":{"ref":"note"}})),
            ("has_array", json!({"type":{"array":{"ref":"note"}}})),
        ] {
            s["action_types"][name] = json!({"parameters":{"value":param},"submission_criteria":[{"code":"absent","message":"Supply value.","all":[{"exists":"$value"}]}]});
            s["grants"][0]["actions"]
                .as_array_mut()
                .unwrap()
                .push(json!(name));
        }
        t.install(s);
        let source = t.seed(mcp);
        for value in [None, Some(Value::Null)] {
            let mut parameters = json!({});
            if let Some(value) = value {
                parameters["value"] = value;
            }
            let req = json!({"action_type":"has_reference","parameters":parameters,"request_id":"absent-reference"});
            assert_eq!(
                t.call(mcp, "validate", req.clone(), NOW)["result"]["valid"],
                false
            );
            assert_eq!(
                t.call(mcp, "apply", req, NOW)["code"],
                "submission_criteria"
            );
        }
        let present = t.call(
            mcp,
            "validate",
            json!({"action_type":"has_reference","parameters":{"value":source}}),
            NOW,
        );
        assert_eq!(present["result"]["valid"], true);
        let empty=t.call(mcp,"apply",json!({"action_type":"require_label","parameters":{"source":source,"label":""},"request_id":"empty-is-present"}),NOW);
        assert_eq!(empty["status"], "ok", "{empty}");
        assert_eq!(
            t.fields(&empty["result"]["edits"][0]["id"])["label"]["value"],
            ""
        );
        for value in [
            json!([]),
            json!([{"object_type":"note","namespace":task()["namespace"],"native_key":"not-live"}]),
        ] {
            assert_eq!(
                t.call(
                    mcp,
                    "validate",
                    json!({"action_type":"has_array","parameters":{"value":value}}),
                    NOW
                )["result"]["valid"],
                true
            );
        }
    }
}

#[test]
fn unavailable_references_are_byte_identical_before_other_refusals() {
    // spec: specs/ont/action.md#R49
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = schema();
        s["scope_keys"] = json!(["tenant"]);
        s["grants"][0]["scope"] = json!({"tenant":"allowed"});
        s["object_types"]["task"]["owner"] = json!("ontology");
        s["object_types"]["task"]["primary_key"] = json!({"from":"$action_id"});
        for prop in s["object_types"]["task"]["properties"]
            .as_object_mut()
            .unwrap()
            .values_mut()
        {
            prop.as_object_mut().unwrap().remove("from");
        }
        s["action_types"]["copy_pair"] = json!({
            "parameters":{"first":{"type":{"ref":"note"},"required":true},"second":{"type":{"ref":"note"},"required":true}},
            "submission_criteria":[{"code":"second_title","message":"Second title differs.","all":[{"eq":["$second.title","source"]}]}],
            "rules":[{"create_object":"tag","set":{"label":"$first.title"}}]
        });
        s["grants"][0]["actions"]
            .as_array_mut()
            .unwrap()
            .push(json!("copy_pair"));
        t.install(s);
        let id =
            |key| json!({"object_type":"note","namespace":task()["namespace"],"native_key":key});
        let fields = json!({"title":"source","task":task()});
        put(
            &t,
            id("hidden"),
            &[("tenant", "blocked")],
            fields.clone(),
            NOW - 1,
            false,
        );
        put(
            &t,
            id("retracted"),
            &[("tenant", "allowed")],
            fields.clone(),
            NOW - 1,
            false,
        );
        put(
            &t,
            id("retracted"),
            &[("tenant", "allowed")],
            json!({}),
            NOW - 1,
            true,
        );
        put(
            &t,
            id("stale"),
            &[("tenant", "allowed")],
            fields,
            NOW - 1,
            false,
        );
        for op in ["validate", "apply"] {
            let mut baseline = None;
            for key in ["missing", "hidden", "retracted"] {
                for action in ["copy_note", "check_title"] {
                    for expected in [false, true] {
                        let mut parameters = json!({"source":id(key)});
                        if action == "check_title" {
                            parameters["expected_title"] = json!("source");
                        }
                        let mut req = json!({"action_type":action,"parameters":parameters,"request_id":format!("{action}-{key}-{expected}")});
                        if expected {
                            req["expected"] = json!([{"id":id(key),"revision":"untrusted"}]);
                        }
                        let line = t.action_line(mcp, op, req, NOW);
                        let body: Value = serde_json::from_str(&line).unwrap();
                        assert_eq!(body["code"], "rule_reference_unavailable", "{line}");
                        for field in [
                            "message",
                            "id",
                            "parameter",
                            "property",
                            "basis",
                            "criteria",
                        ] {
                            assert!(body.get(field).is_none(), "{body}");
                        }
                        if let Some(ref baseline) = baseline {
                            assert_eq!(&line, baseline);
                        } else {
                            baseline = Some(line);
                        }
                    }
                }
                // Availability wins even when another reference is stale, in
                // either expression order, and expected would also conflict.
                for (first, second) in [(id("stale"), id(key)), (id(key), id("stale"))] {
                    let req = json!({"action_type":"copy_pair","parameters":{"first":first,"second":second},"expected":[{"id":id("stale"),"revision":"untrusted"}],"request_id":format!("pair-{key}")});
                    assert_eq!(
                        t.action_line(mcp, op, req, NOW),
                        *baseline.as_ref().unwrap()
                    );
                }
            }
        }
        assert!(t.logs().is_empty());
    }
}

#[test]
fn skipped_modify_and_reference_rules_still_require_live_targets() {
    // spec: specs/ont/action.md#R88
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = schema();
        s["action_types"]["optional_link"] = json!({"parameters":{"note":{"type":{"ref":"note"},"required":true},"task":{"type":{"ref":"task"}}},"rules":[{"set_reference":{"object_type":"note","property":"task","value":"$task"}}]});
        s["grants"][0]["actions"]
            .as_array_mut()
            .unwrap()
            .push(json!("optional_link"));
        t.install(s);
        let source = t.seed(mcp);
        assert_eq!(t.call(mcp,"apply",json!({"action_type":"delete_note","parameters":{"note":source},"request_id":"delete-target"}),NOW)["status"],"ok");
        let mut missing = source.clone();
        missing["native_key"] = json!("missing-target");
        let before = t.logs().len();
        for target in [missing, source] {
            for action in ["edit_note", "optional_link"] {
                for op in ["validate", "apply"] {
                    let mut supplied = json!({"note":target});
                    let field = if action == "edit_note" {
                        "title"
                    } else {
                        "task"
                    };
                    supplied[field] = if action == "edit_note" {
                        json!("changed")
                    } else {
                        task()
                    };
                    let baseline = t.call(
                        mcp,
                        op,
                        json!({"action_type":action,"parameters":supplied,"request_id":"supplied"}),
                        NOW,
                    );
                    assert_eq!(baseline["code"], "rule_reference_unavailable", "{baseline}");
                    for mut absent in [json!({"note":target}), json!({"note":target,field:null})] {
                        // Both omission and null skip the value, after target resolution.
                        absent["note"] = target.clone();
                        let answer = t.call(
                            mcp,
                            op,
                            json!({"action_type":action,"parameters":absent,"request_id":"absent"}),
                            NOW,
                        );
                        assert_eq!(answer, baseline);
                    }
                }
            }
        }
        assert_eq!(t.logs().len(), before);
    }
}

#[test]
fn stale_validation_preserves_independent_criteria_and_basis() {
    // spec: specs/ont/action.md#R51
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = schema();
        s["action_types"]["stale_preview"] = json!({
            "parameters":{"source":{"type":{"ref":"task"},"required":true},"label":{"type":"string","required":true}},
            "submission_criteria":[
                {"code":"before","message":"Source absent.","all":[{"exists":"$source"}]},
                {"code":"stale_value","message":"Directory differs.","all":[{"eq":["$source.directory","/synthetic/task"]}]},
                {"code":"after","message":"Label differs.","all":[{"eq":["$label","wanted"]}]},
                {"code":"last","message":"Label absent.","all":[{"exists":"$label"}]}
            ],
            "rules":[{"create_object":"tag","set":{"label":"$source.directory"}}]
        });
        s["grants"][0]["actions"]
            .as_array_mut()
            .unwrap()
            .push(json!("stale_preview"));
        t.install(s);
        put(
            &t,
            task(),
            &[],
            json!({"directory":"/synthetic/task","state_sha256":"abc","checkpoint_line":"synthetic"}),
            NOW,
            false,
        );
        let req = json!({"action_type":"stale_preview","parameters":{"source":task(),"label":"other"},"request_id":"stale-preview"});
        let validation = t.call(mcp, "validate", req.clone(), NOW + 1);
        assert_eq!(validation["status"], "ok", "{validation}");
        let result = &validation["result"];
        assert_eq!(result["valid"], false);
        assert_eq!(result["edits"], json!([]));
        assert_eq!(
            result["preconditions"],
            json!([{"code":"rule_value_stale","passed":false}])
        );
        assert_eq!(
            result["basis"],
            json!([{"id":task(),"revision":format!("synthetic-{NOW}-false")} ])
        );
        assert_eq!(
            result["criteria"],
            json!([
                {"code":"before","message":"Source absent.","passed":true},
                {"code":"stale_value","message":"Directory differs.","passed":false,"precondition":"rule_value_stale"},
                {"code":"after","message":"Label differs.","passed":false},
                {"code":"last","message":"Label absent.","passed":true}
            ])
        );
        assert_eq!(
            t.call(mcp, "apply", req, NOW + 1)["code"],
            "rule_value_stale"
        );
        assert!(t.logs().is_empty());
    }
}

fn clock_schema() -> Value {
    let mut s = schema();
    // This pattern is intentionally tighter than a $now rule destination:
    // a comparison only needs a string, not the intersection of two patterns.
    s["value_types"]["observation_time"] = json!({"base":"string","pattern":"[0-9]{4}-(0[1-9]|1[0-2])-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z"});
    for (name, op) in [("record_time", "le"), ("once", "eq")] {
        s["action_types"][name] = json!({
            "parameters":{"observed_at":{"type":{"value_type":"observation_time"},"required":true}},
            "submission_criteria":[{"code":"future_observation","message":"Observation exceeds application time.","all":[{op:["$observed_at","$now"]}]}],
            "rules":[{"create_object":"tag","set":{"label":"$now"}}]
        });
        s["grants"][0]["actions"]
            .as_array_mut()
            .unwrap()
            .push(json!(name));
    }
    s
}

#[test]
fn now_criterion_boundary_and_retry_cli_and_mcp() {
    // spec: specs/ont/action.md#R53
    // spec: specs/ont/action.md#R57
    // spec: specs/ont/action.md#R60
    for mcp in [false, true] {
        for reversed in [false, true] {
            let t = Temp::new();
            let mut s = clock_schema();
            if reversed {
                s["action_types"]["record_time"]["submission_criteria"][0]["all"][0] =
                    json!({"ge":["$now","$observed_at"]});
                s["action_types"]["once"]["submission_criteria"][0]["all"][0] =
                    json!({"eq":["$now","$observed_at"]});
            }
            t.install(s);
            let before_state = t.state();
            let future = json!({"action_type":"record_time","parameters":{"observed_at":"2026-11-12T00:00:01Z"},"request_id":"future"});
            let preview = t.call(mcp, "validate", future.clone(), NOW);
            assert_eq!(preview["result"]["valid"], false, "{preview}");
            assert_eq!(preview["result"]["application_time"], "set_at_application");
            assert_eq!(
                preview["result"]["criteria"][0]["code"],
                "future_observation"
            );
            assert_eq!(preview["result"]["criteria"][0]["passed"], false);
            let refused = t.call(mcp, "apply", future.clone(), NOW);
            assert_eq!(refused["code"], "submission_criteria", "{refused}");
            assert_eq!(refused["failed"], json!(["future_observation"]));
            assert_eq!(t.state(), before_state);
            assert!(t.logs().is_empty());
            // Validation did not fix the clock: the same future input now passes.
            assert_eq!(
                t.call(mcp, "validate", future, NOW + 1)["result"]["valid"],
                true
            );
            for action in ["record_time", "once"] {
                let req = json!({"action_type":action,"parameters":{"observed_at":"2026-11-12T00:00:00Z"},"request_id":action});
                assert_eq!(
                    t.call(mcp, "validate", req.clone(), NOW)["result"]["valid"],
                    true
                );
                let applied = t.call(mcp, "apply", req.clone(), NOW);
                assert_eq!(applied["result"]["outcome"], "applied", "{applied}");
                let id = &applied["result"]["edits"][0]["id"];
                assert_eq!(t.fields(id)["label"]["value"], "2026-11-12T00:00:00Z");
                let before_state = t.state();
                let retry = t.call(mcp, "apply", req.clone(), NOW + 1);
                assert_eq!(retry["result"]["outcome"], "already_applied", "{retry}");
                assert_eq!(retry["result"]["edits"], applied["result"]["edits"]);
                assert_eq!(t.state(), before_state);
                if action == "once" {
                    assert_eq!(
                        t.call(mcp, "validate", req.clone(), NOW + 1)["result"]["valid"],
                        false
                    );
                    // Even a clock outside the representable UTC range is never
                    // evaluated on retry of the applied request.
                    assert_eq!(
                        t.call(mcp, "apply", req, 253_402_300_800)["result"]["outcome"],
                        "already_applied"
                    );
                }
            }
            assert_eq!(t.logs().len(), 2);
        }
    }
}

#[test]
fn now_all_comparisons_explicit_properties_and_literals_cli_and_mcp() {
    // spec: specs/ont/action.md#R57
    let equal = "2026-11-12T00:00:00Z";
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = clock_schema();
        s["object_types"]["note"]["properties"]["title"]["type"] =
            json!({"value_type":"observation_time"});
        for op in ["eq", "ne", "lt", "le", "gt", "ge"] {
            let mut criteria = Vec::new();
            for (i, operand) in [json!("$value"), json!("$source.title"), json!(equal)]
                .into_iter()
                .enumerate()
            {
                for reversed in [false, true] {
                    let pair = if reversed {
                        json!(["$now", operand])
                    } else {
                        json!([operand, "$now"])
                    };
                    criteria.push(json!({"code":format!("clock_{i}_{reversed}"),"message":"Clock comparison failed.","all":[{op:pair}]}));
                }
            }
            let name = format!("clock_{op}");
            // No rule uses $now here: application_time must reflect criteria.
            s["action_types"][&name] = json!({
                "parameters":{"source":{"type":{"ref":"note"},"required":true},"value":{"type":"string","required":true}},
                "submission_criteria":criteria,"rules":[]
            });
            s["grants"][0]["actions"]
                .as_array_mut()
                .unwrap()
                .push(json!(name));
        }
        t.install(s);
        let source = t.call(mcp,"apply",json!({"action_type":"record_note","parameters":{"title":equal,"task":task()},"request_id":"seed"}),NOW)["result"]["edits"][0]["id"].clone();
        assert!(!source.is_null());
        for op in ["eq", "ne", "lt", "le", "gt", "ge"] {
            // Exercise true and false for all operators, both operand orders,
            // parameters, string-based properties, and literals on either side.
            for now in [NOW - 1, NOW, NOW + 1] {
                let req = json!({"action_type":format!("clock_{op}"),"parameters":{"source":source,"value":equal},"request_id":format!("{op}-{now}")});
                let preview = t.call(mcp, "validate", req.clone(), now);
                assert_eq!(preview["result"]["application_time"], "set_at_application");
                let mut all_passed = true;
                for (i, criterion) in preview["result"]["criteria"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .enumerate()
                {
                    let ordering = if i % 2 == 1 {
                        now.cmp(&NOW)
                    } else {
                        NOW.cmp(&now)
                    };
                    use std::cmp::Ordering::{Equal, Greater, Less};
                    let expected = match op {
                        "eq" => ordering == Equal,
                        "ne" => ordering != Equal,
                        "lt" => ordering == Less,
                        "le" => ordering != Greater,
                        "gt" => ordering == Greater,
                        "ge" => ordering != Less,
                        _ => unreachable!(),
                    };
                    assert_eq!(criterion["passed"], expected, "{op} {now} {i}: {preview}");
                    all_passed &= expected;
                }
                assert_eq!(preview["result"]["criteria"].as_array().unwrap().len(), 6);
                assert_eq!(preview["result"]["valid"], all_passed);
                let applied = t.call(mcp, "apply", req, now);
                if all_passed {
                    assert_eq!(applied["result"]["outcome"], "applied", "{applied}");
                } else {
                    assert_eq!(applied["code"], "submission_criteria", "{applied}");
                }
            }
        }
    }
}

#[test]
fn now_criterion_rejects_non_strings_and_other_contexts_with_pointers() {
    // spec: specs/ont/action.md#R58
    // spec: specs/ont/action.md#R61
    let t = Temp::new();
    for op in ["eq", "ne", "lt", "le", "gt", "ge"] {
        for reversed in [false, true] {
            for operand in [
                json!(42),
                json!(false),
                Value::Null,
                json!([]),
                json!({}),
                json!("$bad"),
                json!("$source.count"),
            ] {
                let mut s = clock_schema();
                s["object_types"]["note"]["properties"]["count"] = json!({"type":"integer"});
                s["action_types"]["record_time"]["parameters"]["source"] =
                    json!({"type":{"ref":"note"},"required":true});
                s["value_types"]["integer_value"] = json!({"base":"integer"});
                s["action_types"]["record_time"]["parameters"]["bad"] =
                    json!({"type":{"value_type":"integer_value"},"required":true});
                let pair = if reversed {
                    json!(["$now", operand])
                } else {
                    json!([operand, "$now"])
                };
                s["action_types"]["record_time"]["submission_criteria"][0]["all"][0] =
                    json!({op:pair});
                let index = usize::from(reversed);
                t.refuses_schema(
                    s,
                    "invalid_criterion",
                    &format!("/action_types/record_time/submission_criteria/0/all/0/{op}/{index}"),
                );
            }
        }
    }
    for condition in [
        json!({"exists":"$now"}),
        json!({"fresh":"$now"}),
        json!({"actor":"$now"}),
        json!({"in":["$now",["time"]]}),
    ] {
        let mut s = clock_schema();
        let kind = condition.as_object().unwrap().keys().next().unwrap();
        let suffix = if kind == "in" { "in/0" } else { kind };
        let pointer = format!("/action_types/record_time/submission_criteria/0/all/0/{suffix}");
        s["action_types"]["record_time"]["submission_criteria"][0]["all"][0] = condition;
        t.refuses_schema(s, "unknown_parameter", &pointer);
    }
    let mut s = clock_schema();
    s["action_types"]["record_time"]["parameters"]["now"] = json!({"type":"string"});
    t.refuses_schema(
        s,
        "invalid_name",
        "/action_types/record_time/parameters/now",
    );
    let mut view: Value =
        serde_json::from_slice(include_bytes!("fixtures/render-board.json")).unwrap();
    view["views"]["clock"] = json!({"object_type":"item","columns":[{"header":"Title","property":"title"}],"order":[{"property":"$key","direction":"asc"}],"filter":{"le":["title","$now"]}});
    t.refuses_schema(view, "invalid_schema", "/views/clock/filter");
}

#[test]
fn now_criterion_library_constructor_uses_injected_clock() {
    // spec: specs/ont/action.md#R60
    let t = Temp::new();
    t.install(clock_schema());
    let req: ont::action::ValidateActionRequest = serde_json::from_value(
        json!({"action_type":"record_time","parameters":{"observed_at":"2026-11-12T00:00:01Z"}}),
    )
    .unwrap();
    for (now, expected) in [(NOW, false), (NOW + 1, true)] {
        let ctx = ont::Context::new(t.store(), now);
        let ont::Answer::Enveloped { result, .. } =
            ont::action::validate_action(&ctx, &req).unwrap()
        else {
            panic!("expected envelope")
        };
        assert_eq!(result["valid"], expected);
        assert_eq!(result["application_time"], "set_at_application");
    }
}

#[test]
fn now_refused_throughout_linked_where_with_operand_pointers() {
    // spec: specs/ont/action.md#R61
    let t = Temp::new();
    let nesting: &[&[&str]] = &[&[], &["all"], &["any"], &["none"], &["all", "any", "none"]];
    for op in ["eq", "ne", "lt", "le", "gt", "ge"] {
        for reversed in [false, true] {
            for outer in ["all", "any", "none"] {
                for nested in nesting {
                    let mut s = schema();
                    let pair = if reversed {
                        json!(["$now", "until"])
                    } else {
                        json!(["until", "$now"])
                    };
                    let mut condition = json!({op:pair});
                    for arm in nested.iter().rev() {
                        condition = json!({*arm:[condition]});
                    }
                    s["action_types"]["set_hold"]["submission_criteria"] = json!([
                        {"code":"clock","message":"Clock check.","all":[
                            {"linked":{"from":"$task","link":"holds","where":{outer:[condition]}}}
                        ]}
                    ]);
                    let mut pointer = format!(
                        "/action_types/set_hold/submission_criteria/0/all/0/linked/where/{outer}/0"
                    );
                    for arm in *nested {
                        pointer.push_str(&format!("/{arm}/0"));
                    }
                    pointer.push_str(&format!("/{op}/{}", usize::from(!reversed)));
                    t.refuses_schema(s.clone(), "unknown_parameter", &pointer);
                    // The same legacy property/parameter comparison remains
                    // accepted, including every linked boolean group shape.
                    let legacy = s["action_types"]["set_hold"]["submission_criteria"]
                        .to_string()
                        .replace("\"$now\"", "\"$until\"");
                    s["action_types"]["set_hold"]["submission_criteria"] =
                        serde_json::from_str(&legacy).unwrap();
                    let checked = Schema::check_bytes(s.to_string().as_bytes(), &BTreeSet::new());
                    assert!(
                        checked.is_ok(),
                        "{op} {reversed} {outer} {nested:?}: {checked:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn now_literal_parameter_names_require_dollar_with_message() {
    // spec: specs/ont/action.md#R59
    let t = Temp::new();
    for op in ["eq", "ne", "lt", "le", "gt", "ge"] {
        for reversed in [false, true] {
            for name in ["observed_at", "label"] {
                let mut s = clock_schema();
                s["action_types"]["record_time"]["parameters"]["label"] = json!({"type":"string"});
                let pair = if reversed {
                    json!(["$now", name])
                } else {
                    json!([name, "$now"])
                };
                s["action_types"]["record_time"]["submission_criteria"][0]["all"][0] =
                    json!({op:pair});
                let p = t.0.join("literal-parameter.json");
                std::fs::write(&p, s.to_string()).unwrap();
                let answer = t.cli(&["schema", "check", p.to_str().unwrap()], json!({}), NOW);
                assert_eq!(answer["code"], "schema_violation", "{answer}");
                let pointer = format!(
                    "/action_types/record_time/submission_criteria/0/all/0/{op}/{}",
                    usize::from(reversed)
                );
                let violation = answer["violations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|v| v["code"] == "invalid_criterion" && v["pointer"] == pointer)
                    .unwrap();
                assert_eq!(
                    violation["message"],
                    format!("Write ${name} to use the declared parameter.")
                );
                // The suggested explicit parameter form still checks clean.
                let explicit = if reversed {
                    json!(["$now", format!("${name}")])
                } else {
                    json!([format!("${name}"), "$now"])
                };
                s["action_types"]["record_time"]["submission_criteria"][0]["all"][0] =
                    json!({op:explicit});
                let checked = Schema::check_bytes(s.to_string().as_bytes(), &BTreeSet::new());
                assert!(checked.is_ok(), "{op} {reversed} {name}: {checked:?}");
            }
        }
    }
}

#[test]
fn now_changed_parameter_retry_refuses_request_id_reused_cli_and_mcp() {
    // spec: specs/ont/action.md#R11
    for mcp in [false, true] {
        let t = Temp::new();
        t.install(clock_schema());
        let mut req = json!({"action_type":"once","parameters":{"observed_at":"2026-11-12T00:00:00Z"},"request_id":"one-shot"});
        let applied = t.call(mcp, "apply", req.clone(), NOW);
        assert_eq!(applied["result"]["outcome"], "applied");
        let before_state = t.state();
        req["parameters"]["observed_at"] = json!("2026-11-12T00:00:01Z");
        // Changed content is rejected whether its criterion would fail or pass
        // at the retry's clock; it never changes the original application.
        for now in [NOW, NOW + 1] {
            let refused = t.call(mcp, "apply", req.clone(), now);
            assert_eq!(refused["code"], "request_id_reused", "{refused}");
            assert_eq!(t.state(), before_state);
        }
        assert_eq!(t.logs().len(), 1);
    }
}

#[test]
fn now_criterion_only_any_none_validation_marker_cli_and_mcp() {
    // spec: specs/ont/action.md#R60
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = clock_schema();
        for arm in ["any", "none"] {
            s["action_types"][arm] = json!({
                "parameters":{"observed_at":{"type":"string","required":true}},
                "submission_criteria":[{"code":"clock","message":"Clock check.",arm:[{"eq":["$observed_at","$now"]}]}],
                "rules":[]
            });
            s["grants"][0]["actions"]
                .as_array_mut()
                .unwrap()
                .push(json!(arm));
        }
        t.install(s);
        let before = t.state();
        for arm in ["any", "none"] {
            let req =
                json!({"action_type":arm,"parameters":{"observed_at":"2026-11-12T00:00:00Z"}});
            for now in [NOW, NOW + 1] {
                let preview = t.call(mcp, "validate", req.clone(), now);
                assert_eq!(preview["result"]["application_time"], "set_at_application");
                let expected = (arm == "any") == (now == NOW);
                assert_eq!(preview["result"]["valid"], expected, "{preview}");
                assert_eq!(preview["result"]["criteria"][0]["passed"], expected);
                assert_eq!(preview["result"]["edits"], json!([]));
            }
        }
        assert_eq!(t.state(), before);
        assert!(t.logs().is_empty());
    }
}

#[test]
fn now_string_order_examples_and_full_utc_parameter_pattern_cli_and_mcp() {
    // spec: specs/ont/action.md#R62
    // spec: specs/ont/action.md#R63
    let counterexamples = ["", "2026-11-12", "2026-11-11T23:30:00-02:00"];
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = clock_schema();
        s["action_types"]["record_time"]["parameters"]["observed_at"]["type"] = json!("string");
        t.install(s);
        for (i, value) in counterexamples.iter().enumerate() {
            let req = json!({"action_type":"record_time","parameters":{"observed_at":value},"request_id":format!("lexical-{i}")});
            let preview = t.call(mcp, "validate", req.clone(), NOW);
            assert_eq!(preview["result"]["valid"], true, "{preview}");
            assert_eq!(preview["result"]["application_time"], "set_at_application");
            let applied = t.call(mcp, "apply", req, NOW);
            assert_eq!(applied["result"]["outcome"], "applied", "{applied}");
        }
        // Requiring the full UTC representation rejects all three strings at
        // parameter typing, before the lexical comparison can admit them.
        let typed = Temp::new();
        typed.install(clock_schema());
        let before = typed.state();
        for (i, value) in counterexamples.iter().enumerate() {
            let req = json!({"action_type":"record_time","parameters":{"observed_at":value},"request_id":format!("typed-{i}")});
            for op in ["validate", "apply"] {
                assert_eq!(
                    typed.call(mcp, op, req.clone(), NOW)["code"],
                    "invalid_parameter"
                );
            }
        }
        assert_eq!(typed.state(), before);
        assert!(typed.logs().is_empty());
    }
}

#[test]
fn ordered_all_guards_optional_and_stale_operands_cli_and_mcp() {
    // spec: specs/ont/action.md#R50
    // spec: specs/ont/action.md#R71
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = schema();
        let parameters = json!({
            "record":{"type":{"ref":"task"},"required":true},
            "supersedes":{"type":{"ref":"task"}},
            "label":{"type":"string"}
        });
        for (name, criterion) in [
            (
                "guard_optional",
                json!({"none":[{"all":[{"exists":"$supersedes"},{"eq":["$record","$supersedes"]}]}]}),
            ),
            (
                "error_before_false",
                json!({"all":[{"eq":["$label","value"]},{"exists":"$label"}]}),
            ),
            (
                "top_guard_stale",
                json!({"all":[{"exists":"$label"},{"eq":["$record.directory","/synthetic/task"]}]}),
            ),
            (
                "nested_guard_stale",
                json!({"none":[{"all":[{"exists":"$label"},{"eq":["$record.directory","/synthetic/task"]}]}]}),
            ),
            (
                "any_stale",
                json!({"any":[{"exists":"$record"},{"eq":["$record.directory","/synthetic/task"]}]}),
            ),
            (
                "none_stale",
                json!({"none":[{"exists":"$record"},{"eq":["$record.directory","/synthetic/task"]}]}),
            ),
        ] {
            let mut criterion = criterion;
            criterion["code"] = json!("own_code");
            criterion["message"] = json!("Own criterion message.");
            s["action_types"][name] =
                json!({"parameters":parameters,"submission_criteria":[criterion]});
            s["grants"][0]["actions"]
                .as_array_mut()
                .unwrap()
                .push(json!(name));
        }
        t.install(s);
        let mut other = task();
        other["native_key"] = json!("other");
        for id in [task(), other.clone()] {
            put(
                &t,
                id,
                &[],
                json!({"directory":"/synthetic/task","state_sha256":"abc","checkpoint_line":"synthetic"}),
                NOW - 1,
                false,
            );
        }
        for (action, parameters, expected) in [
            ("guard_optional", json!({"record":task()}), "applied"),
            (
                "guard_optional",
                json!({"record":task(),"supersedes":null}),
                "applied",
            ),
            (
                "guard_optional",
                json!({"record":task(),"supersedes":task()}),
                "own_code",
            ),
            (
                "guard_optional",
                json!({"record":task(),"supersedes":other}),
                "applied",
            ),
            (
                "error_before_false",
                json!({"record":task()}),
                "criterion_not_evaluable",
            ),
            ("top_guard_stale", json!({"record":task()}), "own_code"),
            ("nested_guard_stale", json!({"record":task()}), "applied"),
            ("any_stale", json!({"record":task()}), "rule_value_stale"),
            ("none_stale", json!({"record":task()}), "rule_value_stale"),
        ] {
            let req = json!({"action_type":action,"parameters":parameters,"request_id":format!("ordered-{action}-{}", t.logs().len())});
            let before = t.logs().len();
            let validation = t.call(mcp, "validate", req.clone(), NOW);
            assert_eq!(t.logs().len(), before, "validation writes nothing");
            let applied = t.call(mcp, "apply", req, NOW);
            match expected {
                "applied" => {
                    assert_eq!(validation["result"]["valid"], true, "{validation}");
                    assert_eq!(applied["result"]["outcome"], "applied", "{applied}");
                    // A skipped stale operand contributes neither basis nor precondition.
                    if action == "nested_guard_stale" {
                        assert_eq!(validation["result"]["basis"], json!([]));
                    }
                }
                "own_code" => {
                    assert_eq!(validation["result"]["valid"], false, "{validation}");
                    assert_eq!(applied["code"], "submission_criteria", "{applied}");
                    assert_eq!(applied["failed"], json!(["own_code"]));
                    assert_eq!(applied["message"], "Own criterion message.");
                    assert_eq!(t.logs().len(), before);
                }
                "rule_value_stale" => {
                    assert_eq!(validation["result"]["valid"], false, "{validation}");
                    assert_eq!(validation["result"]["preconditions"][0]["code"], expected);
                    assert_eq!(applied["code"], expected, "{applied}");
                    assert_eq!(t.logs().len(), before);
                }
                _ => {
                    assert_eq!(validation["code"], expected, "{validation}");
                    assert_eq!(applied["code"], expected, "{applied}");
                    assert_eq!(t.logs().len(), before);
                }
            }
        }
    }
}

#[test]
fn criterion_and_modify_reads_hide_unreadable_heads_cli_and_mcp() {
    // spec: specs/ont/action.md#R78
    // spec: specs/ont/action.md#R69
    // spec: specs/ont/action.md#R89
    for mcp in [false, true] {
        for action in [
            "read_exists",
            "read_fresh",
            "read_forward",
            "read_reverse",
            "edit_note",
        ] {
            for op in ["validate", "apply"] {
                for candidate_only in [false, true] {
                    if candidate_only && action != "read_forward" && action != "read_reverse" {
                        continue;
                    }
                    let mut missing = None;
                    for visibility in ["missing", "hidden", "retracted", "readable"] {
                        let t = Temp::new();
                        let mut s = schema();
                        s["scope_keys"] = json!(["tenant"]);
                        s["grants"][0]["scope"] = json!({"tenant":"allowed"});
                        s["object_types"]["task"]["owner"] = json!("ontology");
                        s["object_types"]["task"]["primary_key"] = json!({"from":"$action_id"});
                        for prop in s["object_types"]["task"]["properties"]
                            .as_object_mut()
                            .unwrap()
                            .values_mut()
                        {
                            prop.as_object_mut().unwrap().remove("from");
                        }
                        for (name, condition) in [
                            ("read_exists", json!({"exists":"$note"})),
                            ("read_fresh", json!({"fresh":"$note"})),
                            (
                                "read_forward",
                                json!({"linked":{"from":"$note","link":"note_task"}}),
                            ),
                            (
                                "read_reverse",
                                json!({"linked":{"from":"$task","link":"notes"}}),
                            ),
                        ] {
                            s["action_types"][name] = json!({
                                "parameters":{"note":{"type":{"ref":"note"},"required":true},"task":{"type":{"ref":"task"},"required":true}},
                                "submission_criteria":[{"code":"read_denied","message":"Unavailable.","all":[condition]}]
                            });
                            s["grants"][0]["actions"]
                                .as_array_mut()
                                .unwrap()
                                .push(json!(name));
                        }
                        t.install(s);
                        let note = json!({"object_type":"note","namespace":task()["namespace"],"native_key":"target"});
                        for (id, fields, is_source) in [
                            (
                                note.clone(),
                                json!({"title":"source","task":task()}),
                                action == "read_forward",
                            ),
                            (
                                task(),
                                json!({"directory":"/synthetic/task","state_sha256":"abc","checkpoint_line":"synthetic"}),
                                action == "read_reverse",
                            ),
                        ] {
                            let always_readable = candidate_only && is_source;
                            if visibility == "missing" && !always_readable {
                                continue;
                            }
                            let tenant = if always_readable
                                || visibility == "readable"
                                || visibility == "retracted"
                            {
                                "allowed"
                            } else {
                                "blocked"
                            };
                            put(
                                &t,
                                id.clone(),
                                &[("tenant", tenant)],
                                fields,
                                NOW + 10,
                                false,
                            );
                            if visibility == "retracted" && !always_readable {
                                put(&t, id, &[("tenant", tenant)], json!({}), NOW + 11, true);
                            }
                        }
                        let parameters = if action == "edit_note" {
                            json!({"note":note,"title":"changed"})
                        } else {
                            json!({"note":note,"task":task()})
                        };
                        let req = json!({"action_type":action,"parameters":parameters,"request_id":"admission"});
                        let line = t.action_line(mcp, op, req, NOW);
                        match visibility {
                            "missing" => {
                                missing = Some(line);
                            }
                            "hidden" | "retracted" => {
                                assert_eq!(
                                    Some(line),
                                    missing,
                                    "{action} {op} candidate={candidate_only}"
                                );
                            }
                            _ => {
                                let answer: Value = serde_json::from_str(&line).unwrap();
                                assert_eq!(answer["status"], "ok", "{answer}");
                                if op == "validate" {
                                    assert_eq!(answer["result"]["valid"], true, "{answer}");
                                } else {
                                    assert_eq!(answer["result"]["outcome"], "applied", "{answer}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn scoped_action_schema() -> Value {
    let mut s = schema();
    s["scope_keys"] = json!(["tenant"]);
    s["grants"][0]["scope"] = json!({"tenant":"allowed"});
    s["object_types"]["task"]["owner"] = json!("ontology");
    s["object_types"]["task"]["primary_key"] = json!({"from":"$action_id"});
    for prop in s["object_types"]["task"]["properties"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        prop.as_object_mut().unwrap().remove("from");
    }
    s
}

#[test]
fn remaining_action_reads_admit_before_values_or_mutation_cli_and_mcp() {
    // spec: specs/ont/action.md#R69
    // spec: specs/ont/action.md#R89
    for mcp in [false, true] {
        for action in [
            "bare_title",
            "delete_note",
            "link_note",
            "clear_note_task",
            "expected_match",
            "expected_mismatch",
        ] {
            for op in ["validate", "apply"] {
                let mut missing = None;
                for visibility in [
                    "missing",
                    "hidden_match",
                    "hidden_other",
                    "retracted",
                    "readable",
                ] {
                    let t = Temp::new();
                    let mut s = scoped_action_schema();
                    s["action_types"]["bare_title"] = json!({
                        "parameters":{"note":{"type":{"ref":"note"},"required":true}},
                        "submission_criteria":[{"code":"wrong_title","message":"Title differs.","all":[{"eq":["title","source"]}]}]
                    });
                    s["action_types"]["expected_only"] = json!({});
                    s["grants"][0]["actions"]
                        .as_array_mut()
                        .unwrap()
                        .extend([json!("bare_title"), json!("expected_only")]);
                    t.install(s);
                    let note = json!({"object_type":"note","namespace":task()["namespace"],"native_key":if visibility == "hidden_other" { "other-target" } else { "target" }});
                    let id: ont_core::Id = serde_json::from_value(note.clone()).unwrap();
                    put(
                        &t,
                        task(),
                        &[("tenant", "allowed")],
                        json!({"directory":"/synthetic/task","state_sha256":"abc","checkpoint_line":"synthetic"}),
                        NOW + 10,
                        false,
                    );
                    if visibility != "missing" {
                        let tenant = if visibility.starts_with("hidden") {
                            "blocked"
                        } else {
                            "allowed"
                        };
                        let title = if visibility == "hidden_other" {
                            "different"
                        } else {
                            "source"
                        };
                        put(
                            &t,
                            note.clone(),
                            &[("tenant", tenant)],
                            json!({"title":title,"task":task()}),
                            NOW + 10,
                            false,
                        );
                        if visibility == "retracted" {
                            put(
                                &t,
                                note.clone(),
                                &[("tenant", tenant)],
                                json!({}),
                                NOW + 11,
                                true,
                            );
                        }
                    }
                    let req = if action.starts_with("expected_") {
                        let revision = if action == "expected_match" {
                            format!("synthetic-{}-false", NOW + 10)
                        } else {
                            "mismatch".into()
                        };
                        json!({"action_type":"expected_only","parameters":{},"expected":[{"id":note,"revision":revision}],"request_id":"admission-r1"})
                    } else {
                        let mut parameters = json!({"note":note});
                        if action == "link_note" {
                            parameters["task"] = task();
                        }
                        json!({"action_type":action,"parameters":parameters,"request_id":"admission-r1"})
                    };
                    let before_state = t.state();
                    let before_log = t.logs();
                    let before_head = t.head_obs(&id);
                    let line = t.action_line(mcp, op, req, NOW);
                    let answer: Value = serde_json::from_str(&line).unwrap();
                    if visibility != "readable" {
                        assert_eq!(
                            answer["code"],
                            if action == "bare_title" {
                                "criterion_not_evaluable"
                            } else {
                                "rule_reference_unavailable"
                            },
                            "{line}"
                        );
                        assert!(answer.get("id").is_none(), "{line}");
                        if let Some(ref missing) = missing {
                            assert_eq!(&line, missing, "{action} {op} {visibility}");
                        } else {
                            missing = Some(line);
                        }
                        assert_eq!(t.logs(), before_log);
                        assert_eq!(t.head_obs(&id), before_head);
                        assert_eq!(t.state(), before_state);
                    } else if action == "expected_mismatch" {
                        assert_eq!(answer["code"], "revision_conflict", "{answer}");
                    } else {
                        assert_eq!(answer["status"], "ok", "{answer}");
                        if op == "validate" {
                            assert_eq!(answer["result"]["valid"], true, "{answer}");
                        } else {
                            assert_eq!(answer["result"]["outcome"], "applied", "{answer}");
                            let (retracted, _, obs) = t.head_obs(&id).unwrap();
                            if action == "delete_note" {
                                assert!(retracted);
                            }
                            if action == "clear_note_task" {
                                assert_eq!(obs.fields["task"], ont_core::Knowledge::Missing);
                            }
                            if action == "link_note" {
                                assert_eq!(obs.fields["task"], ont_core::Knowledge::Value(task()));
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn stale_values_precede_expected_revision_mismatches_cli_and_mcp() {
    // spec: specs/ont/action.md#R90
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = schema();
        for (name, rule, criteria) in [
            (
                "stale_rule",
                json!([{"create_object":"tag","set":{"label":"$source.directory"}}]),
                json!([]),
            ),
            (
                "stale_criterion",
                json!([]),
                json!([{"code":"directory_changed","message":"Directory differs.","all":[{"eq":["$source.directory","/synthetic/task"]}]}]),
            ),
        ] {
            s["action_types"][name] = json!({"parameters":{"source":{"type":{"ref":"task"},"required":true}},"rules":rule,"submission_criteria":criteria});
            s["grants"][0]["actions"]
                .as_array_mut()
                .unwrap()
                .push(json!(name));
        }
        t.install(s);
        put(
            &t,
            task(),
            &[],
            json!({"directory":"/synthetic/task","state_sha256":"abc","checkpoint_line":"synthetic"}),
            NOW,
            false,
        );
        for action in ["stale_rule", "stale_criterion"] {
            let req = json!({"action_type":action,"parameters":{"source":task()},"expected":[{"id":task(),"revision":"mismatch"}],"request_id":action});
            let validate = t.action_line(mcp, "validate", req.clone(), NOW + 1);
            let apply = t.action_line(mcp, "apply", req.clone(), NOW + 1);
            assert_eq!(validate, apply);
            assert_eq!(
                serde_json::from_str::<Value>(&apply).unwrap()["code"],
                "rule_value_stale"
            );
            for op in ["validate", "apply"] {
                assert_eq!(
                    t.call(mcp, op, req.clone(), NOW)["code"],
                    "revision_conflict"
                );
            }
        }
        assert!(t.logs().is_empty());
    }
}

#[test]
fn decisive_any_none_still_evaluate_unevaluable_operands_cli_and_mcp() {
    // spec: specs/ont/action.md#R72
    // spec: specs/ont/action.md#R85
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = schema();
        for (name, group) in [
            (
                "any_error",
                json!({"any":[{"exists":"$present"},{"eq":["$missing","value"]}]}),
            ),
            (
                "none_error",
                json!({"none":[{"exists":"$present"},{"eq":["$missing","value"]}]}),
            ),
            (
                "nested_any_error",
                json!({"all":[{"any":[{"exists":"$present"},{"eq":["$missing","value"]}]}]}),
            ),
            (
                "nested_none_error",
                json!({"all":[{"none":[{"exists":"$present"},{"eq":["$missing","value"]}]}]}),
            ),
        ] {
            let mut criterion = group;
            criterion["code"] = json!("own_code");
            criterion["message"] = json!("Own message.");
            s["action_types"][name] = json!({"parameters":{"present":{"type":"string","required":true},"missing":{"type":"string"}},"submission_criteria":[criterion]});
            s["grants"][0]["actions"]
                .as_array_mut()
                .unwrap()
                .push(json!(name));
        }
        t.install(s);
        for action in [
            "any_error",
            "none_error",
            "nested_any_error",
            "nested_none_error",
        ] {
            for op in ["validate", "apply"] {
                let answer=t.call(mcp,op,json!({"action_type":action,"parameters":{"present":"yes"},"request_id":action}),NOW);
                assert_eq!(answer["code"], "criterion_not_evaluable", "{answer}");
            }
        }
        assert!(t.logs().is_empty());
    }
}

#[test]
fn linked_where_all_guards_unevaluable_candidate_property_cli_and_mcp() {
    // spec: specs/ont/action.md#R84
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = schema();
        s["action_types"]["linked_guard"] = json!({
            "parameters":{"task":{"type":{"ref":"task"},"required":true},"guard":{"type":"string"}},
            "submission_criteria":[{"code":"candidate_found","message":"Candidate found.","none":[{"linked":{"from":"$task","link":"notes","where":{"all":[{"exists":"$guard"},{"eq":["label","wanted"]}]}}}]}]
        });
        s["grants"][0]["actions"]
            .as_array_mut()
            .unwrap()
            .push(json!("linked_guard"));
        t.install(s);
        put(
            &t,
            task(),
            &[],
            json!({"directory":"/synthetic/task","state_sha256":"abc","checkpoint_line":"synthetic"}),
            NOW + 10,
            false,
        );
        t.seed(mcp); // linked note has no label property
        for present in [false, true] {
            let mut parameters = json!({"task":task()});
            if present {
                parameters["guard"] = json!("yes");
            }
            for op in ["validate", "apply"] {
                let answer=t.call(mcp,op,json!({"action_type":"linked_guard","parameters":parameters,"request_id":format!("linked-guard-{present}")}),NOW);
                if present {
                    assert_eq!(answer["code"], "criterion_not_evaluable", "{answer}");
                } else {
                    assert_eq!(answer["status"], "ok", "{answer}");
                    if op == "validate" {
                        assert_eq!(answer["result"]["valid"], true, "{answer}");
                    }
                }
            }
        }
    }
}

#[test]
fn skipped_reverse_link_scans_still_count_toward_snapshot_bound() {
    // spec: specs/ont/action.md#R31
    let t = Temp::new();
    let mut s = schema();
    s["action_types"]["scan_guard"] = json!({
        "parameters":{"task":{"type":{"ref":"task"},"required":true},"guard":{"type":"string"}},
        "submission_criteria":[{"code":"candidate_found","message":"Candidate found.","none":[{"all":[{"exists":"$guard"},{"linked":{"from":"$task","link":"notes"}}]}]}]
    });
    s["grants"][0]["actions"]
        .as_array_mut()
        .unwrap()
        .push(json!("scan_guard"));
    t.install(s);
    put(
        &t,
        task(),
        &[],
        json!({"directory":"/synthetic/task","state_sha256":"abc","checkpoint_line":"synthetic"}),
        NOW + 10,
        false,
    );
    for key in ["one", "two", "three"] {
        let id = json!({"object_type":"note","namespace":task()["namespace"],"native_key":key});
        put(
            &t,
            id,
            &[],
            json!({"title":key,"task":task()}),
            NOW + 10,
            false,
        );
    }
    let request =
        json!({"action_type":"scan_guard","parameters":{"task":task()},"request_id":"scan-guard"});
    let validate: ont::action::ValidateActionRequest =
        serde_json::from_value(request.clone()).unwrap();
    let apply: ont::action::ApplyActionRequest = serde_json::from_value(request).unwrap();
    let small = ont::Context::with_snapshot_bounds(t.store(), NOW, 1, 2);
    for result in [
        ont::action::validate_action(&small, &validate),
        ont::action::apply_action(&small, &apply),
    ] {
        let Err(ont::Failure::Refused(r)) = result else {
            panic!("expected snapshot refusal");
        };
        assert_eq!(r.code, "snapshot_too_large");
    }
    assert!(t.logs().is_empty());
    let large = ont::Context::with_snapshot_bounds(t.store(), NOW, 1, 10);
    let ont::Answer::Enveloped { result, .. } =
        ont::action::validate_action(&large, &validate).unwrap()
    else {
        panic!("expected preview");
    };
    assert_eq!(result["valid"], true);
    assert_eq!(
        result["basis"],
        json!([]),
        "neither operand reads a head during evaluation"
    );
    assert!(ont::action::apply_action(&large, &apply).is_ok());
}

// Each pair has the same request bytes. Only the synthetic store differs.
#[test]
fn snapshot_admission_parity_at_default_and_minimal_bounds_cli_and_mcp() {
    // spec: specs/ont/action.md#R30
    // spec: specs/ont/action.md#R31
    // spec: specs/ont/action.md#R88
    for mcp in [false, true] {
        for case in [
            "present_parameter",
            "present_property",
            "exists",
            "fresh",
            "property",
            "forward_source",
            "forward_candidate",
            "reverse_source",
            "reverse_candidate",
            "modify",
            "delete",
            "set",
            "clear",
            "expected",
            "inherit",
            "inherit_fallback",
        ] {
            for op in ["validate", "apply"] {
                for bound in [100_000, 1] {
                    let mut missing_line = None;
                    for hidden in [false, true] {
                        let t = Temp::new();
                        let mut s = scoped_action_schema();
                        let note = json!({"object_type":"note","namespace":task()["namespace"],"native_key":"target"});
                        let mut parameters = json!({"note":note});
                        let condition = match case {
                            "present_parameter" => Some(json!({"present":"$note"})),
                            "present_property" => Some(json!({"present":"$note.task"})),
                            "exists" => Some(json!({"exists":"$note"})),
                            "fresh" => Some(json!({"fresh":"$note"})),
                            "property" => Some(json!({"eq":["title","source"]})),
                            "forward_source" | "forward_candidate" => {
                                Some(json!({"linked":{"from":"$note","link":"note_task"}}))
                            }
                            "reverse_source" | "reverse_candidate" => {
                                Some(json!({"linked":{"from":"$task","link":"notes"}}))
                            }
                            _ => None,
                        };
                        let rule = match case {
                            "modify" => json!({"modify_object":"note","set":{"title":"changed"}}),
                            "delete" => json!({"delete_object":"note"}),
                            "set" => {
                                json!({"set_reference":{"object_type":"note","property":"task","value":"$task"}})
                            }
                            "clear" => {
                                json!({"clear_reference":{"object_type":"note","property":"task"}})
                            }
                            "inherit" | "inherit_fallback" => {
                                json!({"create_object":"tag","set":{"label":"created"}})
                            }
                            _ => Value::Null,
                        };
                        let mut defs = json!({"note":{"type":{"ref":"note"},"required":true}});
                        if case.starts_with("reverse_") {
                            parameters = json!({"task":task()});
                            defs = json!({"task":{"type":{"ref":"task"},"required":true}});
                        }
                        if case == "set" || case == "inherit_fallback" {
                            parameters["task"] = task();
                            defs["task"] = json!({"type":{"ref":"task"},"required":true});
                        }
                        if case == "expected" {
                            parameters = json!({});
                            defs = json!({});
                        }
                        let criteria = condition.map(|c| json!([{"code":"unavailable","message":"Unavailable.","all":[c]}])).unwrap_or(json!([]));
                        s["action_types"]["probe_admission"] = json!({"parameters":defs,"submission_criteria":criteria,"rules":if rule.is_null() { json!([]) } else { json!([rule]) }});
                        s["grants"][0]["actions"]
                            .as_array_mut()
                            .unwrap()
                            .push(json!("probe_admission"));
                        t.install(s);
                        // Hidden note always references an existing task: the review's
                        // bound-1 counterexample, including property/delete/clear/expected.
                        let task_readable =
                            matches!(case, "reverse_candidate" | "set" | "inherit_fallback");
                        let note_readable = case == "forward_candidate";
                        let task_hidden = case == "forward_candidate" || case == "reverse_source";
                        if task_readable || (!task_hidden || hidden) {
                            put(
                                &t,
                                task(),
                                &[("tenant", if task_readable { "allowed" } else { "blocked" })],
                                json!({"directory":"/synthetic/task","state_sha256":"abc","checkpoint_line":"synthetic"}),
                                NOW + 10,
                                false,
                            );
                        }
                        if note_readable || hidden {
                            put(
                                &t,
                                note.clone(),
                                &[("tenant", if note_readable { "allowed" } else { "blocked" })],
                                json!({"title":"source","task":task()}),
                                NOW + 10,
                                false,
                            );
                        }
                        let mut req = json!({"action_type":"probe_admission","parameters":parameters,"request_id":"snapshot-admission"});
                        if case == "expected" {
                            req["expected"] = json!([{"id":note,"revision":"mismatch"}]);
                        }
                        let before_state = t.state();
                        let before_logs = t.logs();
                        let line = if bound == 100_000 {
                            t.action_line(mcp, op, req, NOW)
                        } else {
                            ont::__with_snapshot_bounds(1, bound, || {
                                t.action_line(mcp, op, req, NOW)
                            })
                        };
                        let answer: Value = serde_json::from_str(&line).unwrap();
                        assert_ne!(
                            answer["code"], "snapshot_too_large",
                            "{case} {op} {bound}: {line}"
                        );
                        match case {
                            "present_property" => {
                                assert_eq!(answer["code"], "rule_reference_unavailable", "{answer}")
                            }
                            "present_parameter" if op == "validate" => {
                                assert_eq!(answer["result"]["valid"], true, "{answer}")
                            }
                            "present_parameter" => {
                                assert_eq!(answer["result"]["outcome"], "applied", "{answer}")
                            }
                            "property" => {
                                assert_eq!(answer["code"], "criterion_not_evaluable", "{answer}")
                            }
                            "modify" | "delete" | "set" | "clear" | "expected" => {
                                assert_eq!(answer["code"], "rule_reference_unavailable", "{answer}")
                            }
                            "inherit" | "inherit_fallback" if op == "validate" => {
                                assert_eq!(answer["result"]["valid"], true, "{answer}")
                            }
                            "inherit" => assert_eq!(answer["code"], "schema_violation", "{answer}"),
                            "inherit_fallback" => {
                                assert_eq!(answer["result"]["outcome"], "applied", "{answer}")
                            }
                            _ if op == "validate" => {
                                assert_eq!(answer["result"]["valid"], false, "{answer}")
                            }
                            _ => assert_eq!(answer["code"], "submission_criteria", "{answer}"),
                        }
                        if let Some(ref missing) = missing_line {
                            assert_eq!(&line, missing, "{case} {op} {mcp} {bound}");
                        } else {
                            missing_line = Some(line);
                        }
                        // All these bounds are the smallest supported bound (1).
                        // A refusal/invalid preview must preserve all retained heads and applied rows.
                        if answer["status"] != "ok"
                            || answer["result"]["valid"] == false
                            || op == "validate"
                        {
                            assert_eq!(t.state(), before_state, "{case}");
                            assert_eq!(t.logs(), before_logs);
                        }
                        if case.starts_with("inherit") && op == "apply" && answer["status"] == "ok"
                        {
                            let id =
                                serde_json::from_value(answer["result"]["edits"][0]["id"].clone())
                                    .unwrap();
                            let (_, scope, _) = t.head_obs(&id).unwrap();
                            let ont_core::Scope::Domain { keys, .. } = scope else {
                                panic!("domain scope");
                            };
                            assert_eq!(keys.get("tenant").map(String::as_str), Some("allowed"));
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn unreadable_creation_occupancy_exception_survives_minimal_bound_cli_and_mcp() {
    // spec: specs/ont/action.md#R70
    for mcp in [false, true] {
        for op in ["validate", "apply"] {
            for create_only in [false, true] {
                for hidden in [false, true] {
                    let t = Temp::new();
                    let mut s = scoped_action_schema();
                    if create_only {
                        s["action_types"]["upsert_widget"]["rules"][0] =
                            json!({"create_object":"widget","set":{"name":"$title"}});
                    }
                    t.install(s);
                    let widget = json!({"object_type":"widget","namespace":task()["namespace"],"native_key":"occupied"});
                    if hidden {
                        put(
                            &t,
                            widget,
                            &[("tenant", "blocked")],
                            json!({"name":"hidden"}),
                            NOW + 10,
                            false,
                        );
                    }
                    let before = t.state();
                    let req = json!({"action_type":"upsert_widget","parameters":{"spec":{"object_type":"widget","namespace":task()["namespace"],"native_key":"occupied"},"title":"created"},"request_id":"occupancy"});
                    let line =
                        ont::__with_snapshot_bounds(1, 1, || t.action_line(mcp, op, req, NOW));
                    let answer: Value = serde_json::from_str(&line).unwrap();
                    if hidden {
                        assert_eq!(
                            answer["code"],
                            if create_only {
                                "revision_conflict"
                            } else {
                                "rule_reference_unavailable"
                            },
                            "{answer}"
                        );
                        assert_eq!(t.state(), before);
                        assert!(t.logs().is_empty());
                    } else if op == "validate" {
                        assert_eq!(answer["result"]["valid"], true, "{answer}");
                    } else {
                        // No readable parameter supplies the required scope keys.
                        assert_eq!(answer["code"], "schema_violation", "{answer}");
                        assert_eq!(t.state(), before);
                    }
                }
            }
        }
    }
}

#[test]
fn present_parameter_presence_and_discovery_cli_and_mcp() {
    // spec: specs/ont/action.md#R76
    // spec: specs/ont/action.md#R80
    // spec: specs/ont/action.md#R82
    for mcp in [false, true] {
        for required in [false, true] {
            let t = Temp::new();
            let mut s = scoped_action_schema();
            s["action_types"]["probe_present"] = json!({
                "parameters":{"note":{"type":{"ref":"note"},"required":required}},
                "submission_criteria":[{"code":"supply_note","message":"Supply note.","all":[{"present":"$note"}]}]
            });
            s["grants"][0]["actions"]
                .as_array_mut()
                .unwrap()
                .push(json!("probe_present"));
            t.install(s.clone());
            let note =
                json!({"object_type":"note","namespace":task()["namespace"],"native_key":"target"});
            for state in [
                "omitted",
                "null",
                "live",
                "missing",
                "retracted",
                "unreadable",
            ] {
                if required && matches!(state, "omitted" | "null") {
                    continue;
                }
                let mut id = note.clone();
                id["native_key"] = json!(state);
                if matches!(state, "live" | "retracted" | "unreadable") {
                    put(
                        &t,
                        id.clone(),
                        &[(
                            "tenant",
                            if state == "unreadable" {
                                "blocked"
                            } else {
                                "allowed"
                            },
                        )],
                        json!({"title":"source","task":task()}),
                        NOW + 10,
                        false,
                    );
                    if state == "retracted" {
                        put(
                            &t,
                            id.clone(),
                            &[("tenant", "allowed")],
                            json!({}),
                            NOW + 11,
                            true,
                        );
                    }
                }
                let params = match state {
                    "omitted" => json!({}),
                    "null" => json!({"note":null}),
                    _ => json!({"note":id}),
                };
                let req =
                    json!({"action_type":"probe_present","parameters":params,"request_id":state});
                let before = t.logs().len();
                let preview =
                    ont::__with_snapshot_bounds(1, 1, || t.call(mcp, "validate", req.clone(), NOW));
                assert_eq!(
                    preview["result"]["valid"],
                    !matches!(state, "omitted" | "null"),
                    "{preview}"
                );
                assert_eq!(preview["result"]["basis"], json!([]));
                let applied = ont::__with_snapshot_bounds(1, 1, || t.call(mcp, "apply", req, NOW));
                if matches!(state, "omitted" | "null") {
                    assert_eq!(applied["code"], "submission_criteria", "{applied}");
                    assert_eq!(applied["failed"], json!(["supply_note"]));
                    assert_eq!(t.logs().len(), before);
                } else {
                    assert_eq!(applied["result"]["outcome"], "applied", "{applied}");
                }
            }
            let listed = t.call(mcp, "list", json!({}), NOW);
            let described = t.cli(&["describe"], json!({"action_type":"probe_present"}), NOW);
            for actions in [
                &listed["result"]["actions"],
                &described["result"]["action_types"],
            ] {
                let a = actions
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|a| a["name"] == "probe_present")
                    .unwrap();
                assert_eq!(
                    a["criteria"],
                    s["action_types"]["probe_present"]["submission_criteria"]
                );
            }
        }
    }
}

#[test]
fn present_predecessor_self_reference_validate_apply_cli_and_mcp() {
    // spec: specs/ont/action.md#R71
    // spec: specs/ont/action.md#R81
    for mcp in [false, true] {
        for state in ["omitted", "new_self", "existing_self", "another"] {
            let t = Temp::new();
            let mut s = schema();
            s["object_types"]["note"]["primary_key"] = json!({"from":"/native_key"});
            s["action_types"]["record_memory"] = json!({
                "parameters":{"record":{"type":{"ref":"note"},"required":true},"supersedes":{"type":{"ref":"note"}}},
                "submission_criteria":[{"code":"self_predecessor","message":"Choose another predecessor.","none":[{"all":[{"present":"$supersedes"},{"eq":["$record","$supersedes"]}]}]}],
                "rules":[{"create_or_modify_object":"note","set":{"title":"recorded"}}]
            });
            // This scenario exercises only record_memory; other fixture actions
            // create notes with action-id keys and do not declare a pointer source.
            let action = s["action_types"]["record_memory"].clone();
            s["action_types"] = json!({"record_memory":action});
            s["grants"][0]["actions"] = json!(["record_memory"]);
            t.install(s);
            let record =
                json!({"object_type":"note","namespace":task()["namespace"],"native_key":"record"});
            if state == "existing_self" {
                put(
                    &t,
                    record.clone(),
                    &[],
                    json!({"title":"existing"}),
                    NOW + 10,
                    false,
                );
            }
            let mut params = json!({"record":record});
            if state != "omitted" {
                let mut predecessor = record.clone();
                if state == "another" {
                    predecessor["native_key"] = json!("another");
                }
                params["supersedes"] = predecessor;
            }
            let req = json!({"action_type":"record_memory","parameters":params,"request_id":state});
            let before = t.state();
            let preview = t.call(mcp, "validate", req.clone(), NOW);
            let valid = matches!(state, "omitted" | "another");
            assert_eq!(preview["result"]["valid"], valid, "{state}: {preview}");
            assert_eq!(preview["result"]["criteria"][0]["passed"], valid);
            assert_eq!(t.state(), before);
            let applied = t.call(mcp, "apply", req, NOW);
            if valid {
                assert_eq!(applied["result"]["outcome"], "applied", "{applied}");
                assert_eq!(applied["result"]["edits"][0]["id"], record);
                assert_eq!(t.fields(&record)["title"]["value"], "recorded");
            } else {
                assert_eq!(applied["code"], "submission_criteria", "{applied}");
                assert_eq!(applied["failed"], json!(["self_predecessor"]));
                assert_eq!(t.state(), before);
                assert!(t.logs().is_empty());
            }
        }
    }
}

#[test]
fn present_property_value_states_and_ordered_guard_cli_and_mcp() {
    // spec: specs/ont/action.md#R77
    // spec: specs/ont/action.md#R71
    use ont_core::{Change, Knowledge};
    for mcp in [false, true] {
        for state in [
            "omitted",
            "retracted",
            "absent",
            "value",
            "missing",
            "null",
            "blank",
            "unknown",
            "not_performed",
        ] {
            let t = Temp::new();
            let mut s = scoped_action_schema();
            s["action_types"]["property_present"] = json!({
                "parameters":{"note":{"type":{"ref":"note"}}},
                "submission_criteria":[{"code":"task_value","message":"Supply task value.","all":[{"present":"$note.task"},{"eq":["$note.task",task()]}]}]
            });
            s["grants"][0]["actions"]
                .as_array_mut()
                .unwrap()
                .push(json!("property_present"));
            t.install(s);
            let id =
                json!({"object_type":"note","namespace":task()["namespace"],"native_key":"target"});
            if state != "omitted" {
                put(
                    &t,
                    id.clone(),
                    &[("tenant", "allowed")],
                    if state == "retracted" {
                        json!({"title":"source", "task":task()})
                    } else {
                        json!({"title":"source"})
                    },
                    NOW + 10,
                    false,
                );
                if state == "retracted" {
                    put(
                        &t,
                        id.clone(),
                        &[("tenant", "allowed")],
                        json!({}),
                        NOW + 10,
                        true,
                    );
                }
                if !matches!(state, "absent" | "retracted") {
                    let parsed_id: ont_core::Id = serde_json::from_value(id.clone()).unwrap();
                    let (_, scope, mut observation) = t.head_obs(&parsed_id).unwrap();
                    observation.supersedes = Some(observation.revision.clone());
                    observation.revision.push_str("-state");
                    observation.change = Change::Update;
                    observation.fields.insert(
                        "task".into(),
                        match state {
                            "value" => Knowledge::Value(task()),
                            "missing" => Knowledge::Missing,
                            "null" => Knowledge::Null,
                            "blank" => Knowledge::Blank,
                            "unknown" => Knowledge::Unknown,
                            "not_performed" => Knowledge::NotPerformed,
                            _ => unreachable!(),
                        },
                    );
                    let mut store = ont_sql::Store::open(&t.store()).unwrap();
                    store
                        .write("work", |w| {
                            w.append(&ont_sql::Edit {
                                object_type: parsed_id.object_type,
                                key: parsed_id.native_key,
                                scope,
                                observation,
                                ingested_at: NOW,
                            })
                            .map(|_| ())
                        })
                        .unwrap();
                }
            }
            let params = if state == "omitted" {
                json!({})
            } else {
                json!({"note":id})
            };
            let req =
                json!({"action_type":"property_present","parameters":params,"request_id":state});
            let preview = t.call(mcp, "validate", req.clone(), NOW);
            if state == "retracted" {
                assert_eq!(preview["code"], "rule_reference_unavailable");
                assert_eq!(
                    t.call(mcp, "apply", req, NOW)["code"],
                    "rule_reference_unavailable"
                );
                continue;
            }
            assert_eq!(
                preview["result"]["valid"],
                state == "value",
                "{state}: {preview}"
            );
            let applied = t.call(mcp, "apply", req, NOW);
            if state == "value" {
                assert_eq!(applied["result"]["outcome"], "applied", "{applied}");
            } else {
                assert_eq!(applied["code"], "submission_criteria", "{applied}");
                assert_eq!(applied["failed"], json!(["task_value"]));
            }
        }
    }
}

#[test]
fn present_schema_operands_and_unsupported_positions_are_located_invalid_rule() {
    // spec: specs/ont/action.md#R80
    // spec: specs/ont/action.md#R81
    let t = Temp::new();
    for operand in [
        json!("$missing"),
        json!("$source.missing"),
        json!("$label.title"),
        json!("source"),
        json!("$now"),
        json!(42),
    ] {
        let mut s = schema();
        s["action_types"]["copy_note"]["submission_criteria"] =
            json!([{"code":"present","message":"Present.","all":[{"present":operand}]}]);
        t.refuses_schema(
            s,
            "invalid_rule",
            "/action_types/copy_note/submission_criteria/0/all/0/present",
        );
    }
    for pointer in [
        "/action_types/copy_note/rules/0/present",
        "/action_types/copy_note/submission_criteria/0/present",
    ] {
        let mut s = schema();
        s["action_types"]["copy_note"]["submission_criteria"] =
            json!([{"code":"present","message":"Present.","all":[]}]);
        let (parent, _) = pointer.rsplit_once('/').unwrap();
        s.pointer_mut(parent).unwrap()["present"] = json!("$source");
        t.refuses_schema(s, "invalid_rule", pointer);
    }
    // A property form still requires the same grant as every other explicit read.
    let mut s = schema();
    s["action_types"]["copy_note"]["submission_criteria"] =
        json!([{"code":"present","message":"Present.","all":[{"present":"$source.title"}]}]);
    s["grants"][0]["read"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "note");
    t.refuses_schema(
        s,
        "reference_read_forbidden",
        "/action_types/copy_note/submission_criteria/0/all/0/present",
    );
}

#[test]
fn present_nested_groups_and_linked_where_cli_and_mcp() {
    // spec: specs/ont/action.md#R6
    // spec: specs/ont/action.md#R81
    for mcp in [false, true] {
        for outer in ["all", "any", "none"] {
            for inner in ["all", "any", "none"] {
                for supplied in [false, true] {
                    let t = Temp::new();
                    let mut s = schema();
                    s["action_types"]["nested_present"] = json!({
                        "parameters":{"task":{"type":{"ref":"task"},"required":true},"note":{"type":{"ref":"note"}},"guard":{"type":"string"}},
                        "submission_criteria":[{"code":"nested","message":"Nested presence.",outer:[{"linked":{"from":"$task","link":"notes","where":{inner:[{"none":[{"none":[{"all":[{"present":"$guard"},{"present":"$note.task"},{"eq":["title","source"]}]}]}]}]}}}]}]
                    });
                    s["grants"][0]["actions"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!("nested_present"));
                    t.install(s);
                    put(
                        &t,
                        task(),
                        &[],
                        json!({"directory":"/synthetic/task","state_sha256":"abc","checkpoint_line":"synthetic"}),
                        NOW + 10,
                        false,
                    );
                    let note = json!({"object_type":"note","namespace":task()["namespace"],"native_key":"candidate"});
                    put(
                        &t,
                        note.clone(),
                        &[],
                        json!({"title":"source","task":task()}),
                        NOW + 10,
                        false,
                    );
                    let mut params = json!({"task":task()});
                    if supplied {
                        params["note"] = note;
                        params["guard"] = json!("");
                    }
                    let req = json!({"action_type":"nested_present","parameters":params,"request_id":"nested"});
                    let valid = supplied ^ (inner == "none") ^ (outer == "none");
                    let preview = t.call(mcp, "validate", req.clone(), NOW);
                    assert_eq!(
                        preview["result"]["valid"], valid,
                        "{outer} {inner} {supplied}: {preview}"
                    );
                    let applied = t.call(mcp, "apply", req, NOW);
                    if valid {
                        assert_eq!(applied["result"]["outcome"], "applied", "{applied}");
                    } else {
                        assert_eq!(applied["code"], "submission_criteria", "{applied}");
                    }
                }
            }
        }
    }
}

#[test]
fn present_keeps_unrelated_rule_free_of_parameter_reads_and_checks_stale_value_state() {
    for mcp in [false, true] {
        let t = Temp::new();
        let mut s = schema();
        s["action_types"]["bare_present_create"] = json!({
            "parameters":{"note":{"type":{"ref":"note"},"required":true}},
            "submission_criteria":[{"code":"present","message":"Supply note.","all":[{"present":"$note"}]}],
            "rules":[{"create_object":"tag","set":{"label":"created"}}]
        });
        s["action_types"]["stale_present"] = json!({
            "parameters":{"note":{"type":{"ref":"note"},"required":true}},
            "submission_criteria":[{"code":"present","message":"Supply task.","all":[{"present":"$note.task"}]}]
        });
        s["grants"][0]["actions"]
            .as_array_mut()
            .unwrap()
            .extend([json!("bare_present_create"), json!("stale_present")]);
        t.install(s);
        put(
            &t,
            task(),
            &[],
            json!({"directory":"/synthetic/task","state_sha256":"abc","checkpoint_line":"synthetic"}),
            NOW + 10,
            false,
        );
        let note =
            json!({"object_type":"note","namespace":task()["namespace"],"native_key":"source"});
        put(
            &t,
            note.clone(),
            &[],
            json!({"title":"source","task":task()}),
            NOW - 1,
            false,
        );
        for (action, bound) in [("bare_present_create", 1), ("stale_present", 2)] {
            let req = json!({"action_type":action,"parameters":{"note":note},"request_id":action});
            let preview =
                ont::__with_snapshot_bounds(1, bound, || t.call(mcp, "validate", req.clone(), NOW));
            assert_eq!(preview["result"]["valid"], true, "{preview}");
            assert_eq!(
                preview["result"]["basis"].as_array().unwrap().len(),
                usize::from(action == "stale_present")
            );
            let applied = ont::__with_snapshot_bounds(1, bound, || t.call(mcp, "apply", req, NOW));
            assert_eq!(applied["result"]["outcome"], "applied", "{applied}");
        }
    }
}

fn pointer_key_schema() -> Value {
    let mut s = schema();
    // Keep other action contracts intact: this new type has only this action.
    s["object_types"]["record"] = json!({"owner":"ontology","primary_key":{"from":"/native_key"},"properties":{"title":{"type":"string","required":true}}});
    s["action_types"]["write_record"] = json!({
        "parameters":{"z_record":{"type":{"ref":"record"},"required":true},"a_other":{"type":{"ref":"record"}}},
        "rules":[{"create_or_modify_object":"record","set":{"title":"written"}}]
    });
    for field in ["read", "derive"] {
        s["grants"][0][field]
            .as_array_mut()
            .unwrap()
            .push(json!("record"));
    }
    s["grants"][0]["actions"]
        .as_array_mut()
        .unwrap()
        .push(json!("write_record"));
    s
}

#[test]
fn pointer_create_key_ignores_other_parameter_name() {
    // spec: specs/ont/action.md#R35
    for kind in ["create_object", "create_or_modify_object"] {
        for other_name in ["a_other", "zz_other"] {
            let t = Temp::new();
            let mut s = pointer_key_schema();
            let other = s["action_types"]["write_record"]["parameters"]
                .as_object_mut()
                .unwrap()
                .remove("a_other")
                .unwrap();
            s["action_types"]["write_record"]["parameters"][other_name] = other;
            s["action_types"]["write_record"]["rules"] =
                json!([{kind:"record","set":{"title":"written"}}]);
            t.install(s);
            let target = json!({"object_type":"record","namespace":task()["namespace"],"native_key":"target"});
            let other = json!({"object_type":"record","namespace":task()["namespace"],"native_key":"other"});
            put(
                &t,
                other.clone(),
                &[],
                json!({"title":"untouched"}),
                NOW + 10,
                false,
            );
            let before = t.cli(&["get"], json!({"id":other}), NOW);
            let result = t.call(false, "apply", json!({"action_type":"write_record","parameters":{"z_record":target,other_name:other}}), NOW);
            assert_eq!(result["status"], "ok", "{result}");
            assert_eq!(result["result"]["edits"][0]["id"], target, "{result}");
            assert_eq!(t.fields(&target)["title"]["value"], "written");
            assert_eq!(t.cli(&["get"], json!({"id":other}), NOW), before);
        }
    }
}

#[test]
fn pointer_create_key_schema_refuses_undetermined_parameter() {
    // spec: specs/ont/action.md#R33
    // spec: specs/ont/action.md#R37
    for mode in ["two", "none", "optional_only"] {
        let t = Temp::new();
        let mut s = pointer_key_schema();
        let params = &mut s["action_types"]["write_record"]["parameters"];
        match mode {
            "two" => params["a_other"]["required"] = json!(true),
            "none" => *params = json!({}),
            _ => params["z_record"]["required"] = json!(false),
        }
        let p = t.0.join("ambiguous.json");
        std::fs::write(&p, s.to_string()).unwrap();
        let answer = t.cli(&["schema", "check", p.to_str().unwrap()], json!({}), NOW);
        assert_eq!(answer["status"], "refused", "{mode}: {answer}");
        assert!(
            answer["violations"].as_array().unwrap().contains(
                &json!({"code":"ambiguous_create_key","pointer":"/action_types/write_record"})
            ),
            "{answer}"
        );
    }
}

// Emulate an earlier engine's install: start with a checked store, then replace
// only its install bytes/pin with bytes whose sole violation is the new rule.
// No production unchecked-install API is needed for this synthetic fixture.
fn replace_installed_schema(t: &Temp, s: &Value) {
    let bytes = serde_json::to_vec(s).unwrap();
    let sha = format!("{:x}", Sha256::digest(&bytes));
    let db = rusqlite::Connection::open(t.db()).unwrap();
    assert_eq!(
        db.execute(
            "UPDATE schema_installs SET bytes=?1,sha256=?2 WHERE version=?3",
            rusqlite::params![bytes, sha, s["version"].as_u64().unwrap()],
        )
        .unwrap(),
        1
    );
}

#[test]
fn installed_ambiguous_key_preserves_store_and_allows_repair() {
    // spec: specs/ont/action.md#R40
    // spec: specs/ont/action.md#R41
    // spec: specs/ont/action.md#R42
    // spec: specs/ont/action.md#R43
    let t = Temp::new();
    let mut s = pointer_key_schema();
    s["action_types"]["write_record"]["parameters"]["a_spec"] =
        json!({"type":{"ref":"record"},"required":false});
    s["object_types"]["record"]["properties"]["parent"] = json!({"type":{"ref":"record"}});
    s["link_types"]["record_parent"] = json!({"from":"record","via":"parent","to":"record","cardinality":"many_to_one","names":{"forward":"parent","reverse":"children"}});
    s["views"]["records"] = json!({"object_type":"record","columns":[{"header":"Title","property":"title"}],"order":[{"property":"$key","direction":"asc"}]});
    s["action_types"]["seed_record"] = json!({
        "parameters":{"spec":{"type":{"ref":"record"},"required":true}},
        "rules":[{"create_object":"record","set":{"title":"seed"}}]
    });
    s["grants"][0]["actions"]
        .as_array_mut()
        .unwrap()
        .push(json!("seed_record"));
    t.install(s.clone());
    let id = json!({"object_type":"record","namespace":task()["namespace"],"native_key":"X"});
    assert_eq!(
        t.call(
            false,
            "apply",
            json!({"action_type":"seed_record","parameters":{"spec":id}}),
            NOW
        )["status"],
        "ok"
    );
    let before = t.cli(&["get"], json!({"id":id}), NOW)["result"]["objects"][0]["head"].clone();
    assert!(before.is_string());
    s["action_types"]["write_record"]["parameters"]["a_spec"]["required"] = json!(true);
    assert_eq!(
        Schema::parse(s.to_string().as_bytes())
            .unwrap()
            .check(&BTreeSet::new())
            .iter()
            .map(|v| (v.code, v.pointer.as_str()))
            .collect::<Vec<_>>(),
        vec![("ambiguous_create_key", "/action_types/write_record")]
    );
    replace_installed_schema(&t, &s);

    // Read availability includes readers that traverse references and views.
    for (cmd, body) in [
        (vec!["describe"], json!({})),
        (vec!["get"], json!({"id":id})),
        (vec!["search"], json!({"object_type":"record"})),
        (
            vec!["around"],
            json!({"from":{"object_type":"record"},"path":["parent"]}),
        ),
        (
            vec!["aggregate"],
            json!({"object_type":"record","metrics":["count"]}),
        ),
        (vec!["render"], json!({"view":"records"})),
        (vec!["action", "list", "--full"], json!({})),
        (vec!["backup"], json!({})),
    ] {
        let answer = t.cli(&cmd, body, NOW);
        assert_eq!(answer["status"], "ok", "{cmd:?}: {answer}");
    }
    let after = t.cli(&["get"], json!({"id":id}), NOW)["result"].clone();
    assert_eq!(after["objects"][0]["head"], before);
    assert_eq!(t.fields(&id)["title"]["value"], "seed");
    assert_eq!(
        t.call(
            false,
            "apply",
            json!({"action_type":"seed_record","parameters":{"spec":{"object_type":"record","namespace":task()["namespace"],"native_key":"Y"}}}),
            NOW
        )["status"],
        "ok"
    );
    for mcp in [false, true] {
        for op in ["validate", "apply"] {
            let heads = t.cli(&["search"], json!({"object_type":"record"}), NOW);
            let before = t.state();
            let answer = t.call(mcp, op, json!({"action_type":"write_record","parameters":{"z_record":id,"a_spec":id},"request_id":"ambiguous"}), NOW);
            assert_eq!(answer["status"], "refused", "{answer}");
            assert_eq!(answer["code"], "ambiguous_create_key", "{answer}");
            assert_eq!(answer["pointer"], "/action_types/write_record", "{answer}");
            assert_eq!(
                t.cli(&["search"], json!({"object_type":"record"}), NOW),
                heads
            );
            assert_eq!(t.state(), before);
        }
    }
    let p = t.0.join("legacy.json");
    std::fs::write(&p, s.to_string()).unwrap();
    for op in ["check", "install"] {
        let answer = t.cli(&["schema", op, p.to_str().unwrap()], json!({}), NOW);
        assert_eq!(answer["status"], "refused", "{answer}");
        assert!(
            answer["violations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["code"] == "ambiguous_create_key"),
            "{answer}"
        );
    }
    // A different violation must still block opening, even beside ambiguity.
    let mut broken = s.clone();
    broken["action_types"]["write_record"]["rules"][0]["set"]["missing"] = json!("bad");
    replace_installed_schema(&t, &broken);
    let refused = t.cli(&["describe"], json!({}), NOW);
    assert_eq!(
        refused["violations"][0]["code"], "unknown_property",
        "{refused}"
    );
    replace_installed_schema(&t, &s);
    s["version"] = json!(2);
    s["action_types"]["write_record"]["parameters"]["a_spec"]["required"] = json!(false);
    t.install(s);
    assert_eq!(
        t.cli(&["get"], json!({"id":id}), NOW)["result"]["objects"][0]["head"],
        before
    );
    let result = t.call(
        false,
        "apply",
        json!({"action_type":"write_record","parameters":{"z_record":id,"a_spec":id}}),
        NOW,
    );
    assert_eq!(result["status"], "ok", "{result}");
    assert_eq!(result["result"]["edits"][0]["id"], id);
}

#[test]
fn pointer_create_key_reference_cannot_supply_custom_member() {
    let t = Temp::new();
    let mut s = pointer_key_schema();
    s["object_types"]["record"]["primary_key"]["from"] = json!("/key");
    s["action_types"]["write_record"]["parameters"] = json!({
        "a_spec":{"type":{"struct":{"key":"string"}},"required":false},
        "z_record":{"type":{"ref":"record"},"required":true}
    });
    t.refuses_schema(
        s.clone(),
        "ambiguous_create_key",
        "/action_types/write_record",
    );
    // Struct keys are no longer admitted, even if required.
    s["action_types"]["write_record"]["parameters"]["a_spec"]["required"] = json!(true);
    t.refuses_schema(s, "ambiguous_create_key", "/action_types/write_record");
}
