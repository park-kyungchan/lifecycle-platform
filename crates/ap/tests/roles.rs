//! The roles of the work schema's grants, the role each verb and service claims, and the roles file
//! (`specs/ap/roles.md`): the schema's grants against the table of R2, `deploy/roles.json` against the grants, the
//! services' lines, and the role every apply of `ap` claims, read from the bodies a fake `ont` records.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
mod common;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const SCHEMA: &str = include_str!("../../../ontology/work.schema.json");
const STAGES: [&str; 5] = ["implementer", "fixer", "verifier", "reviewer", "writer"];
const SERVICES: [&str; 5] = ["dispatch", "deliver", "watch", "measure", "train"];

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}
fn schema() -> Value {
    serde_json::from_str(SCHEMA).unwrap()
}
fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().map(|s| s.as_str().unwrap().to_owned()).collect())
        .unwrap_or_default()
}
fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

// spec: specs/ap/roles.md#R1
// spec: specs/ap/roles.md#R2
// spec: specs/ap/roles.md#R7
#[test]
fn grants_hold_the_roles_of_the_table() {
    let s = schema();
    assert!(
        s["version"].as_u64().unwrap() >= 58
            && s["version"] == common::current_work_schema_version()
    );
    let grants = s["grants"].as_array().unwrap();
    assert_eq!(grants.len(), 16);
    // The grant without a role: the reads and derivations of all kept OTs, no actions, and every work function.
    let functions = sorted(
        s["functions"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect(),
    );
    let base = &grants[0];
    assert!(base.get("role").is_none());
    assert_eq!(base["principal"], "agent");
    assert_eq!(base["scope"], json!({}));
    assert_eq!(base["actions"], json!([]));
    assert_eq!(strings(&base["functions"]), functions);
    let read = base["read"].clone();
    assert!(!strings(&read).is_empty() && !strings(&base["derive"]).is_empty());
    let table: Vec<&str> = [
        "lead",
        "design_lead",
        "dispatch",
        "deliver",
        "watch",
        "measure",
        "train",
        "rule",
        "prune_runner",
        "attest_verifier",
    ]
    .into_iter()
    .chain(STAGES)
    .collect();
    let roles: Vec<&str> = grants[1..]
        .iter()
        .map(|g| g["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, table);
    let held: BTreeMap<&str, &Value> = roles.iter().copied().zip(&grants[1..]).collect();
    for (role, g) in &held {
        assert_eq!(
            (g["principal"].as_str(), &g["scope"]),
            (Some("agent"), &json!({}))
        );
        assert_eq!(g["derive"], json!([]), "{role}");
        let actions = strings(&g["actions"]);
        assert_eq!(actions, sorted(actions.clone()), "{role}");
        let functions = strings(&g["functions"]);
        assert_eq!(functions, sorted(functions.clone()), "{role}");
        // The reads of a grant that applies an action: those of the grant without a role; else none.
        let want = if actions.is_empty() {
            json!([])
        } else {
            read.clone()
        };
        assert_eq!(g["read"], want, "{role}");
    }
    // `lead` holds every action type and every function; the gates are in its grant alone.
    let types = sorted(
        s["action_types"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect(),
    );
    assert_eq!(strings(&held["lead"]["actions"]), types);
    assert_eq!(strings(&held["lead"]["functions"]), functions);
    assert_eq!(base["functions"], held["lead"]["functions"]);
    for gate in [
        "approve_unit",
        "complete_unit",
        "declare_trunk",
        "grant_owner_word",
        "record_principle",
        "revoke_owner_word",
        "name_design",
        "mark_plan_reviewed",
        "mark_design_reviewed",
        "use_owner_word",
        "import_offload_archive",
        "prune_offload_archive",
        "grant_standing_prune_policy",
        "promote_standing_prune_policy",
    ] {
        let owners: Vec<&str> = held
            .iter()
            .filter(|(_, g)| strings(&g["actions"]).iter().any(|a| a == gate))
            .map(|(r, _)| *r)
            .collect();
        assert_eq!(owners, ["lead"], "{gate}");
    }
    // `close_offload_archive` accepts manual `owner_word` (lead-only criterion) or `prune_policy_id` (prune_runner).
    let close_owners: Vec<&str> = held
        .iter()
        .filter(|(_, g)| {
            strings(&g["actions"])
                .iter()
                .any(|a| a == "close_offload_archive")
        })
        .map(|(r, _)| *r)
        .collect();
    assert_eq!(
        close_owners,
        ["lead", "prune_runner"],
        "close_offload_archive"
    );
    // A stage role applies nothing and calls no schema function.
    for role in STAGES {
        assert_eq!(held[role]["actions"], json!([]), "{role}");
        assert_eq!(held[role]["functions"], json!([]), "{role}");
    }
    // The services hold what their programs apply and call.
    assert_eq!(
        held["deliver"]["actions"],
        json!([
            "carry_hold_role",
            "carry_install_role",
            "close_install",
            "mark_merge_installed",
            "start_install"
        ])
    );
    assert_eq!(
        strings(&held["deliver"]["functions"]),
        [
            "cost",
            "share",
            "sql_check_host",
            "sql_merge_clearance",
            "sql_route_model",
            "sql_stop_disposition",
            "sql_units_owing_use",
            "sql_work_brief"
        ]
    );
    assert_eq!(
        held["watch"]["actions"],
        json!([
            "close_finding",
            "open_finding",
            "record_offload_archive",
            "record_service_pass",
            "reopen_finding",
            "see_finding_again",
            "upsert_credit_pool"
        ])
    );
    assert_eq!(
        strings(&held["watch"]["functions"]),
        [
            "cost",
            "share",
            "sql_archives_pending_prune",
            "sql_check_host",
            "sql_forest_brief",
            "sql_merge_clearance",
            "sql_merge_queue",
            "sql_next_units",
            "sql_open_sessions",
            "sql_orchestrator_queue",
            "sql_route_model",
            "sql_service_health",
            "sql_stop_disposition",
            "sql_units_owing_use",
            "sql_work_brief",
            "sql_write_set_overlap"
        ]
    );
    // Schema version 52/53: `record_service_pass` stays `lead` and `watch` only;
    // `sql_service_health` is held by `dispatch`, `lead`, `rule`, and `watch`
    // (`sql_pass_outcome_of` is held via `grants[0]`, `lead`, and `rule`).
    let rsp_owners: Vec<&str> = held
        .iter()
        .filter(|(_, g)| {
            strings(&g["actions"])
                .iter()
                .any(|x| x == "record_service_pass")
        })
        .map(|(r, _)| *r)
        .collect();
    assert_eq!(
        rsp_owners,
        ["lead", "prune_runner", "watch"],
        "record_service_pass"
    );
    let health_owners: Vec<&str> = held
        .iter()
        .filter(|(_, g)| {
            strings(&g["functions"])
                .iter()
                .any(|x| x == "sql_service_health")
        })
        .map(|(r, _)| *r)
        .collect();
    assert_eq!(
        health_owners,
        ["dispatch", "lead", "rule", "watch"],
        "sql_service_health"
    );
    assert!(
        strings(&base["functions"])
            .iter()
            .any(|x| x == "sql_pass_outcome_of")
    );
    // Schema version 53: `rule` holds all work functions and narrow non-gate rule actions only.
    assert_eq!(
        held["rule"]["actions"],
        json!([
            "ask_question",
            "block_wave",
            "end_suppression",
            "open_finding",
            "record_use",
            "reopen_finding",
            "see_finding_again",
            "set_suppression"
        ])
    );
    assert_eq!(strings(&held["rule"]["functions"]), functions);
    assert!(!strings(&held["rule"]["actions"]).contains(&"approve_unit".to_owned()));
    assert_eq!(
        strings(&held["dispatch"]["functions"]),
        [
            "cost",
            "share",
            "sql_active_suppressions",
            "sql_check_host",
            "sql_forest_brief",
            "sql_merge_clearance",
            "sql_merge_queue",
            "sql_next_units",
            "sql_open_questions",
            "sql_open_sessions",
            "sql_orchestrator_queue",
            "sql_pace",
            "sql_route_model",
            "sql_service_health",
            "sql_stop_disposition",
            "sql_unit_trace",
            "sql_units_owing_use",
            "sql_wave_brief",
            "sql_wave_result",
            "sql_work_brief",
            "sql_write_set_overlap"
        ]
    );
    let dispatch_actions = strings(&held["dispatch"]["actions"]);
    assert!(
        dispatch_actions.contains(&"start_run".into())
            && dispatch_actions.contains(&"close_run".into())
    );
    for a in [
        "start_unit",
        "merge_unit",
        "amend_unit",
        "start_unit_review",
        "carry_review",
        "start_agent_session",
        "transition_agent_session",
        "upsert_automation_rule",
        "record_check_run",
        "record_host_readings",
        "request_merge",
        "withdraw_merge",
    ] {
        assert!(dispatch_actions.contains(&a.to_owned()), "{a}");
    }
    // Schema version 48: `dispatch` readies the drafts of a compiled wave (`specs/ap/work.md` R30) and so holds
    // `ready_unit`, but never adds or approves a unit; `ready_unit` is held by `lead` and `dispatch` alone.
    assert!(dispatch_actions.contains(&"ready_unit".to_owned()));
    for a in ["add_unit", "approve_unit"] {
        assert!(!dispatch_actions.contains(&a.to_owned()), "{a}");
    }
    for a in ["add_unit", "ready_unit", "approve_unit"] {
        let owners: Vec<&str> = held
            .iter()
            .filter(|(_, g)| strings(&g["actions"]).iter().any(|x| x == a))
            .map(|(r, _)| *r)
            .collect();
        let want: &[&str] = if a == "ready_unit" {
            &["dispatch", "lead"]
        } else {
            &["lead"]
        };
        assert_eq!(owners, want, "{a}");
    }
    // Schema version 50: `design_lead` answers and asks the questions of a design, sees its findings and records its
    // decisions (as itself only a departure or a choice where the design is silent); it never adds, readies or
    // approves a unit, names a Lead, or opens, takes or blocks a wave.
    assert_eq!(
        held["design_lead"]["actions"],
        json!([
            "answer_question",
            "ask_question",
            "open_finding",
            "plan_finding_as_intent",
            "record_decision",
            "see_finding_again",
            "withdraw_question"
        ])
    );
    assert_eq!(
        held["design_lead"]["functions"],
        json!([
            "sql_design_amendments",
            "sql_design_depth",
            "sql_design_depth_level",
            "sql_design_forest",
            "sql_design_ledger",
            "sql_open_questions",
            "sql_open_sessions",
            "sql_write_set_overlap"
        ])
    );
    let design_actions = strings(&held["design_lead"]["actions"]);
    for a in [
        "add_unit",
        "ready_unit",
        "approve_unit",
        "approve_unit_by_policy",
        "name_lead",
        "open_wave",
        "take_wave",
        "block_wave",
    ] {
        assert!(types.contains(&a.to_owned()), "{a}");
        assert!(!design_actions.contains(&a.to_owned()), "{a}");
    }
    assert_eq!(
        held["measure"]["actions"],
        json!([
            "close_finding",
            "extend_session",
            "measure_run",
            "open_finding",
            "record_check_run",
            "record_eval_run",
            "record_session",
            "reopen_finding",
            "see_finding_again",
            "upsert_credit_pool"
        ])
    );
    assert_eq!(
        strings(&held["measure"]["functions"]),
        [
            "cost",
            "flow",
            "share",
            "sql_ci_flow",
            "sql_cost_by_role",
            "sql_merge_clearance",
            "sql_merge_flow",
            "sql_merge_queue",
            "sql_relevels",
            "sql_route_model",
            "sql_stop_disposition",
            "sql_unit_trace",
            "sql_units_owing_use",
            "sql_waste",
            "sql_work_brief"
        ]
    );
    assert_eq!(
        held["train"]["actions"],
        json!([
            "close_merge",
            "merge_unit",
            "open_finding",
            "permit_landing",
            "refuse_merge",
            "start_merge",
            "sync_trunk"
        ])
    );
    assert_eq!(
        strings(&held["train"]["functions"]),
        ["sql_merge_flow", "sql_merge_queue"]
    );
    // Every action of a service role is an action type of the schema.
    for role in SERVICES {
        for a in strings(&held[role]["actions"]) {
            assert!(types.contains(&a), "{role} {a}");
        }
    }
}

// spec: specs/ap/roles.md#R5
// spec: specs/ap/roles.md#R7
#[test]
fn roles_file_lists_every_role() {
    let file: Value =
        serde_json::from_slice(&fs::read(repo("deploy/roles.json")).unwrap()).unwrap();
    let principals = file["principals"].as_object().unwrap();
    assert_eq!(file.as_object().unwrap().len(), 1);
    let mut keys: Vec<&str> = principals.keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, ["ts:park-kyungchan@github", "uid:0", "uid:970"]);
    let listed = strings(&principals["uid:0"]);
    assert_eq!(listed, sorted(listed.clone()));
    let granted: BTreeSet<String> = schema()["grants"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|g| g["role"].as_str().map(str::to_owned))
        .collect();
    // `uid:0` holds the roles of the grants except `rule` (held solely by `uid:970` / `ap-rule`),
    // plus `academy`, the role of the Academy's domain, which no work grant names.
    assert!(!granted.contains("academy"));
    assert!(!listed.contains(&"rule".to_owned()));
    let mut expected = granted.clone();
    expected.remove("rule");
    expected.insert("academy".to_owned());
    assert_eq!(listed.iter().cloned().collect::<BTreeSet<_>>(), expected);
    assert_eq!(listed.len(), expected.len());
    assert_eq!(strings(&principals["uid:970"]), ["rule"]);
    let ts_roles = strings(&principals["ts:park-kyungchan@github"]);
    assert_eq!(ts_roles, ["lead"]);
    for role in &ts_roles {
        assert!(granted.contains(role), "{role}");
    }
    // No `ts:` principal holds `academy`.
    for (principal, roles) in principals {
        if principal.starts_with("ts:") {
            assert!(
                !strings(roles).contains(&"academy".to_owned()),
                "{principal}"
            );
        }
    }
}

// spec: specs/ap/roles.md#R4
#[test]
fn every_service_names_its_role() {
    let table: BTreeMap<&str, &str> = BTreeMap::from([
        ("ap-work", "dispatch"),
        ("ap-orchestrate", "dispatch"),
        ("ap-deliver", "deliver"),
        ("ap-watch", "watch"),
        ("ap-watch-settings", "watch"),
        ("ap-quota-feed", "watch"),
        ("ap-credit-feed", "watch"),
        ("ap-bypass-audit", "watch"),
        ("ap-record-triage", "watch"),
        ("ap-local-hygiene", "watch"),
        ("ap-disk-auto-prune", "prune_runner"),
        ("ap-measure-sessions", "measure"),
        ("ap-restore-drill", "measure"),
        ("ap-storage-check", "verifier"),
        ("ap-merge", "train"),
    ]);
    let mut seen = BTreeSet::new();
    for entry in fs::read_dir(repo("deploy")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let Some(service) = name.strip_suffix(".service") else {
            continue;
        };
        let text = fs::read_to_string(repo(&format!("deploy/{name}"))).unwrap();
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("Environment=ONT_ROLE="))
            .collect();
        if matches!(
            service,
            "ont-backup"
                | "ont-backup-academy"
                | "ont-serve"
                | "ap-disk-series"
                | "ap-load-series"
                | "ap-size-report"
                | "ap-pg"
                | "ap-pg-archive-fn-calls"
                | "ap-pg-dump"
                | "ap-pg-dump-hot"
                | "ap-store-archive"
                | "ap-door"
                | "ap-dashboard-feed"
        ) {
            assert!(lines.is_empty(), "{service}");
            continue;
        }
        let role = table
            .get(service)
            .unwrap_or_else(|| panic!("{service} has no role in the table"));
        assert_eq!(lines, [format!("Environment=ONT_ROLE={role}")], "{service}");
        seen.insert(service.to_owned());
    }
    assert_eq!(seen.len(), table.len());
}

/// A fake `ont` that notes each `action apply` and `action validate` request and answers what a store answers to a
/// first apply; any other call is an empty, qualified read.
const ONT: &str = r#"#!/bin/sh
d=$(dirname "$0")
body=$(cat)
case "$*" in
  *"action apply"*|*"action validate"*)
    printf '%s\n' "$body" >> "$d/applies"
    echo '{"status":"ok","now":1795000000,"schema":{"work":{"version":22}},"result":{"outcome":"applied","valid":true,"edits":[{"change":"initial","id":{"object_type":"request","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"k"}}]}}' ;;
  *)
    printf '%s\n' "$*" >> "$d/others"
    echo '{"status":"ok","now":1795000000,"schema":{"work":{"version":22}},"result":{"objects":[],"basis":{"qualified":true},"continuation":null}}' ;;
esac
"#;

struct Bed {
    dir: PathBuf,
}
impl Drop for Bed {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
impl Bed {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ap-roles-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("bin/ont"), ONT).unwrap();
        let mut p = fs::metadata(dir.join("bin/ont")).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut p, 0o755);
        fs::set_permissions(dir.join("bin/ont"), p).unwrap();
        Self { dir }
    }
    /// One call of the built `ap`; the bodies the fake engine recorded for it.
    fn run(&self, args: &[&str], stdin: &Value) -> Vec<Value> {
        let _ = fs::remove_file(self.dir.join("bin/applies"));
        let _ = fs::remove_file(self.dir.join("bin/others"));
        let mut child = Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(args)
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.dir.join("bin").display()),
            )
            .env("HOME", &self.dir)
            .env("AP_POLICY_FILE", self.dir.join("no-policy.json"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), stdin.to_string().as_bytes())
            .unwrap();
        drop(child.stdin.take());
        child.wait().unwrap();
        fs::read_to_string(self.dir.join("bin/applies"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}
fn roles_of(bodies: &[Value]) -> BTreeSet<String> {
    bodies
        .iter()
        .map(|b| b["role"].as_str().unwrap_or("<none>").to_owned())
        .collect()
}

/// The role literals of one source file of `ap`: each `role: "x"`, `claim: "x"` and `"role": "x"` in it.
fn claims(file: &str) -> Vec<String> {
    let text = fs::read_to_string(repo(&format!("crates/ap/src/{file}"))).unwrap();
    let mut found = vec![];
    for key in ["role: \"", "claim: \"", "\"role\": \"", "\"role\":\""] {
        for (at, _) in text.match_indices(key) {
            let rest = &text[at + key.len()..];
            found.push((at, rest[..rest.find('"').unwrap()].to_owned()));
        }
    }
    found.sort();
    found.into_iter().map(|(_, r)| r).collect()
}

// spec: specs/ap/roles.md#R3
#[test]
fn every_apply_of_ap_claims_its_role() {
    // The verbs that apply with a plain request, driven against the fake engine: the body of each apply holds the
    // role of its verb.
    let bed = Bed::new("verbs");
    let request = bed.run(
        &["request"],
        &json!({"op": "record", "request_id": "m1", "agent": "lead", "session": "s1", "topic": "walk/one",
            "kind": "order", "reading": "the reading", "words": "do the thing", "said_at": "2026-11-16T03:04:05Z"}),
    );
    assert_eq!(
        roles_of(&request),
        BTreeSet::from(["lead".to_owned()]),
        "{request:?}"
    );
    let draft = bed.run(
        &["intent"],
        &json!({"op": "draft", "request_id": "d1", "agent": "lead", "session": "s1", "intent": "widget-report",
            "outcome": "Every widget is listed.", "first_user": "An invented reader.", "origin": "q-start",
            "criteria": [{"statement": "All listed.", "check": "count rows"}]}),
    );
    assert_eq!(
        roles_of(&draft),
        BTreeSet::from(["lead".to_owned()]),
        "{draft:?}"
    );
    // The bodies of the other verbs are asserted where their fakes record them: `ap watch` (`watch.rs`),
    // `ap review` (`review.rs`), `ap measure` (`measure.rs`), `ap work`
    // (`work.rs`), `ap unit` (`unit_object.rs`, `unit_review.rs`, `unit_run.rs`, `unit_write.rs`), `ap run` (`run.rs`),
    // and `ap deliver` (`deliver.rs`). Every other verb of the table, by the role its source names where it builds the request: the verbs of the Lead,
    // of the drivers (`dispatch`), of delivery, the watch and the pass of the measures.
    let table: [(&str, &[&str]); 12] = [
        ("request.rs", &["lead", "lead", "lead"]),
        ("intent.rs", &["lead"]),
        ("review.rs", &["lead", "lead"]),
        ("watch.rs", &["watch"]),
        ("watch/quota_feed.rs", &["watch"]),
        ("work.rs", &["dispatch", "dispatch", "dispatch"]),
        ("deliver.rs", &["deliver"]),
        ("measure/checks.rs", &["measure"]),
        ("measure/sessions.rs", &["measure"]),
        ("unit/object.rs", &["lead"]),
        (
            "unit/drive.rs",
            &["dispatch", "dispatch", "dispatch", "lead"],
        ),
        ("merge.rs", &["lead", "train"]),
    ];
    for (file, want) in table {
        assert_eq!(claims(file), want, "{file}");
    }
    // R3 names the words of `ap unit` that claim `lead`, the deferral and the use among them (`specs/ap/unit.md`
    // R50); their applies are asserted in `unit_object.rs`.
    let roles = fs::read_to_string(repo("specs/ap/roles.md")).unwrap();
    assert!(
        roles.contains(
            "`ap unit add|amend|ready|drop|done|defer|undefer|used|review|approve|reject`"
        )
    );
    // `ap unit write` amends and looks as `dispatch`; the stage's runs are claimed once, in the store module.
    assert!(claims("unit/page_write.rs").contains(&"dispatch".to_owned()));
    let write = fs::read_to_string(repo("crates/ap/src/unit/page_write.rs")).unwrap();
    assert!(write.contains("page_review::for_writer(s, work.store, &r, prior_repair)"));
    let page_review = fs::read_to_string(repo("crates/ap/src/unit/page_review.rs")).unwrap();
    assert!(page_review.contains("look(s, store, r, \"dispatch\", history)"));
    let drive = fs::read_to_string(repo("crates/ap/src/unit/drive.rs")).unwrap();
    assert!(
        drive.contains("crate::merge::request(s, self.store(), &req, \"dispatch\", Some(rid))")
    );
    let store = fs::read_to_string(repo("crates/ap/src/store.rs")).unwrap();
    for (action, claim) in [("start_run", "dispatch"), ("close_run", "dispatch")] {
        assert!(
            store.contains(&format!("(\"{action}\", \"{claim}\"")),
            "{action} {claim}"
        );
    }
    let work = fs::read_to_string(repo("crates/ap/src/work.rs")).unwrap();
    assert!(work.contains("\"ONT_ROLE=dispatch\""));
}
