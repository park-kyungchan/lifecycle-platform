//! Roles on the second store core (`specs/ont/read-sql.md` R35 to R38,
//! `fn.md` R40, `log.md` R33, `mcp.md` R21, R22, `serve.md` R16, R17,
//! `action.md` R119): the synthetic domains `desk`, `vault` and `shop`, in
//! temporary directories only.
//!
//! A role is claimed by `ONT_ROLE` only in a child: the test binary re-run
//! with the variable (never `set_var`), its calls in process (`ont::run`
//! with uid 0 passed, `ont::mcp::serve_sql`), so the tests hold where the
//! test user is not root. `ont serve`'s role is its header, so its tests run
//! in the test process.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont::principal::EngineIdentity;
use ont::serve::{Config, PeerIdentityResolver, serve_listener, serve_listener_sql};
use ont_sql::rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const NOW: u64 = 1_000_000;
/// The root of the parent's fixture, given to a child.
const ROOT_ENV: &str = "ONT_SQL_ROLES_ROOT";
/// The part of a test a child runs.
const STEP_ENV: &str = "ONT_SQL_ROLES_STEP";

/// A temporary root with an SQL store directory `s` and a present store
/// `p/store.sqlite`. A child borrows its parent's root and removes nothing.
struct Temp {
    root: PathBuf,
    owned: bool,
}
impl Temp {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ont-roles-{tag}-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("s")).unwrap();
        std::fs::create_dir_all(root.join("p")).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { root, owned: true }
    }
    /// In a child: the parent's root and the step to run.
    fn child() -> Option<(Self, String)> {
        let root = std::env::var_os(ROOT_ENV)?;
        let step = std::env::var(STEP_ENV).ok()?;
        Some((
            Self {
                root: PathBuf::from(root),
                owned: false,
            },
            step,
        ))
    }
    fn dir(&self) -> PathBuf {
        self.root.join("s")
    }
    fn store(&self) -> PathBuf {
        self.root.join("p").join("store.sqlite")
    }
    fn file(&self, domain: &str) -> PathBuf {
        self.dir().join(format!("{domain}.sqlite"))
    }
    /// `DIR/roles.json` with `mode`.
    fn roles_mode(&self, text: &str, mode: u32) {
        let path = self.dir().join("roles.json");
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    /// The page's roles file, mode 0644.
    fn roles(&self) {
        self.roles_mode(&roles_text(), 0o644);
    }
    fn remove_roles(&self) {
        std::fs::remove_file(self.dir().join("roles.json")).unwrap();
    }
    /// Run `step` of the test `name` in a child, with `ONT_ROLE` set to
    /// `role` or absent; the child must pass.
    fn rerun(&self, name: &str, step: &str, role: Option<&str>) {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", name, "--nocapture", "--test-threads", "1"])
            .env(ROOT_ENV, &self.root)
            .env(STEP_ENV, step)
            .env_remove("ONT_ROLE")
            .env_remove("ONT_AGENT")
            .env_remove("ONT_FN_READ_ONLY");
        if let Some(role) = role {
            command.env("ONT_ROLE", role);
        }
        let output = command.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed;"),
            "{name} {step} {role:?}\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        if self.owned {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// The real uid, read from the kernel.
fn kernel_uid() -> String {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = text.lines().find(|l| l.starts_with("Uid:")).unwrap();
    line.split_whitespace().nth(1).unwrap().to_string()
}
fn roles_text() -> String {
    json!({"principals":{
        format!("uid:{}", kernel_uid()):["clerk","keeper","lead"],
        "ts:peer@test":["keeper","lead"]
    }})
    .to_string()
}

fn desk() -> Value {
    json!({"format":"ontology-schema/v1","domain":"desk","version":1,
        "namespace":{"instance":"test","account":"root"},
        "object_types":{
            "desk_task":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"title":{"type":"string","required":true}}},
            "desk_note":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"text":{"type":"string","required":true}}}},
        "action_types":{
            "create_task":{"parameters":{"title":{"type":"string","required":true}},
                "rules":[{"create_object":"desk_task","set":{"title":"$title"}}]},
            "create_note":{"parameters":{"text":{"type":"string","required":true}},
                "rules":[{"create_object":"desk_note","set":{"text":"$text"}}]}},
        "functions":{
            "task_count":{"kind":"sql","parameters":{},"returns":"integer",
                "sql":"SELECT count(*) FROM object_desk_task","answer_bytes":64},
            "note_count":{"kind":"sql","parameters":{},"returns":"integer",
                "sql":"SELECT count(*) FROM object_desk_note","answer_bytes":64}},
        "grants":[
            {"principal":"agent","scope":{},"read":["desk_task"],"derive":["desk_task"],"actions":[]},
            {"principal":"agent","scope":{},"role":"lead","read":["desk_note","desk_task"],"derive":[],
                "actions":["create_note","create_task"],"functions":["note_count","task_count"]},
            {"principal":"agent","scope":{},"role":"clerk","read":[],"derive":[],
                "actions":["create_task"],"functions":["note_count","task_count"]}]})
}
fn vault() -> Value {
    json!({"format":"ontology-schema/v1","domain":"vault","version":1,
        "namespace":{"instance":"test","account":"root"},
        "object_types":{
            "vault_memo":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"body":{"type":"string","required":true}}}},
        "action_types":{
            "create_memo":{"parameters":{"body":{"type":"string","required":true}},
                "rules":[{"create_object":"vault_memo","set":{"body":"$body"}}]}},
        "functions":{
            "memo_count":{"kind":"sql","parameters":{},"returns":"integer",
                "sql":"SELECT count(*) FROM object_vault_memo","answer_bytes":64}},
        "grants":[
            {"principal":"agent","scope":{},"role":"keeper","read":["vault_memo"],"derive":["vault_memo"],
                "actions":["create_memo"],"functions":["memo_count"]}]})
}
fn shop() -> Value {
    json!({"format":"ontology-schema/v1","domain":"shop","version":1,
        "namespace":{"instance":"test","account":"root"},
        "object_types":{
            "shop_item":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"name":{"type":"string","required":true}}}},
        "action_types":{
            "create_item":{"parameters":{"name":{"type":"string","required":true}},
                "rules":[{"create_object":"shop_item","set":{"name":"$name"}}]}},
        "views":{"shop_items":{"object_type":"shop_item",
            "order":[{"property":"name","direction":"asc"}],
            "columns":[{"header":"Name","property":"name"}]}},
        "grants":[
            {"principal":"agent","scope":{},"read":["shop_item"],"derive":["shop_item"],"actions":[]},
            {"principal":"agent","scope":{},"role":"lead","read":["shop_item"],"derive":[],"actions":["create_item"]},
            {"principal":"agent","scope":{},"role":"clerk","read":[],"derive":[],"actions":[]}]})
}

/// `schema` installed into the SQL store, as `tests/sql_action.rs` does.
fn install(t: &Temp, schema: &Value) {
    ont_sql::Store::open(&t.dir())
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

/// `ont` in process with uid 0 passed: (exit, standard output as JSON).
fn ont(args: &[String], stdin: &Value) -> (i32, Value) {
    let out = ont::run(args, stdin.to_string().as_bytes(), 0, 0);
    let value = serde_json::from_str(&out.stdout)
        .unwrap_or_else(|_| panic!("stdout {:?} stderr {:?}", out.stdout, out.stderr));
    (out.code, value)
}
fn on(option: &str, at: &Path, args: &[&str], stdin: &Value) -> (i32, Value) {
    let mut all = vec![
        option.to_string(),
        at.display().to_string(),
        "--now".to_string(),
        NOW.to_string(),
    ];
    all.extend(args.iter().map(|s| s.to_string()));
    ont(&all, stdin)
}
/// A command on the second store core.
fn sql(t: &Temp, args: &[&str], stdin: &Value) -> (i32, Value) {
    on("--sql-store", &t.dir(), args, stdin)
}
/// One apply on the second core claiming `role` in its body.
fn apply(t: &Temp, action: &str, parameters: Value, role: &str, request_id: &str) {
    let body =
        json!({"action_type":action,"parameters":parameters,"role":role,"request_id":request_id});
    let (code, out) = sql(t, &["action", "apply"], &body);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["result"]["outcome"], "applied", "{out}");
}

/// `desk` and `vault` with the roles file, a task and a note applied by
/// `lead` and a memo by `keeper`.
fn desk_vault(tag: &str) -> Temp {
    let t = Temp::new(tag);
    install(&t, &desk());
    install(&t, &vault());
    t.roles();
    apply(&t, "create_task", json!({"title":"Plan"}), "lead", "r-task");
    apply(
        &t,
        "create_note",
        json!({"text":"Remember"}),
        "lead",
        "r-note",
    );
    apply(
        &t,
        "create_memo",
        json!({"body":"Secret"}),
        "keeper",
        "r-memo",
    );
    t
}

/// The key of the one head of `object_type` in `domain`'s file.
fn key_of(t: &Temp, domain: &str, object_type: &str) -> String {
    let c = Connection::open_with_flags(t.file(domain), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    c.query_row(&format!("SELECT _key FROM object_{object_type}"), [], |r| {
        r.get(0)
    })
    .unwrap()
}
fn id(object_type: &str, key: &str) -> Value {
    json!({"object_type":object_type,"namespace":{"instance":"test","account":"root"},"native_key":key})
}
/// The `(function, code)` of each `fn_calls` row of `domain`'s file.
fn fn_calls(t: &Temp, domain: &str) -> Vec<(String, Option<String>)> {
    let c = Connection::open_with_flags(t.file(domain), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = c
        .prepare("SELECT function, code FROM fn_calls ORDER BY seq")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}
/// The `(action_type, outcome, code)` of each `action_log` row.
fn action_rows(t: &Temp, domain: &str) -> Vec<(String, String, Option<String>)> {
    let c = Connection::open_with_flags(t.file(domain), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = c
        .prepare("SELECT action_type, outcome, code FROM action_log ORDER BY seq")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// A refusal of the read commands' shape.
fn refused(answer: &(i32, Value), code: &str) -> Value {
    let (exit, body) = answer;
    assert_eq!(*exit, 2, "{body}");
    assert_eq!(body["status"], "refused", "{body}");
    assert_eq!(body["code"], code, "{body}");
    body.clone()
}
fn answered(answer: &(i32, Value)) -> Value {
    let (exit, body) = answer;
    assert_eq!(*exit, 0, "{body}");
    body.clone()
}
/// The `native_key`s of a search answer's objects.
fn found(answer: &Value) -> Vec<String> {
    answer["result"]["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"]["native_key"].as_str().unwrap().to_string())
        .collect()
}
/// The `name`s of a list in an answer's result.
fn names(list: &Value) -> Vec<String> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_string())
        .collect()
}

/// One MCP session on the second core with the server's `ONT_ROLE` of this
/// process: the answers of `calls`, each `(isError, text as JSON)`.
fn mcp(t: &Temp, calls: &[(&str, Value)]) -> Vec<(bool, Value)> {
    let input: String = calls
        .iter()
        .enumerate()
        .map(|(i, (name, arguments))| {
            json!({"jsonrpc":"2.0","id":i + 1,"method":"tools/call",
                "params":{"name":name,"arguments":arguments}})
            .to_string()
                + "\n"
        })
        .collect();
    let mut out = Vec::new();
    ont::mcp::serve_sql(
        &mcp_config(t),
        &t.dir(),
        std::io::Cursor::new(input.into_bytes()),
        &mut out,
    )
    .unwrap();
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| tool_result(&serde_json::from_str(line).unwrap()))
        .collect()
}
fn mcp_config(t: &Temp) -> ont::mcp::Config {
    ont::mcp::Config {
        store: t.store(),
        now: Some(NOW),
        client: "test".to_string(),
        read_only: false,
    }
}
/// `(isError, text as JSON)` of one JSON-RPC tool result.
fn tool_result(response: &Value) -> (bool, Value) {
    let result = &response["result"];
    let text = result["content"][0]["text"].as_str().unwrap();
    (
        result["isError"].as_bool().unwrap(),
        serde_json::from_str(text).unwrap(),
    )
}

#[test]
fn a_read_by_a_role_without_a_grant_is_refused_by_the_command() {
    // spec: specs/ont/read-sql.md#R35
    // spec: specs/ont/read-sql.md#R36
    // spec: specs/ont/action.md#R119
    if let Some((t, step)) = Temp::child() {
        return read_by_the_command(&t, &step);
    }
    let name = "a_read_by_a_role_without_a_grant_is_refused_by_the_command";
    let t = desk_vault("cmd");
    t.rerun(name, "lead", Some("lead"));
    t.rerun(name, "keeper", Some("keeper"));
    t.rerun(name, "nobody", Some("nobody"));
    t.remove_roles();
    t.rerun(name, "absent", Some("lead"));
    t.rerun(name, "none", None);
}

fn read_by_the_command(t: &Temp, step: &str) {
    let memo = id("vault_memo", &key_of(t, "vault", "vault_memo"));
    let search_memo = json!({"object_type":"vault_memo"});
    match step {
        "lead" => {
            // No grant of `lead` in `vault`: its type is unavailable.
            refused(&sql(t, &["search"], &search_memo), "unavailable");
            refused(&sql(t, &["get"], &json!({"id":memo})), "unavailable");
            refused(
                &sql(
                    t,
                    &["aggregate"],
                    &json!({"object_type":"vault_memo","metrics":["count"]}),
                ),
                "unavailable",
            );
            // `desk` is read with `lead`'s grant.
            let notes = answered(&sql(t, &["search"], &json!({"object_type":"desk_note"})));
            assert_eq!(found(&notes).len(), 1, "{notes}");
            // Describe lists the reached domain only, every function of it.
            let described = answered(&sql(t, &["describe"], &json!({})));
            let domains: Vec<&str> = described["result"]["domains"]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| d["domain"].as_str().unwrap())
                .collect();
            assert_eq!(domains, ["desk"], "{described}");
            assert_eq!(
                names(&described["result"]["functions"]),
                ["note_count", "task_count"]
            );
            assert_eq!(
                names(&described["result"]["object_types"]),
                ["desk_note", "desk_task"]
            );
            let unknown = refused(
                &sql(t, &["describe"], &json!({"domain":"vault"})),
                "unknown_domain",
            );
            assert_eq!(unknown["field"], "/domain", "{unknown}");
        }
        "keeper" => {
            let memos = answered(&sql(t, &["search"], &search_memo));
            assert_eq!(found(&memos), [key_of(t, "vault", "vault_memo")]);
            answered(&sql(t, &["get"], &json!({"id":memo})));
        }
        "nobody" => {
            let body = refused(
                &sql(t, &["search"], &json!({"object_type":"desk_task"})),
                "role_not_admitted",
            );
            assert_eq!(body["detail"], "role_not_listed", "{body}");
            assert_eq!(body["field"], "/role", "{body}");
        }
        "absent" => {
            let body = refused(
                &sql(t, &["search"], &json!({"object_type":"desk_task"})),
                "role_not_admitted",
            );
            assert_eq!(body["detail"], "roles_file_absent", "{body}");
        }
        "none" => {
            // No role and no roles file: the grant without a role.
            let tasks = answered(&sql(t, &["search"], &json!({"object_type":"desk_task"})));
            assert_eq!(found(&tasks).len(), 1, "{tasks}");
            refused(&sql(t, &["search"], &search_memo), "unavailable");
            refused(
                &sql(t, &["search"], &json!({"object_type":"desk_note"})),
                "unavailable",
            );
        }
        other => panic!("unknown step {other}"),
    }
}

#[test]
fn describe_log_and_action_list_admit_by_reached_domains() {
    // spec: specs/ont/read-sql.md#R36
    // spec: specs/ont/read-sql.md#R37
    // spec: specs/ont/log.md#R33
    if let Some((t, step)) = Temp::child() {
        return admitted_by_reached_domains(&t, &step);
    }
    let name = "describe_log_and_action_list_admit_by_reached_domains";
    let t = desk_vault("log");
    t.rerun(name, "lead", Some("lead"));
    t.rerun(name, "keeper", Some("keeper"));
    // An applied row whose function runs name `task_count`, which no grant
    // without a role lists (`action-sql.md` R24's entries).
    let row = ont_sql::ActionRow {
        action_id: Some("act-fn-row".into()),
        action_type: "create_task".into(),
        actor: json!({"principal":"agent"}),
        submitted_at: 7,
        parameters: json!({"title":"Counted"}),
        basis: json!([]),
        edits: Vec::new(),
        outcome: "applied".into(),
        code: None,
        failed: None,
        request_id: None,
        elapsed_ms: None,
        functions: vec![json!({"function":"task_count","text_sha256":"0".repeat(64),
            "parameters_sha256":"0".repeat(64),"now":NOW,"action_seq":1,
            "answer_sha256":"0".repeat(64),"answer":1})],
    };
    ont_sql::Store::open(&t.dir())
        .unwrap()
        .write("desk", |w| w.log_action(&row))
        .unwrap();
    t.rerun(name, "none", None);
    t.rerun(name, "clerk", Some("clerk"));
}

fn admitted_by_reached_domains(t: &Temp, step: &str) {
    let log = |t: &Temp| answered(&sql(t, &["log"], &json!({})));
    // The action types of the rows, sorted: rows of two files merge by `seq`.
    let types = |answer: &Value| -> Vec<String> {
        let mut types: Vec<String> = answer["result"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["action_type"].as_str().unwrap().to_string())
            .collect();
        types.sort();
        types
    };
    let ids = |answer: &Value| -> Vec<String> {
        answer["result"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["action_id"].as_str().unwrap().to_string())
            .collect()
    };
    let listed = |t: &Temp| -> Vec<String> {
        let answers = mcp(t, &[("ont_action_list", json!({}))]);
        let (is_error, body) = &answers[0];
        assert!(!is_error, "{body}");
        names(&body["result"]["actions"])
    };
    match step {
        "lead" => {
            // `vault` is not reached: its row is withheld.
            let answer = log(t);
            assert_eq!(types(&answer), ["create_note", "create_task"], "{answer}");
            assert_eq!(answer["result"]["withheld"], 1, "{answer}");
            assert_eq!(listed(t), ["create_note", "create_task"]);
        }
        "keeper" => {
            // `desk` is reached by the grant without a role: its action
            // types by every grant, its edits by the applying reads.
            let answer = log(t);
            assert_eq!(types(&answer), ["create_memo", "create_task"], "{answer}");
            assert_eq!(answer["result"]["withheld"], 1, "{answer}");
            // In domain order, then by name.
            assert_eq!(listed(t), ["create_note", "create_task", "create_memo"]);
            let described = answered(&sql(t, &["describe"], &json!({})));
            assert_eq!(
                names(&described["result"]["object_types"]),
                ["desk_task", "vault_memo"]
            );
            assert_eq!(
                names(&described["result"]["action_types"]),
                ["create_note", "create_task", "create_memo"]
            );
        }
        "none" => {
            let answer = log(t);
            assert!(
                !ids(&answer).contains(&"act-fn-row".to_string()),
                "{answer}"
            );
            assert_eq!(types(&answer), ["create_task"], "{answer}");
            assert_eq!(answer["result"]["withheld"], 3, "{answer}");
        }
        "clerk" => {
            let answer = log(t);
            assert!(ids(&answer).contains(&"act-fn-row".to_string()), "{answer}");
            let row = answer["result"]["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["action_id"] == "act-fn-row")
                .unwrap();
            assert_eq!(row["functions"][0]["function"], "task_count", "{answer}");
            assert_eq!(answer["result"]["withheld"], 2, "{answer}");
        }
        other => panic!("unknown step {other}"),
    }
}

#[test]
fn reads_without_a_role_answer_as_the_present_core() {
    // spec: specs/ont/read-sql.md#R38
    if let Some((t, step)) = Temp::child() {
        assert_eq!(step, "none");
        return same_on_both_cores(&t);
    }
    let t = Temp::new("same");
    // Two SQL store directories with the same schema and actions applied by `lead`.
    let present = t.root.join("p");
    let copy = t.root.join("q");
    std::fs::create_dir_all(&copy).unwrap();
    for dir in [&present, &copy] {
        let roles = dir.join("roles.json");
        std::fs::write(&roles, roles_text()).unwrap();
        std::fs::set_permissions(&roles, std::fs::Permissions::from_mode(0o644)).unwrap();
        let file = t.root.join("shop.json");
        std::fs::write(&file, shop().to_string()).unwrap();
        let (code, out) = on(
            "--store",
            dir,
            &["schema", "install", file.to_str().unwrap()],
            &json!({}),
        );
        assert_eq!(code, 0, "{out}");
        for (name, rid) in [("Pen", "r-pen"), ("Ink", "r-ink")] {
            let body = json!({"action_type":"create_item","parameters":{"name":name},"role":"lead","request_id":rid});
            let (code, out) = on("--store", dir, &["action", "apply"], &body);
            assert_eq!(
                (code, &out["result"]["outcome"]),
                (0, &json!("applied")),
                "{out}"
            );
        }
    }
    t.rerun(
        "reads_without_a_role_answer_as_the_present_core",
        "none",
        None,
    );
}

fn same_on_both_cores(t: &Temp) {
    let present = t.root.join("p");
    let copy = t.root.join("q");
    let both = |args: &[&str], stdin: &Value| -> Value {
        let a = on("--store", &present, args, stdin);
        let b = on("--sql-store", &copy, args, stdin);
        assert_eq!(a, b, "{args:?} {stdin}");
        assert_eq!(a.0, 0, "{args:?} {}", a.1);
        a.1
    };
    let searched = both(&["search"], &json!({"object_type":"shop_item"}));
    assert_eq!(found(&searched).len(), 2, "{searched}");
    let item = searched["result"]["objects"][0]["id"].clone();
    both(&["get"], &json!({"id":item}));
    let counted = both(
        &["aggregate"],
        &json!({"object_type":"shop_item","metrics":["count"]}),
    );
    assert_eq!(counted["result"]["groups"][0]["count"], 2, "{counted}");
    let logged = both(&["log"], &json!({}));
    assert_eq!(logged["result"]["rows"].as_array().unwrap().len(), 2);
    both(&["describe"], &json!({}));
    both(&["render"], &json!({"view":"shop_items"}));
}

#[test]
fn an_sql_function_reads_with_its_callers_role() {
    // spec: specs/ont/fn.md#R40
    if let Some((t, step)) = Temp::child() {
        return function_by_role(&t, &step);
    }
    let name = "an_sql_function_reads_with_its_callers_role";
    let t = desk_vault("fn");
    t.rerun(name, "clerk", Some("clerk"));
    t.rerun(name, "lead", Some("lead"));
    assert!(!t.dir().join("refusals.jsonl").exists());
}

fn function_by_role(t: &Temp, step: &str) {
    let call = |name: &str| sql(t, &["fn", name], &json!({}));
    match step {
        "clerk" => {
            // `clerk` may call `note_count` but reads no `desk_note`.
            let body = refused(&call("note_count"), "not_granted");
            assert_eq!(body["function"], "note_count", "{body}");
            assert_eq!(body["domain"], "desk", "{body}");
            assert_eq!(body["object_type"], "desk_note", "{body}");
            let hint = body["hint"].as_str().unwrap();
            assert!(
                hint.contains("lead") && hint.contains("ONT_ROLE=lead"),
                "{body}"
            );
            assert_eq!(
                fn_calls(t, "desk").last().unwrap(),
                &("note_count".to_string(), Some("not_granted".to_string()))
            );
            let answer = answered(&call("task_count"));
            assert_eq!(answer["answer"], 1, "{answer}");
        }
        "lead" => {
            let answer = answered(&call("note_count"));
            assert_eq!(answer["answer"], 1, "{answer}");
            // Found among every grant (R5), refused by the role's (R21).
            let body = refused(&call("memo_count"), "not_granted");
            assert_eq!(body["domain"], "vault", "{body}");
            assert_eq!(body["function"], "memo_count", "{body}");
            assert!(body.get("object_type").is_none(), "{body}");
            let hint = body["hint"].as_str().unwrap();
            assert!(
                hint.contains("keeper") && hint.contains("ONT_ROLE=keeper"),
                "{body}"
            );
        }
        other => panic!("unknown step {other}"),
    }
}

#[test]
fn an_sql_function_in_an_action_reads_with_the_actions_role() {
    // spec: specs/ont/fn.md#R40
    let t = Temp::new("act");
    let mut schema = desk();
    schema["action_types"]["count_note"] = json!({"parameters":{},
        "submission_criteria":[{"code":"counted","message":"The notes are counted.",
            "all":[{"ge":[{"fn":"note_count"},0]}]}],
        "rules":[{"create_object":"desk_task","set":{"title":"Counted"}}]});
    for grant in schema["grants"].as_array_mut().unwrap() {
        if grant["role"] == "lead" || grant["role"] == "clerk" {
            grant["actions"]
                .as_array_mut()
                .unwrap()
                .push(json!("count_note"));
        }
    }
    install(&t, &schema);
    t.roles();
    let body = |role: &str, rid: &str| json!({"action_type":"count_note","parameters":{},"role":role,"request_id":rid});
    let answer = sql(&t, &["action", "apply"], &body("clerk", "r-clerk"));
    let refusal = refused(&answer, "not_granted");
    assert_eq!(refusal["function"], "note_count", "{refusal}");
    assert_eq!(refusal["object_type"], "desk_note", "{refusal}");
    let hint = refusal["hint"].as_str().unwrap();
    assert!(
        hint.contains("lead") && hint.contains("ONT_ROLE=lead"),
        "{refusal}"
    );
    assert_eq!(
        action_rows(&t, "desk"),
        [(
            "count_note".to_string(),
            "refused".to_string(),
            Some("not_granted".to_string())
        )]
    );
    let answer = answered(&sql(&t, &["action", "apply"], &body("lead", "r-lead")));
    assert_eq!(answer["result"]["outcome"], "applied", "{answer}");
    assert_eq!(action_rows(&t, "desk").len(), 2);
}

#[test]
fn a_read_by_a_role_without_a_grant_is_refused_over_mcp() {
    // spec: specs/ont/mcp.md#R21
    // spec: specs/ont/read-sql.md#R35
    if let Some((t, step)) = Temp::child() {
        return read_over_mcp(&t, &step);
    }
    // `mcp` and `serve` list `--sql-store`.
    let out = ont::run(&["help".to_string()], &b""[..], 0, 0);
    let help: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    let options = |name: &str| {
        help["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["command"] == name)
            .unwrap()["options"]
            .clone()
    };
    assert_eq!(options("mcp"), json!(["--client", "--sql-store"]));
    assert_eq!(
        options("serve"),
        json!([
            "--bind",
            "--tailscale-socket",
            "--client",
            "--sql-store",
            "--allow-host"
        ])
    );
    let name = "a_read_by_a_role_without_a_grant_is_refused_over_mcp";
    let t = desk_vault("mcp");
    t.rerun(name, "lead", Some("lead"));
    t.rerun(name, "keeper", Some("keeper"));
    t.rerun(name, "clerk", Some("clerk"));
    assert!(!t.dir().join("refusals.jsonl").exists());
    assert!(!t.root.join("p").join("refusals.jsonl").exists());
    // The command itself, where the binary may read a store (root only).
    if kernel_uid() == "0" {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ont"))
            .args(["--sql-store", t.dir().to_str().unwrap(), "mcp"])
            .env("ONT_ROLE", "lead")
            .env_remove("ONT_FN_READ_ONLY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let line = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"ont_search","arguments":{"object_type":"vault_memo"}}});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{line}\n").as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let (is_error, body) = tool_result(&serde_json::from_str(text.trim()).unwrap());
        assert!(is_error, "{body}");
        assert_eq!(body["code"], "unavailable", "{body}");
    }
}

fn read_over_mcp(t: &Temp, step: &str) {
    let memo = ("ont_search", json!({"object_type":"vault_memo"}));
    match step {
        "lead" => {
            let task = id("desk_task", &key_of(t, "desk", "desk_task"));
            let answers = mcp(t, &[memo, ("ont_get", json!({"id":task}))]);
            assert!(answers[0].0, "{}", answers[0].1);
            assert_eq!(answers[0].1["code"], "unavailable", "{}", answers[0].1);
            assert!(!answers[1].0, "{}", answers[1].1);
            assert_eq!(
                answers[1].1["result"]["objects"].as_array().unwrap().len(),
                1
            );
        }
        "keeper" => {
            let answers = mcp(t, &[memo]);
            assert!(!answers[0].0, "{}", answers[0].1);
            assert_eq!(found(&answers[0].1), [key_of(t, "vault", "vault_memo")]);
        }
        "clerk" => {
            let before = fn_calls(t, "desk").len();
            let answers = mcp(t, &[("ont_fn", json!({"name":"note_count"}))]);
            assert!(answers[0].0, "{}", answers[0].1);
            assert_eq!(answers[0].1["code"], "not_granted", "{}", answers[0].1);
            assert_eq!(answers[0].1["object_type"], "desk_note", "{}", answers[0].1);
            let calls = fn_calls(t, "desk");
            assert_eq!(calls.len(), before + 1);
            assert_eq!(
                calls.last().unwrap(),
                &("note_count".to_string(), Some("not_granted".to_string()))
            );
        }
        other => panic!("unknown step {other}"),
    }
}

/// A reader that hands out one line a read and runs `between` before it
/// hands out the second.
struct Lines<F: FnMut()> {
    lines: Vec<Vec<u8>>,
    given: usize,
    between: Option<F>,
}
impl<F: FnMut()> Read for Lines<F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.given == 1
            && let Some(mut between) = self.between.take()
        {
            between();
        }
        let Some(line) = self.lines.get(self.given) else {
            return Ok(0);
        };
        assert!(line.len() <= buf.len());
        buf[..line.len()].copy_from_slice(line);
        self.given += 1;
        Ok(line.len())
    }
}

#[test]
fn each_mcp_call_opens_its_own_store() {
    // spec: specs/ont/mcp.md#R21
    // spec: specs/ont/serve.md#R16
    if let Some((t, step)) = Temp::child() {
        assert_eq!(step, "none");
        return one_store_a_call(&t);
    }
    let t = desk_vault("each");
    // The capture switch is on beside the server's store.
    std::fs::write(t.root.join("p").join("capture.on"), "desk\nvault\n").unwrap();
    t.rerun("each_mcp_call_opens_its_own_store", "none", None);
    assert!(!t.root.join("p").join("capture.jsonl").exists());
    assert!(!t.dir().join("capture.jsonl").exists());
}

fn one_store_a_call(t: &Temp) {
    let call = |id: u64| {
        format!(
            "{}\n",
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
                "params":{"name":"ont_describe","arguments":{"domain":"desk"}}})
        )
        .into_bytes()
    };
    let mut second = desk();
    second["version"] = json!(2);
    let reader = Lines {
        lines: vec![call(1), call(2)],
        given: 0,
        between: Some(|| install(t, &second)),
    };
    let mut out = Vec::new();
    ont::mcp::serve_sql(
        &mcp_config(t),
        &t.dir(),
        std::io::BufReader::with_capacity(1 << 16, reader),
        &mut out,
    )
    .unwrap();
    let answers: Vec<(bool, Value)> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| tool_result(&serde_json::from_str(line).unwrap()))
        .collect();
    assert_eq!(answers.len(), 2);
    assert!(!answers[0].0 && !answers[1].0, "{answers:?}");
    assert_eq!(
        answers[0].1["schema"]["desk"]["version"], 1,
        "{}",
        answers[0].1
    );
    assert_eq!(
        answers[1].1["schema"]["desk"]["version"], 2,
        "{}",
        answers[1].1
    );
}

#[test]
fn a_per_call_role_other_than_the_servers_is_refused_over_mcp() {
    // spec: specs/ont/mcp.md#R22
    // spec: specs/ont/action.md#R119
    if let Some((t, step)) = Temp::child() {
        return per_call_role(&t, &step);
    }
    let name = "a_per_call_role_other_than_the_servers_is_refused_over_mcp";
    let t = desk_vault("role");
    t.rerun(name, "lead", Some("lead"));
    t.rerun(name, "none", None);
}

fn per_call_role(t: &Temp, step: &str) {
    let apply = |rid: &str, role: Option<Value>| {
        let mut arguments =
            json!({"action_type":"create_task","parameters":{"title":rid},"request_id":rid});
        if let Some(role) = role {
            arguments["role"] = role;
        }
        ("ont_action_apply", arguments)
    };
    let not_server_role = |answer: &(bool, Value)| {
        assert!(answer.0, "{}", answer.1);
        assert_eq!(answer.1["code"], "role_not_admitted", "{}", answer.1);
        assert_eq!(answer.1["detail"], "not_server_role", "{}", answer.1);
        assert_eq!(answer.1["field"], "/role", "{}", answer.1);
    };
    match step {
        "lead" => {
            let answers = mcp(
                t,
                &[
                    apply("r-clerk", Some(json!("clerk"))),
                    apply("r-lead", Some(json!("lead"))),
                    apply("r-null", Some(Value::Null)),
                    apply("r-none", None),
                ],
            );
            not_server_role(&answers[0]);
            for answer in &answers[1..] {
                assert!(!answer.0, "{}", answer.1);
                assert_eq!(answer.1["result"]["outcome"], "applied", "{}", answer.1);
            }
            let refused: Vec<_> = action_rows(t, "desk")
                .into_iter()
                .filter(|(_, outcome, _)| outcome == "refused")
                .collect();
            assert_eq!(
                refused,
                [(
                    "create_task".to_string(),
                    "refused".to_string(),
                    Some("role_not_admitted".to_string())
                )]
            );
        }
        "none" => {
            // A server without a role: a per-call role is not its role.
            let answers = mcp(t, &[apply("r-other", Some(json!("lead")))]);
            not_server_role(&answers[0]);
        }
        other => panic!("unknown step {other}"),
    }
}

struct MockResolver {
    principal: Mutex<String>,
}
impl MockResolver {
    fn new(principal: &str) -> Arc<Self> {
        Arc::new(Self {
            principal: Mutex::new(principal.to_string()),
        })
    }
    fn set(&self, principal: &str) {
        *self.principal.lock().unwrap() = principal.to_string();
    }
}
impl PeerIdentityResolver for MockResolver {
    fn resolve(&self, _peer: SocketAddr) -> Result<EngineIdentity, String> {
        Ok(EngineIdentity {
            principal: self.principal.lock().unwrap().clone(),
            host: "peer-node".to_string(),
        })
    }
}

/// A server on a loopback listener, stopped when dropped.
struct Running {
    addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<std::io::Result<()>>>,
}
impl Running {
    fn start(t: &Temp, sql: bool, resolver: Arc<MockResolver>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let config = Config {
            store: t.store(),
            now: Some(NOW),
            client: String::new(),
            allowed_hosts: Vec::new(),
        };
        let dir = t.dir();
        let handle = thread::spawn(move || {
            if sql {
                serve_listener_sql(listener, config, dir, resolver, flag)
            } else {
                serve_listener(listener, config, resolver, flag)
            }
        });
        Self {
            addr,
            shutdown,
            handle: Some(handle),
        }
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// One HTTP request: (status, body as JSON, or null when empty).
fn http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &Value,
) -> (u16, Value) {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\n",
        body.len()
    );
    if method == "POST" {
        request.push_str("Content-Type: application/json\r\n");
    }
    for (k, v) in headers {
        request.push_str(&format!("{k}: {v}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(&body);
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap()
    };
    (status, body)
}
fn rpc(name: &str, arguments: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":name,"arguments":arguments}})
}

#[test]
fn a_read_by_a_role_without_a_grant_is_refused_by_serve() {
    // spec: specs/ont/serve.md#R16
    // spec: specs/ont/read-sql.md#R35
    // spec: specs/ont/mcp.md#R22
    let t = desk_vault("serve");
    let server = Running::start(&t, true, MockResolver::new("ts:peer@test"));
    let memo = json!({"object_type":"vault_memo"});
    let (status, body) = http(
        server.addr,
        "POST",
        "/v1/search",
        &[("X-Ont-Role", "lead")],
        &memo,
    );
    assert_eq!(
        (status, &body["code"]),
        (400, &json!("unavailable")),
        "{body}"
    );
    let (status, body) = http(
        server.addr,
        "POST",
        "/v1/search",
        &[("X-Ont-Role", "keeper")],
        &memo,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(found(&body), [key_of(&t, "vault", "vault_memo")]);
    // `/v1/fn` runs a function of kind sql on this core.
    let (status, body) = http(
        server.addr,
        "POST",
        "/v1/fn",
        &[("X-Ont-Role", "lead")],
        &json!({"name":"note_count"}),
    );
    assert_eq!((status, &body["answer"]), (200, &json!(1)), "{body}");
    // `POST /mcp`: a remote server on this core, its role the header's.
    let (status, body) = http(
        server.addr,
        "POST",
        "/mcp",
        &[("X-Ont-Role", "lead")],
        &rpc("ont_search", memo.clone()),
    );
    assert_eq!(status, 200, "{body}");
    let (is_error, answer) = tool_result(&body);
    assert!(is_error, "{answer}");
    assert_eq!(answer["code"], "unavailable", "{answer}");
    let (status, body) = http(
        server.addr,
        "POST",
        "/mcp",
        &[("X-Ont-Role", "keeper")],
        &rpc(
            "ont_action_apply",
            json!({"action_type":"create_task","parameters":{"title":"Remote"},
                "request_id":"r-remote","role":"lead"}),
        ),
    );
    assert_eq!(status, 200, "{body}");
    let (is_error, answer) = tool_result(&body);
    assert!(is_error, "{answer}");
    assert_eq!(answer["code"], "role_not_admitted", "{answer}");
    assert_eq!(answer["detail"], "not_server_role", "{answer}");
    assert!(!t.root.join("p").join("store.sqlite").exists());
}

#[test]
fn serve_refuses_a_peer_the_roles_file_does_not_list() {
    // spec: specs/ont/serve.md#R17
    let t = desk_vault("peer");
    let resolver = MockResolver::new("ts:other@test");
    let server = Running::start(&t, true, Arc::clone(&resolver));
    let not_listed = |detail: &str| {
        for (method, path, body) in [
            ("GET", "/healthz", Value::Null),
            (
                "POST",
                "/v1/get",
                json!({"id":id("desk_task", &key_of(&t, "desk", "desk_task"))}),
            ),
            ("POST", "/mcp", rpc("ont_describe", json!({}))),
            ("GET", "/nope", Value::Null),
        ] {
            let (status, answer) = http(server.addr, method, path, &[], &body);
            assert_eq!(status, 403, "{path} {answer}");
            assert_eq!(answer["code"], "peer_not_listed", "{path} {answer}");
            assert_eq!(answer["detail"], detail, "{path} {answer}");
        }
    };
    not_listed("principal_not_listed");
    t.remove_roles();
    not_listed("roles_file_absent");
    t.roles_mode(&roles_text(), 0o666);
    not_listed("roles_file_unusable");
    t.roles();
    resolver.set("ts:peer@test");
    let (status, body) = http(server.addr, "GET", "/healthz", &[], &Value::Null);
    assert_eq!(status, 200, "{body}");
    drop(server);
    // Without `--sql-store` the roles file names no peer.
    resolver.set("ts:other@test");
    let present = Running::start(&t, false, resolver);
    let (status, body) = http(present.addr, "GET", "/healthz", &[], &Value::Null);
    assert_eq!(status, 200, "{body}");
}
