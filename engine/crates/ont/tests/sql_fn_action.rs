//! Function values in actions (`specs/ont/fn.md` R35 to R39,
//! `specs/ont/action-sql.md` R22 to R27, `specs/ont/read-sql.md` R34): the
//! synthetic domain `desk` of the schema `desk-act.json`, written by the
//! tests into temporary directories. The SQL store is made by
//! `ont_sql::Store::install_schema`, the present store by `ont schema
//! install`; the commands run in process.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_core::schema::{ActionType, function_call};
use ont_sql::rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const NOW: u64 = 1_000_000;

/// The schema `desk-act.json`.
const DESK_ACT: &str = r#"{"format":"ontology-schema/v1","domain":"desk","version":1,"namespace":{"instance":"test","account":"root"},"object_types":{"desk_task":{"owner":"ontology","primary_key":{"from":"$action_id"},"properties":{"title":{"type":"string","required":true},"minutes":{"type":"integer","required":true},"due":{"type":"timestamp","required":true}}},"desk_note":{"owner":"ontology","primary_key":{"from":"$action_id"},"properties":{"total":{"type":"integer","required":true}}}},"action_types":{"create_task":{"parameters":{"title":{"type":"string","required":true},"minutes":{"type":"integer","required":true},"due":{"type":"timestamp","required":true}},"rules":[{"create_object":"desk_task","set":{"title":"$title","minutes":"$minutes","due":"$due"}}]},"bump_and_note":{"parameters":{"task":{"type":{"ref":"desk_task"},"required":true},"minutes":{"type":"integer","required":true}},"submission_criteria":[{"code":"under_budget","message":"The total stays under the budget.","all":[{"lt":[{"fn":"total_minutes","args":{}},1000]}]}],"rules":[{"modify_object":"desk_task","set":{"minutes":"$minutes"}},{"create_object":"desk_note","set":{"total":{"fn":"total_minutes","args":{}}}}]},"note_total":{"parameters":{},"rules":[{"create_object":"desk_note","set":{"total":{"fn":"total_minutes"}}}]},"note_if_none_due":{"parameters":{"since":{"type":"timestamp","required":true}},"submission_criteria":[{"code":"none_due","message":"No task is due.","all":[{"eq":[{"fn":"open_tasks","args":{"since":"$since"}},[]]}]}],"rules":[{"create_object":"desk_note","set":{"total":{"fn":"total_minutes","args":{}}}}]},"note_if_titled":{"parameters":{},"submission_criteria":[{"code":"titled","message":"A task has a title.","all":[{"ne":[{"fn":"titles"},[]]}]}],"rules":[{"create_object":"desk_note","set":{"total":{"fn":"total_minutes"}}}]}},"functions":{"open_tasks":{"kind":"sql","description":"Tasks due at or after a time, oldest first.","parameters":{"since":{"type":"timestamp","required":true},"word":{"type":"string","required":false}},"returns":{"array":{"struct":{"key":"string","title":"string","late_minutes":"integer","day":"date"}}},"sql":"SELECT _key AS key, upper(title) AS title, ont_minutes(due, :now) AS late_minutes, ont_day(due) AS day FROM object_desk_task WHERE due >= :since AND (:word IS NULL OR instr(title, :word) > 0) ORDER BY due, _key LIMIT 100","answer_bytes":65536},"total_minutes":{"kind":"sql","parameters":{},"returns":"integer","sql":"SELECT coalesce(sum(minutes), 0) FROM object_desk_task","answer_bytes":64},"titles":{"kind":"sql","parameters":{},"returns":{"array":"string"},"sql":"SELECT title FROM object_desk_task ORDER BY _key","answer_bytes":1048576}},"grants":[{"principal":"agent","scope":{},"read":["desk_task","desk_note"],"derive":[],"actions":["create_task","bump_and_note","note_total","note_if_none_due","note_if_titled"],"functions":["open_tasks","titles","total_minutes"]}]}"#;

fn desk_act() -> Value {
    serde_json::from_str(DESK_ACT).unwrap()
}
/// `desk-act-base.json`: no function declared and none granted, so the
/// domain is not role-checked; its function values name no function.
fn desk_act_base() -> Value {
    let mut s = desk_act();
    s["functions"] = json!({});
    s["grants"][0]["functions"] = json!([]);
    s
}
/// The text of a function of `desk-act.json`.
fn sql_of(name: &str) -> String {
    desk_act()["functions"][name]["sql"]
        .as_str()
        .unwrap()
        .to_string()
}
/// `schema` with the action type `name` added and granted.
fn with_action(schema: &mut Value, name: &str, action: Value) {
    schema["action_types"][name] = action;
    schema["grants"][0]["actions"]
        .as_array_mut()
        .unwrap()
        .push(json!(name));
}
/// `schema` with the function `name` added and granted.
fn with_function(schema: &mut Value, name: &str, function: Value) {
    schema["functions"][name] = function;
    schema["grants"][0]["functions"]
        .as_array_mut()
        .unwrap()
        .push(json!(name));
}
fn sql_function(returns: Value, sql: &str) -> Value {
    json!({"kind":"sql","parameters":{},"returns":returns,"sql":sql,"answer_bytes":64})
}
fn sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
/// The entry of one run (`action-sql.md` R24); `args` is the canonical JSON
/// of the checked arguments.
fn entry(function: &str, args: &str, action_seq: Value, answer: &Value) -> Value {
    let text = answer.to_string();
    let mut e = json!({"function":function,"text_sha256":sha256(&sql_of(function)),
        "parameters_sha256":sha256(args),"now":NOW,"action_seq":action_seq,
        "answer_sha256":sha256(&text)});
    if text.len() <= 8192 {
        e["answer"] = answer.clone();
    }
    e
}
fn task_id(key: &str) -> Value {
    json!({"object_type":"desk_task","namespace":{"instance":"test","account":"root"},"native_key":key})
}

/// A temporary root: a present store `p/store.sqlite` and an SQL store `s/`.
struct T(PathBuf);
impl Drop for T {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl T {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ont-sql-fn-action-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("p")).unwrap();
        std::fs::create_dir_all(root.join("s")).unwrap();
        T(root)
    }
    /// A store pair with `schema` installed in the SQL store.
    fn sql_with(schema: &Value) -> Self {
        let t = Self::new();
        t.install_sql(schema);
        t
    }
    fn store(&self) -> PathBuf {
        self.0.join("p").join("store.sqlite")
    }
    fn dir(&self) -> PathBuf {
        self.0.join("s")
    }
    fn install_sql(&self, schema: &Value) {
        ont_sql::Store::open(&self.dir())
            .unwrap()
            .install_schema(
                schema.to_string().as_bytes(),
                &ont_sql::Install {
                    installed_at: 1,
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
    }
    /// `ont schema install` of `schema` in the present store.
    fn install_present(&self, schema: &Value) -> (i32, Value) {
        let file = self.0.join("schema.json");
        std::fs::write(&file, schema.to_string()).unwrap();
        self.run(
            false,
            &["schema", "install", file.to_str().unwrap()],
            &json!({}),
        )
    }
    /// `ont schema check` of `schema`.
    fn check(&self, schema: &Value) -> (i32, Value) {
        let file = self.0.join("check.json");
        std::fs::write(&file, schema.to_string()).unwrap();
        self.run(
            false,
            &["schema", "check", file.to_str().unwrap()],
            &json!({}),
        )
    }
    fn run(&self, sql: bool, args: &[&str], body: &Value) -> (i32, Value) {
        let (option, path) = if sql {
            ("--sql-store", self.dir())
        } else {
            ("--store", self.store())
        };
        let mut a: Vec<String> = vec![
            option.into(),
            path.display().to_string(),
            "--now".into(),
            NOW.to_string(),
        ];
        a.extend(args.iter().map(|s| s.to_string()));
        let out = ont::run(&a, body.to_string().as_bytes(), 0, 0);
        let v = serde_json::from_str(out.stdout.trim())
            .unwrap_or_else(|_| panic!("{} {}", out.stdout, out.stderr));
        (out.code, v)
    }
    fn apply(&self, action_type: &str, parameters: Value) -> (i32, Value) {
        self.run(
            true,
            &["action", "apply"],
            &json!({"action_type":action_type,"parameters":parameters}),
        )
    }
    fn validate(&self, action_type: &str, parameters: Value) -> (i32, Value) {
        self.run(
            true,
            &["action", "validate"],
            &json!({"action_type":action_type,"parameters":parameters}),
        )
    }
    fn batch(&self, items: &[(&str, Value)]) -> (i32, Value) {
        let actions: Vec<Value> = items
            .iter()
            .enumerate()
            .map(
                |(i, (t, p))| json!({"action_type":t,"parameters":p,"request_id":format!("i-{i}")}),
            )
            .collect();
        self.run(
            true,
            &["action", "batch"],
            &json!({"request_id":"b-1","actions":actions}),
        )
    }
    fn log(&self, body: Value) -> Vec<Value> {
        let (code, out) = self.run(true, &["log"], &body);
        assert_eq!(code, 0, "{out}");
        out["result"]["rows"].as_array().unwrap().clone()
    }
    /// One task, created by `action apply` of `create_task`; its key.
    fn create_task(&self, title: &str, minutes: i64, due: i64) -> String {
        let (code, out) = self.run(
            true,
            &["action", "apply"],
            &json!({"action_type":"create_task",
                "parameters":{"title":title,"minutes":minutes,"due":due},
                "request_id":format!("r-{}", title.chars().filter(char::is_ascii_alphanumeric).take(12).collect::<String>())}),
        );
        assert_eq!(code, 0, "{out}");
        out["result"]["action_id"].as_str().unwrap().to_string()
    }
    fn file(&self) -> Connection {
        Connection::open_with_flags(
            self.dir().join("desk.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }
    /// Every `action_log` row, in `seq` order.
    fn rows(&self) -> Vec<Value> {
        let file = self.file();
        let mut stmt = file
            .prepare("SELECT seq,action_id,action_type,basis,edits,outcome,code,functions FROM action_log ORDER BY seq")
            .unwrap();
        let text = |s: String| -> Value { serde_json::from_str(&s).unwrap() };
        stmt.query_map([], |r| {
            Ok(json!({
                "seq": r.get::<_, i64>(0)?,
                "action_id": r.get::<_, Option<String>>(1)?,
                "action_type": r.get::<_, String>(2)?,
                "basis": text(r.get(3)?),
                "edits": text(r.get(4)?),
                "outcome": r.get::<_, String>(5)?,
                "code": r.get::<_, Option<String>>(6)?,
                "functions": text(r.get(7)?),
            }))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }
    fn last_row(&self) -> Value {
        self.rows().pop().unwrap()
    }
    fn fn_calls(&self) -> i64 {
        self.file()
            .query_row("SELECT count(*) FROM fn_calls", [], |r| r.get(0))
            .unwrap()
    }
    /// `total` of each note, by key.
    fn notes(&self) -> BTreeMap<String, i64> {
        let file = self.file();
        let mut stmt = file
            .prepare("SELECT _key, total FROM object_desk_note")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

/// A refusal of exit 2 with `code`.
fn refused(answer: &(i32, Value), code: &str) -> Value {
    let (exit, body) = answer;
    assert_eq!(*exit, 2, "{body}");
    assert_eq!(body["status"], "refused", "{body}");
    assert_eq!(body["code"], code, "{body}");
    body.clone()
}
/// The result of an answer of exit 0.
fn result(answer: &(i32, Value)) -> Value {
    let (exit, body) = answer;
    assert_eq!(*exit, 0, "{body}");
    body["result"].clone()
}
/// The diagnostics of a refused schema, `(code, pointer)` sorted, each kept.
fn faults(answer: &(i32, Value)) -> Vec<(String, String)> {
    let body = refused(answer, "schema_violation");
    let mut out: Vec<(String, String)> = body["violations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["code"].as_str().unwrap().to_string(),
                v["pointer"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    out.sort();
    out
}
fn fault(code: &str, pointer: &str) -> (String, String) {
    (code.to_string(), pointer.to_string())
}

#[test]
fn schema_check_takes_function_values() {
    // spec: specs/ont/fn.md#R35
    let t = T::new();
    let (code, body) = t.check(&desk_act());
    assert_eq!(code, 0, "{body}");
    assert_eq!(body["clean"], true, "{body}");
    // Both cores install it.
    assert_eq!(t.install_present(&desk_act()).0, 0);
    t.install_sql(&desk_act());
    // The form: `fn` a string, `args` absent or an object, no other member.
    let bare = json!({"fn":"titles"});
    let call = function_call(&bare).unwrap();
    assert_eq!((call.function, call.args), ("titles", None));
    let value = json!({"fn":"open_tasks","args":{"since":"$since"}});
    let call = function_call(&value).unwrap();
    assert_eq!(call.args.unwrap()["since"], "$since");
    for literal in [
        json!({"fn":3}),
        json!({"fn":"titles","args":[]}),
        json!({"fn":"titles","extra":1}),
        json!({"args":{}}),
        json!("titles"),
    ] {
        assert!(function_call(&literal).is_none(), "{literal}");
    }
    // The names an action type's function values call, in first-use order.
    let names = |name: &str| -> Vec<String> {
        let at: ActionType =
            serde_json::from_value(desk_act()["action_types"][name].clone()).unwrap();
        at.function_names()
            .into_iter()
            .map(str::to_string)
            .collect()
    };
    assert_eq!(names("create_task"), Vec::<String>::new());
    assert_eq!(names("bump_and_note"), ["total_minutes"]);
    assert_eq!(names("note_if_none_due"), ["open_tasks", "total_minutes"]);
    assert_eq!(names("note_if_titled"), ["titles", "total_minutes"]);
    // Never inside `linked`; depth first through `any`; rules by member name.
    let at: ActionType = serde_json::from_value(json!({"parameters":{},
        "submission_criteria":[{"code":"c","message":"m","all":[
            {"linked":{"from":"$t","link":"l","where":{"all":[{"eq":[{"fn":"inner"},1]}]}}},
            {"any":[{"none":[{"eq":[{"fn":"deep"},1]}]},{"eq":[{"fn":"later"},1]}]},
            {"eq":[1,{"fn":"second"}]}]}],
        "rules":[{"create_object":"x","set":{"b":{"fn":"b"},"a":{"fn":"a"},"c":{"fn":"deep"}}}]}))
    .unwrap();
    assert_eq!(at.function_names(), ["deep", "later", "a", "b"]);
}

#[test]
fn function_value_faults_are_refused_at_their_pointer() {
    // spec: specs/ont/fn.md#R36
    let t = T::new();
    // `desk-act-base.json` installed on the base; its function values
    // name no declared function now.
    let base = faults(&t.check(&desk_act_base()));
    let f = |p: &str| fault("invalid_function_call", &format!("/action_types/{p}"));
    let mut want = vec![
        f("bump_and_note/submission_criteria/0/all/0/lt/0"),
        f("bump_and_note/rules/1/set/total"),
        f("note_total/rules/0/set/total"),
        f("note_if_none_due/submission_criteria/0/all/0/eq/0"),
        f("note_if_none_due/rules/0/set/total"),
        f("note_if_titled/submission_criteria/0/all/0/ne/0"),
        f("note_if_titled/rules/0/set/total"),
    ];
    want.sort();
    assert_eq!(base, want);
    refused(&t.install_present(&desk_act_base()), "schema_violation");

    // Each fault of one function value, one action type each.
    let mut schema = desk_act();
    schema["object_types"]["desk_note"]["properties"]["task"] =
        json!({"type":{"ref":"desk_task"},"required":false});
    schema["link_types"] = json!({"note_task":{"from":"desk_note","via":"task","to":"desk_task",
        "cardinality":"many_to_one","names":{"forward":"note_task","reverse":"notes"}}});
    with_function(
        &mut schema,
        "minutes_since",
        json!({"kind":"sql","parameters":{"since":{"type":"timestamp","required":true}},
            "returns":"integer","answer_bytes":64,
            "sql":"SELECT coalesce(sum(minutes), 0) FROM object_desk_task WHERE due >= :since"}),
    );
    let note = json!([{"create_object":"desk_note","set":{"total":0}}]);
    let criterion = |condition: Value| -> Value {
        json!({"parameters":{"since":{"type":"timestamp","required":true},
                "task":{"type":{"ref":"desk_task"},"required":true}},
            "submission_criteria":[{"code":"c","message":"m","all":[condition]}],
            "rules":note})
    };
    let setting = |value: Value, optional: bool| -> Value {
        json!({"parameters":{"since":{"type":"timestamp","required":!optional}},
            "rules":[{"create_object":"desk_note","set":{"total":value}}]})
    };
    let cases = [
        (
            "f_member",
            criterion(json!({"any":[{"lt":[{"fn":"total_minutes","extra":1},1000]}]})),
        ),
        ("f_fn_type", criterion(json!({"eq":[{"fn":3},[]]}))),
        (
            "f_args_type",
            criterion(json!({"eq":[{"fn":"titles","args":[]},[]]})),
        ),
        ("f_unknown", setting(json!({"fn":"nope"}), false)),
        (
            "f_args",
            criterion(json!({"eq":[{"fn":"open_tasks","args":{"word":"x","other":1}},[]]})),
        ),
        ("f_returns", setting(json!({"fn":"titles"}), false)),
        ("f_operand1", criterion(json!({"eq":[[],{"fn":"titles"}]}))),
        (
            "f_linked",
            criterion(json!({"linked":{"from":"$task","link":"notes",
                "where":{"all":[{"eq":[{"fn":"total_minutes"},0]}]}}})),
        ),
        (
            "f_now",
            criterion(json!({"lt":[{"fn":"total_minutes","args":{"x":"$nope"}},"$now"]})),
        ),
        (
            "f_arg_now",
            criterion(json!({"eq":[{"fn":"open_tasks","args":{"since":"$now"}},[]]})),
        ),
        (
            "f_arg_undeclared",
            criterion(json!({"eq":[{"fn":"open_tasks","args":{"since":"$nope"}},[]]})),
        ),
        (
            "f_optional",
            setting(
                json!({"fn":"minutes_since","args":{"since":"$since"}}),
                true,
            ),
        ),
        (
            "f_optional_criterion",
            json!({"parameters":{"since":{"type":"timestamp","required":false}},
                "submission_criteria":[{"code":"c","message":"m",
                    "all":[{"eq":[{"fn":"minutes_since","args":{"since":"$since"}},0]}]}],
                "rules":note}),
        ),
    ];
    for (name, action) in &cases {
        with_action(&mut schema, name, action.clone());
    }
    let c =
        |name: &str, rest: &str| format!("/action_types/{name}/submission_criteria/0/all/0/{rest}");
    let r = |name: &str| format!("/action_types/{name}/rules/0/set/total");
    let call = "invalid_function_call";
    let mut want = vec![
        fault(call, &c("f_member", "any/0/lt/0")),
        fault(call, &c("f_fn_type", "eq/0")),
        fault(call, &c("f_args_type", "eq/0")),
        fault(call, &r("f_unknown")),
        // An undeclared argument, then the missing required `since`.
        fault(call, &c("f_args", "eq/0")),
        fault(call, &c("f_args", "eq/0")),
        fault(call, &r("f_returns")),
        fault(call, &c("f_operand1", "eq/1")),
        fault(call, &c("f_linked", "linked/where/all/0/eq/0")),
        // Against `$now`: nothing else is checked there.
        fault("invalid_criterion", &c("f_now", "lt/0")),
        fault("unknown_parameter", &c("f_arg_now", "eq/0/args/since")),
        fault(
            "unknown_parameter",
            &c("f_arg_undeclared", "eq/0/args/since"),
        ),
        // action.md R66 for an argument of a create rule's required property.
        fault("invalid_rule", &format!("{}/args/since", r("f_optional"))),
    ];
    want.sort();
    assert_eq!(faults(&t.check(&schema)), want);
    // A store whose installed schema holds one is refused at install.
    refused(&t.install_present(&schema), "schema_violation");
}

#[test]
fn program_function_in_an_action_is_refused() {
    // spec: specs/ont/fn.md#R37
    let t = T::new();
    let mut schema = desk_act();
    schema["functions"]["total_minutes"] = json!({"parameters":{},"program":"/bin/true",
        "answer_bytes":64,"timeout_ms":1000});
    let f = |p: &str| fault("invalid_function_call", &format!("/action_types/{p}"));
    let mut want = vec![
        f("bump_and_note/submission_criteria/0/all/0/lt/0"),
        f("bump_and_note/rules/1/set/total"),
        f("note_total/rules/0/set/total"),
        f("note_if_none_due/rules/0/set/total"),
        f("note_if_titled/rules/0/set/total"),
    ];
    want.sort();
    assert_eq!(faults(&t.check(&schema)), want);
    // Neither core installs it.
    refused(&t.install_present(&schema), "schema_violation");
    let installed = ont_sql::Store::open(&t.dir()).unwrap().install_schema(
        schema.to_string().as_bytes(),
        &ont_sql::Install {
            installed_at: 1,
            ..ont_sql::Install::default()
        },
    );
    let refusal = installed.unwrap_err();
    assert!(
        refusal
            .violations
            .iter()
            .any(|v| v.code == "invalid_function_call"),
        "{refusal:?}"
    );
}

#[test]
fn ungranted_function_refuses_validate_apply_and_batch_item() {
    // spec: specs/ont/fn.md#R38
    let mut schema = desk_act();
    schema["grants"][0]["functions"] = json!(["open_tasks", "total_minutes"]);
    let t = T::sql_with(&schema);
    t.create_task("Alpha", 10, 2_000_000);
    let rows = t.rows().len();
    let not_granted = |answer: &(i32, Value)| {
        let body = refused(answer, "not_granted");
        assert_eq!(body["function"], "titles", "{body}");
        body
    };
    not_granted(&t.validate("note_if_titled", json!({})));
    not_granted(&t.apply("note_if_titled", json!({})));
    let body = not_granted(&t.batch(&[
        (
            "create_task",
            json!({"title":"Beta","minutes":5,"due":2_000_000}),
        ),
        ("note_if_titled", json!({})),
    ]));
    assert_eq!(body["item"], 1, "{body}");
    // Nothing ran and nothing applied: three refused rows without entries.
    let after = t.rows();
    assert_eq!(after.len(), rows + 3);
    for row in &after[rows..] {
        assert_eq!(row["outcome"], "refused");
        assert_eq!(row["code"], "not_granted");
        assert_eq!(row["functions"], json!([]));
    }
    assert_eq!(t.fn_calls(), 0);
    // Granted functions run.
    assert_eq!(result(&t.validate("note_total", json!({})))["valid"], true);
    // The present core checks the grant first too.
    assert_eq!(t.install_present(&schema).0, 0);
    let body = refused(
        &t.run(
            false,
            &["action", "validate"],
            &json!({"action_type":"note_if_titled","parameters":{}}),
        ),
        "not_granted",
    );
    assert_eq!(body["function"], "titles");
    // Outside a role-checked domain no function grant is checked.
    let mut open = desk_act();
    open["grants"][0]["functions"] = json!([]);
    let t = T::sql_with(&open);
    let r = result(&t.validate("note_if_titled", json!({})));
    assert_eq!(r["valid"], false, "{r}");
    assert_eq!(r["functions"][0]["function"], "titles", "{r}");
}

#[test]
fn present_core_refuses_a_function_backed_action() {
    // spec: specs/ont/fn.md#R39
    let t = T::new();
    assert_eq!(t.install_present(&desk_act()).0, 0);
    let present = |op: &str, action_type: &str, parameters: Value| {
        t.run(
            false,
            &["action", op],
            &json!({"action_type":action_type,"parameters":parameters}),
        )
    };
    let unsupported = |answer: &(i32, Value), function: &str| {
        let body = refused(answer, "function_kind_unsupported");
        assert_eq!(body["kind"], "sql", "{body}");
        assert_eq!(body["function"], function, "{body}");
    };
    unsupported(
        &present("validate", "note_total", json!({})),
        "total_minutes",
    );
    // Before the parameters: missing ones are not reached.
    unsupported(
        &present("validate", "bump_and_note", json!({})),
        "total_minutes",
    );
    unsupported(
        &present("validate", "note_if_none_due", json!({"since":"soon"})),
        "open_tasks",
    );
    let refusals = ont::log::refusals_path(&t.store());
    assert!(!refusals.exists());
    unsupported(&present("apply", "note_total", json!({})), "total_minutes");
    // The apply is recorded as every refusal after the action type was found.
    let text = std::fs::read_to_string(&refusals).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 1, "{text}");
    assert_eq!(lines[0]["code"], "function_kind_unsupported");
    assert_eq!(lines[0]["action_type"], "note_total");
    assert!(lines[0].get("functions").is_none());
    // An action type without a function value answers as before.
    let applied = result(&present(
        "apply",
        "create_task",
        json!({"title":"Alpha","minutes":10,"due":2_000_000}),
    ));
    assert_eq!(applied["outcome"], "applied");
    // MCP answers the same.
    let mut server = ont::mcp::Server::new(
        ont::mcp::Config {
            store: t.store(),
            now: Some(NOW),
            client: "test".into(),
            read_only: false,
        },
        &ont::cli::execute,
    );
    let response = server
        .handle_line(
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"ont_action_validate",
                    "arguments":{"action_type":"note_total","parameters":{}}}})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
    assert_eq!(response["result"]["isError"], true, "{response}");
    let text: Value =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text["code"], "function_kind_unsupported", "{text}");
}

#[test]
fn criterion_and_rule_call_functions_in_the_transaction() {
    // spec: specs/ont/action-sql.md#R22
    let t = T::sql_with(&desk_act());
    // No task: the criterion holds, the rule writes the answer.
    let first = result(&t.apply("note_if_none_due", json!({"since":0})));
    let note = first["action_id"].as_str().unwrap();
    assert_eq!(t.notes()[note], 0);
    let key = t.create_task("Alpha", 10, 2_000_000);
    // A task due: the criterion fails on the answer.
    let body = refused(
        &t.apply("note_if_none_due", json!({"since":0})),
        "submission_criteria",
    );
    assert_eq!(body["failed"], json!(["none_due"]));
    let row = t.last_row();
    assert_eq!(row["code"], "submission_criteria");
    // Only the criterion ran (the rules run when it passes).
    let functions = row["functions"].as_array().unwrap();
    assert_eq!(functions.len(), 1, "{row}");
    assert_eq!(functions[0]["function"], "open_tasks");
    assert_eq!(functions[0]["answer"][0]["key"], key.as_str());
    assert_eq!(functions[0]["answer"][0]["title"], "ALPHA");
    let later = result(&t.apply("note_if_none_due", json!({"since":3_000_000})));
    assert_eq!(t.notes()[later["action_id"].as_str().unwrap()], 10);
    // A call inside an action appends no fn_calls row.
    assert_eq!(t.fn_calls(), 0);

    // Decimal order (action.md R111), an argument of none, a null answer.
    let mut schema = desk_act();
    with_function(
        &mut schema,
        "nine",
        sql_function(json!("decimal"), "SELECT '9'"),
    );
    with_function(
        &mut schema,
        "nothing",
        sql_function(json!("integer"), "SELECT NULL"),
    );
    let total = json!([{"create_object":"desk_note","set":{"total":{"fn":"total_minutes"}}}]);
    with_action(
        &mut schema,
        "under_ten",
        json!({"parameters":{},"submission_criteria":[
            {"code":"under_ten","message":"m","all":[{"lt":[{"fn":"nine"},"10"]}]},
            {"code":"nine_in","message":"m","all":[{"in":[{"fn":"nine"},["9.0"]]}]}],
            "rules":total}),
    );
    with_action(
        &mut schema,
        "maybe_none_due",
        json!({"parameters":{"since":{"type":"timestamp","required":false}},
            "submission_criteria":[{"code":"none_due","message":"m",
                "all":[{"eq":[{"fn":"open_tasks","args":{"since":"$since"}},[]]}]}],
            "rules":total}),
    );
    with_action(
        &mut schema,
        "note_nothing",
        json!({"parameters":{},"rules":[{"create_object":"desk_note","set":{"total":{"fn":"nothing"}}}]}),
    );
    let t = T::sql_with(&schema);
    let r = result(&t.validate("under_ten", json!({})));
    assert_eq!(r["valid"], true, "{r}");
    // One run of `nine` for both criteria, then the rule's.
    let names: Vec<&str> = r["functions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["function"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["nine", "total_minutes"]);
    refused(
        &t.validate("maybe_none_due", json!({})),
        "criterion_not_evaluable",
    );
    assert_eq!(
        result(&t.validate("maybe_none_due", json!({"since":0})))["valid"],
        true
    );
    let body = refused(
        &t.apply("note_nothing", json!({})),
        "function_answer_invalid",
    );
    assert_eq!(body["function"], "nothing", "{body}");
    assert!(t.notes().is_empty());

    // The action id, basis and edits are those of the answer as a literal.
    let mut literal = desk_act();
    literal["action_types"]["note_total"]["rules"][0]["set"]["total"] = json!(10);
    let a = T::sql_with(&desk_act());
    let b = T::sql_with(&literal);
    for s in [&a, &b] {
        s.create_task("Alpha", 10, 2_000_000);
    }
    let from_fn = result(&a.apply("note_total", json!({})));
    let from_literal = result(&b.apply("note_total", json!({})));
    assert_eq!(from_fn, from_literal);
    assert_eq!(a.notes(), b.notes());
    let strip = |mut row: Value| {
        row.as_object_mut().unwrap().remove("functions");
        row
    };
    assert_eq!(strip(a.last_row()), strip(b.last_row()));
    assert_eq!(b.last_row()["functions"], json!([]));
    assert_eq!(a.last_row()["functions"][0]["answer"], 10);
}

#[test]
fn equal_calls_run_once_in_first_use_order() {
    // spec: specs/ont/action-sql.md#R23
    let t = T::sql_with(&desk_act());
    result(&t.apply("note_if_none_due", json!({"since":0})));
    assert_eq!(
        t.last_row()["functions"],
        json!([
            entry("open_tasks", r#"{"since":0}"#, Value::Null, &json!([])),
            entry("total_minutes", "{}", Value::Null, &json!(0)),
        ])
    );
    // The criterion's and the rule's equal calls run once.
    let key = t.create_task("Alpha", 10, 2_000_000);
    let seq = t.last_row()["seq"].clone();
    result(&t.apply("bump_and_note", json!({"task":task_id(&key),"minutes":20})));
    assert_eq!(
        t.last_row()["functions"],
        json!([entry("total_minutes", "{}", seq, &json!(10))])
    );
}

#[test]
fn applied_row_names_each_function_and_its_answer() {
    // spec: specs/ont/action-sql.md#R24
    // spec: specs/ont/read-sql.md#R34
    let t = T::sql_with(&desk_act());
    for (i, letter) in ["a", "b", "c"].iter().enumerate() {
        t.create_task(&letter.repeat(3000), 10 * (i as i64 + 1), 2_000_000);
    }
    let seq = t.last_row()["seq"].clone();
    let applied = result(&t.apply("note_if_titled", json!({})));
    let action_id = applied["action_id"].as_str().unwrap();
    // The answer of `titles` is above 8,192 bytes: its digest only.
    let file = t.file();
    let mut stmt = file
        .prepare("SELECT title FROM object_desk_task ORDER BY _key")
        .unwrap();
    let titles: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let titles = json!(titles);
    assert!(titles.to_string().len() > 8192);
    let row = t.last_row();
    assert_eq!(row["action_id"], action_id);
    let want = json!([
        entry("titles", "{}", seq.clone(), &titles),
        entry("total_minutes", "{}", seq, &json!(60)),
    ]);
    assert!(want[0].get("answer").is_none());
    assert_eq!(row["functions"], want);
    // `log` by the action id returns the row with its `functions`.
    let rows = t.log(json!({"action_id":action_id}));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["action_id"], action_id);
    assert_eq!(rows[0]["functions"], want);
}

#[test]
fn failed_call_refuses_the_action_with_its_code() {
    // spec: specs/ont/action-sql.md#R25
    // spec: specs/ont/action-sql.md#R10
    let mut schema = desk_act();
    schema["functions"]["titles"]["answer_bytes"] = json!(16);
    let t = T::sql_with(&schema);
    t.create_task("Alpha long title", 10, 2_000_000);
    let body = refused(
        &t.apply("note_if_titled", json!({})),
        "function_answer_too_large",
    );
    assert_eq!(body["function"], "titles", "{body}");
    assert_eq!(body["answer_bytes"], 16, "{body}");
    // The refused row holds no entry of the refusing run.
    let row = t.last_row();
    assert_eq!(
        (&row["outcome"], &row["code"], &row["functions"]),
        (
            &json!("refused"),
            &json!("function_answer_too_large"),
            &json!([])
        )
    );

    // A run answered before the refusal: its entry is in the refused row of
    // an apply, of a validate and of a batch item.
    let mut schema = desk_act();
    schema["functions"]["total_minutes"]["answer_bytes"] = json!(1);
    let t = T::sql_with(&schema);
    t.create_task("Alpha", 10, 2_000_000);
    let seq = t.last_row()["seq"].clone();
    let too_large = |answer: &(i32, Value)| {
        let body = refused(answer, "function_answer_too_large");
        assert_eq!(body["function"], "total_minutes", "{body}");
        body
    };
    too_large(&t.apply("note_if_titled", json!({})));
    let row = t.last_row();
    assert_eq!(row["basis"], json!([]));
    assert_eq!(
        row["functions"],
        json!([entry("titles", "{}", seq.clone(), &json!(["Alpha"]))])
    );
    too_large(&t.validate("note_if_titled", json!({})));
    let row = t.last_row();
    assert_eq!(row["basis"], json!({"op":"validate_action"}));
    assert_eq!(
        row["functions"],
        json!([entry("titles", "{}", seq.clone(), &json!(["Alpha"]))])
    );
    let body = too_large(&t.batch(&[
        (
            "create_task",
            json!({"title":"Beta","minutes":5,"due":2_000_000}),
        ),
        ("note_if_titled", json!({})),
    ]));
    assert_eq!(body["item"], 1);
    let row = t.last_row();
    assert_eq!(row["basis"], json!({"op":"apply_batch","item":1}));
    // Item 1 read item 0's task; the batch is rolled back.
    let functions = row["functions"].as_array().unwrap();
    assert_eq!(functions.len(), 1, "{row}");
    assert_eq!(functions[0]["function"], "titles");
    assert_eq!(functions[0]["answer"].as_array().unwrap().len(), 2);
    // Read inside the batch's transaction: item 0's applied row counts.
    assert!(functions[0]["action_seq"].as_i64().unwrap() > seq.as_i64().unwrap());
    let applied: Vec<Value> = t
        .rows()
        .into_iter()
        .filter(|r| r["outcome"] == "applied")
        .collect();
    assert_eq!(applied.len(), 1);
    assert_eq!(t.fn_calls(), 0);
}

#[test]
fn validate_runs_functions_in_its_snapshot() {
    // spec: specs/ont/action-sql.md#R26
    let t = T::sql_with(&desk_act());
    let key = t.create_task("Alpha", 10, 2_000_000);
    t.create_task("Beta", 20, 2_000_000);
    let rows = t.rows();
    let seq = rows.last().unwrap()["seq"].clone();
    let r = result(&t.validate("bump_and_note", json!({"task":task_id(&key),"minutes":500})));
    assert_eq!(r["valid"], true, "{r}");
    assert_eq!(
        r["functions"],
        json!([entry("total_minutes", "{}", seq, &json!(30))])
    );
    assert_eq!(r["edits"].as_array().unwrap().len(), 2, "{r}");
    // Nothing written for the calls, no row for a valid validate.
    assert_eq!(t.rows(), rows);
    assert_eq!(t.fn_calls(), 0);
    // Without a run the result is as before.
    let r = result(&t.validate(
        "create_task",
        json!({"title":"Gamma","minutes":1,"due":2_000_000}),
    ));
    assert!(r.get("functions").is_none(), "{r}");
}

#[test]
fn rules_read_the_state_before_the_edits_and_a_later_item_reads_them() {
    // spec: specs/ont/action-sql.md#R27
    let t = T::sql_with(&desk_act());
    let key = t.create_task("Ten", 10, 2_000_000);
    t.create_task("Twenty", 20, 2_000_000);
    let seq = t.last_row()["seq"].clone();
    // The criterion and rule 1 share one run, before rule 0's edit.
    let applied = result(&t.apply("bump_and_note", json!({"task":task_id(&key),"minutes":500})));
    let first = applied["action_id"].as_str().unwrap().to_string();
    assert_eq!(t.notes()[&first], 30);
    let row = t.last_row();
    assert_eq!(
        row["functions"],
        json!([entry("total_minutes", "{}", seq, &json!(30))])
    );
    // A later item of a batch reads the edits of the items before it.
    let batch = result(&t.batch(&[
        ("bump_and_note", json!({"task":task_id(&key),"minutes":700})),
        ("note_total", json!({})),
    ]));
    let items = batch["items"].as_array().unwrap();
    let ids: Vec<&str> = items
        .iter()
        .map(|i| i["action_id"].as_str().unwrap())
        .collect();
    let notes = t.notes();
    assert_eq!(notes[ids[0]], 520);
    assert_eq!(notes[ids[1]], 720);
    let rows = t.rows();
    let item = |id: &str| rows.iter().find(|r| r["action_id"] == id).unwrap().clone();
    let (zero, one) = (item(ids[0]), item(ids[1]));
    assert_eq!(zero["functions"][0]["action_seq"], row["seq"]);
    assert_eq!(zero["functions"][0]["answer"], 520);
    assert_eq!(one["functions"][0]["action_seq"], zero["seq"]);
    assert_eq!(one["functions"][0]["answer"], 720);
}

#[test]
fn log_row_holds_functions_only_when_not_empty() {
    // spec: specs/ont/read-sql.md#R34
    let t = T::sql_with(&desk_act());
    let task = t.create_task("Alpha", 10, 2_000_000);
    let note = result(&t.apply("note_total", json!({})));
    let rows = t.log(json!({}));
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["action_id"], note["action_id"]);
    assert_eq!(
        rows[0]["functions"],
        json!([entry(
            "total_minutes",
            "{}",
            t.rows()[0]["seq"].clone(),
            &json!(10)
        )])
    );
    assert_eq!(rows[1]["action_id"], task.as_str());
    assert!(rows[1].get("functions").is_none(), "{}", rows[1]);
    let by_id = t.log(json!({"action_id":task}));
    assert!(by_id[0].get("functions").is_none());
    // With `basis` the members are the rest as before.
    let with_basis = t.log(json!({"basis":true}));
    assert!(with_basis[0]["functions"].is_array());
    assert!(with_basis[1].get("functions").is_none());
}
