//! `ap explain` (README "The explanation", `specs/ap/explain.md`) over invented rules, over the specifications and
//! the schema of this tree, and over a fake of Git.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::{
    explain::{Source, explain, pointed, read},
    host::{Answer, Failure, Reply, System},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, process::Command};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const SCHEMA: &str = include_str!("../../../ontology/work.schema.json");
const BYTES: usize = 1536;

/// The lines of `files` as `git grep -z` prints them for a commit, and a small schema.
fn printed(files: &[(&str, &str)]) -> String {
    let schema = json!({
        "value_types": {"door_state": {"base": "string", "enum": ["open", "shut"]}},
        "object_types": {"door": {"description": "A door of the house.", "properties": {
            "state": {"type": {"value_type": "door_state"}, "required": true, "description": "Whether one may pass."},
            "painted_at": {"type": "string", "required": false}}}},
        "action_types": {"shut_door": {"description": "Shut a door.", "parameters": {
                "door": {"type": {"ref": "door"}, "required": true},
                "slam": {"type": "boolean", "required": false}},
            "submission_criteria": [{"code": "door_not_open", "message": "Name a door that is open."}]}},
        "functions": {"sql_doors": {"description": "The doors.", "parameters": {"state": {"type": "string", "required": true}},
            "returns": {"array": {"struct": {"door": "string", "since": "string"}}}}},
        "views": {"doors_open": {"object_type": "door", "args": [], "columns": [{"header": "Key", "property": "$key"}]}},
        "link_types": {"door_room": {"from": "door", "via": "room", "to": "room"}},
        "grants": [{"principal": "agent", "role": "porter", "actions": ["shut_door"], "functions": []}]
    });
    let mut all: Vec<(&str, String)> = files.iter().map(|(p, t)| (*p, (*t).to_owned())).collect();
    all.push(("ontology/work.schema.json", schema.to_string()));
    let mut out = String::new();
    for (path, text) in all {
        text.lines()
            .for_each(|l| out += &format!("c0ffee:{path}\0{l}\n"));
    }
    out
}
const HOUSE: &str = "# The house\n\n- R1: A door is shut at night. It is refused `door_locked` (field `door`) when it has a lock; a window is not.\n  A second line of the rule.\n\n- R2 [draft]: The codes are `door_locked`, `window_open`.\n\nNo rule names `door_missing`, exit 2.\n";
fn house() -> Source {
    let files = [
        ("specs/ap/house.md", HOUSE),
        (
            "specs/ap/garden.md",
            "- R1: A garden has a gate.\n- R12: It is green.\n",
        ),
    ];
    Source::of("installed c0ffee00", &printed(&files)).unwrap()
}
fn nearest(e: Failure) -> Vec<String> {
    assert_eq!((e.code, e.field.as_str()), ("unknown_name", "what"));
    serde_json::from_value(e.detail["nearest"].clone()).unwrap()
}

// spec: specs/ap/explain.md#R1
#[test]
fn r1_a_rule_is_printed_for_each_way_to_name_it() {
    let s = house();
    let want = "specs/ap/house.md#R1 (installed c0ffee00)\n- R1: A door is shut at night. It is refused `door_locked` (field `door`) when it has a lock; a window is not.\n  A second line of the rule.\n";
    for what in [
        "house R1",
        "house.md R1",
        "specs/ap/house.md#R1",
        "ap/house#R1",
        "`specs/ap/house.md` R1",
    ] {
        assert_eq!(explain(&s, what).unwrap(), want, "{what}");
    }
    assert!(
        explain(&s, "house R2")
            .unwrap()
            .contains("- R2 [draft]: The codes")
    );
    // A number alone is enough for a rule that one specification has; else each is named.
    assert!(
        explain(&s, "R12")
            .unwrap()
            .starts_with("specs/ap/garden.md#R12 ")
    );
    assert_eq!(
        nearest(explain(&s, "R1").err().unwrap()),
        ["house R1", "garden R1"]
    );
    assert_eq!(
        nearest(explain(&s, "house R9").err().unwrap()),
        ["house R2", "house R1"]
    );
    assert!(nearest(explain(&s, "hause R1").err().unwrap()).contains(&"house".to_owned()));
    // A long rule ends after a sentence and says how to read the rest.
    let long = format!("- R3: {}\n", "One more sentence. ".repeat(400));
    let s = Source::of("x", &printed(&[("specs/ap/long.md", &long)])).unwrap();
    let said = explain(&s, "long R3").unwrap();
    assert!(said.len() <= BYTES && said.len() > 1200, "{}", said.len());
    assert!(
        said.contains("sentence.\n[")
            && said.ends_with(" more bytes: sed -n '1p' specs/ap/long.md]\n"),
        "{said}"
    );
    // A wrapped rule names its line range and commit, and the printed command returns the whole rule.
    let wrapped = format!(
        "# Long\n\n- R3: First.\n{}  Final sentence of R3.\n",
        "  Another wrapped sentence.\n".repeat(80)
    );
    let mut g = delivered();
    g.answers.insert(
        "/state/house".into(),
        (true, printed(&[("specs/ap/long.md", &wrapped)])),
    );
    let said = explain(&read(&mut g, false).unwrap(), "long R3").unwrap();
    // The commit is the one the program was built from, or the one the record names: never a branch.
    let commit = &g.calls[0][g.calls[0].iter().position(|a| a == "--").unwrap() - 1];
    assert!(
        commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "{commit}"
    );
    assert!(said.len() <= BYTES && said.len() > 1200, "{}", said.len());
    assert!(
        said.starts_with(&format!(
            "specs/ap/long.md#R3 (installed {})\n",
            &commit[..8]
        )) && said.ends_with(&format!(
            " more bytes: git -C /state/house show {commit}:specs/ap/long.md | sed -n '3,84p']\n"
        )),
        "{said}"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["explain", "--here", "ci", "R18"])
        .env("AP_CALLS_LOG", "")
        .current_dir(ROOT)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(
        said.starts_with("specs/ap/ci.md#R18 (HEAD here)\n") && said.len() <= BYTES,
        "{}",
        said.len()
    );
    let last = said.lines().last().unwrap();
    let cmd = last
        .split_once(" more bytes: ")
        .and_then(|(_, rest)| rest.strip_suffix(']'))
        .unwrap_or_else(|| panic!("{last}"));
    let shown = Command::new("sh")
        .args(["-c", cmd])
        .current_dir(ROOT)
        .output()
        .unwrap();
    assert_eq!(shown.status.code(), Some(0), "{cmd}");
    let body = String::from_utf8(shown.stdout).unwrap();
    assert!(
        body.contains("In every change, compared or not") && body.contains("spec_trace_unreadable"),
        "{cmd}\n{body}"
    );
}

// spec: specs/ap/explain.md#R2
#[test]
fn r2_a_code_is_explained_by_its_criterion_or_by_the_rule_that_raises_it() {
    let s = house();
    assert_eq!(
        explain(&s, "door_not_open").unwrap(),
        "door_not_open (installed c0ffee00)\nrefused by the action shut_door: Name a door that is open.\nnext: ont action validate tries the corrected request and writes nothing\n"
    );
    // The rule that says who refuses it and when comes before the one that lists it.
    assert_eq!(
        explain(&s, "door_locked").unwrap(),
        "door_locked (installed c0ffee00)\nspecs/ap/house.md#R1: It is refused `door_locked` (field `door`) when it has a lock\nspecs/ap/house.md#R2: R2 [draft]: The codes are `door_locked`, `window_open`.\nnext: ap explain house R1 prints the whole rule\n"
    );
    assert!(
        explain(&s, "door_missing")
            .unwrap()
            .ends_with("next: read specs/ap/house.md\n")
    );
    // The place a program prints after a code is no part of it.
    assert_eq!(
        explain(&s, "door_locked@/a/b.rs:7").unwrap(),
        explain(&s, "door_locked").unwrap()
    );
}

// spec: specs/ap/explain.md#R3
#[test]
fn r3_a_name_of_the_store_is_described_with_its_parameters_and_one_example() {
    let s = house();
    assert_eq!(
        explain(&s, "door").unwrap(),
        "door: object type of the store (installed c0ffee00)\nA door of the house.\nproperties (* required): state* (open|shut), painted_at (string)\nexample: ont search <<< '{\"limit\":5,\"object_type\":\"door\",\"where\":{\"eq\":[\"state\",\"open\"]}}'\n"
    );
    let said = explain(&s, "shut_door").unwrap();
    for part in [
        "parameters (* required): door* (ref door), slam (boolean)\n",
        "refuses: door_not_open\n",
        "roles: porter\n",
        "\"role\":\"porter\"",
        "\"native_key\":\"<door key>\"",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    let said = explain(&s, "sql_doors").unwrap();
    assert!(said.contains("answers: door, since\nexample: ont fn sql_doors <<< '{\"parameters\":{\"state\":\"<string>\"}}'\n"), "{said}");
    assert!(
        explain(&s, "doors_open")
            .unwrap()
            .contains("shows door: Key\nexample: ont render <<< ")
    );
    // A property, a value of an enumeration and a link are words of the store too.
    assert_eq!(
        explain(&s, "state").unwrap(),
        "state (installed c0ffee00)\nproperty of door (open|shut): Whether one may pass.\n"
    );
    assert_eq!(
        explain(&s, "shut").unwrap(),
        "shut (installed c0ffee00)\nvalue of door.state: Whether one may pass.\n"
    );
    assert!(
        explain(&s, "door_room")
            .unwrap()
            .contains("link door_room: door.room -> room")
    );
}

// spec: specs/ap/explain.md#R4
#[test]
fn r4_an_unknown_name_is_refused_with_the_nearest() {
    let s = house();
    assert_eq!(
        nearest(explain(&s, "door_loked").err().unwrap())[0],
        "door_locked"
    );
    assert_eq!(
        nearest(explain(&s, "shutdoor").err().unwrap())[0],
        "shut_door"
    );
    let near = nearest(explain(&s, "zzzz").err().unwrap());
    assert!(near.len() <= 5, "{near:?}");
}

/// The files of this tree as lines of a commit.
fn tree() -> Source {
    fn walk(dir: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
            match e.is_dir() {
                true => walk(&e, out),
                false => out.push(e.to_str().unwrap().to_owned()),
            }
        }
    }
    let mut files = vec![];
    for dir in ["specs", "engine/specs/ont"] {
        walk(&Path::new(ROOT).join(dir), &mut files);
    }
    files.push(format!("{ROOT}/ontology/work.schema.json"));
    files.sort();
    let mut out = String::new();
    for f in &files {
        let path = f.strip_prefix(ROOT).unwrap().trim_start_matches('/');
        let text = std::fs::read_to_string(f).unwrap();
        text.lines()
            .for_each(|l| out += &format!("HEAD:{path}\0{l}\n"));
    }
    Source::of("HEAD here", &out).unwrap()
}

// spec: specs/ap/explain.md#R5
#[test]
fn r5_every_name_code_and_rule_of_this_tree_has_an_answer_within_the_bytes() {
    let s = tree();
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    let mut asked = 0;
    let mut ask = |what: &str, part: &str| {
        let said = explain(&s, what).unwrap_or_else(|e| panic!("{what}: {}", e.detail));
        assert!(said.len() <= BYTES, "{what}: {} bytes", said.len());
        assert!(
            said.contains(part) && said.ends_with('\n'),
            "{what}: {said}"
        );
        asked += 1;
    };
    for kind in ["object_types", "action_types", "functions", "views"] {
        for name in schema[kind].as_object().unwrap().keys() {
            ask(name, "example: ont ");
        }
    }
    for (action, a) in schema["action_types"].as_object().unwrap() {
        for c in a["submission_criteria"].as_array().into_iter().flatten() {
            let code = c["code"].as_str().unwrap();
            // A few codes are also the name of a function or a type.
            if schema["functions"].get(code).is_none() && schema["object_types"].get(code).is_none()
            {
                ask(code, "refused by the action ");
            }
        }
        assert!(!action.is_empty());
    }
    for (what, part) in [
        ("deliver R16", "specs/ap/deliver.md#R16"),
        ("engine/specs/ont/action.md#R114", "not_granted"),
        ("check_not_passed", "specs/ap/merge.md#R2: "),
        ("not_granted", "next: ap explain "),
        ("lane", "property of "),
        ("stopped", "value of "),
    ] {
        ask(what, part);
    }
    assert!(asked > 400, "{asked}");
}

/// The host: files, and what `git grep` answers for each directory.
#[derive(Default)]
struct Git {
    files: BTreeMap<String, String>,
    answers: BTreeMap<String, (bool, String)>,
    calls: Vec<Vec<String>>,
    envs: Vec<Vec<(String, String)>>,
}
impl System for Git {
    fn call(&mut self, program: &str, args: &[String], _: &Value, _: u64) -> Answer {
        self.call_env_limit(program, args, &Value::Null, 0, 0, &[])
    }
    fn call_env_limit(
        &mut self,
        program: &str,
        args: &[String],
        _: &Value,
        _: u64,
        _: u64,
        env: &[(&str, &str)],
    ) -> Answer {
        assert_eq!(program, "git", "no store and no network is asked");
        self.calls.push(args.to_vec());
        self.envs.push(
            env.iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        );
        let dir = &args[args.iter().position(|a| a == "-C").unwrap() + 1];
        let (success, text) = self.answers.get(dir).cloned().unwrap_or_default();
        Ok(Reply {
            success,
            exit: None,
            bytes: text.clone().into_bytes(),
            stdout: text.into_bytes(),
        })
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        let found = self.files.get(path).map(|t| t.clone().into_bytes());
        found.ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }
}
fn delivered() -> Git {
    let mut g = Git::default();
    let request = json!({"repository": "o/house", "state": "/state"});
    g.files.insert(
        "/etc/agent-platform/deliver.json".into(),
        request.to_string(),
    );
    let record = json!({"end": "installed", "tip": "a".repeat(40)});
    g.files
        .insert("/state/last.json".into(), record.to_string());
    g
}

// spec: specs/ap/explain.md#R6
#[test]
fn r6_the_source_is_the_installed_commit_else_head_of_the_working_directory() {
    let lines = printed(&[("specs/ap/house.md", HOUSE)]);
    let mut g = delivered();
    g.answers
        .insert("/state/house".into(), (true, lines.clone()));
    let said = explain(
        &read(&mut g, false).unwrap_or_else(|e| panic!("{}", e.code)),
        "house R1",
    )
    .unwrap();
    assert!(said.contains("#R1 (installed "), "{said}");
    assert_eq!(g.calls.len(), 1);
    // The commit is the one the program was built from, or the one the record names: never a branch.
    let commit = &g.calls[0][g.calls[0].iter().position(|a| a == "--").unwrap() - 1];
    assert!(
        commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "{commit}"
    );
    // With `--here`, without a delivery, or with a clone that has neither commit: HEAD of the working directory.
    g.answers.insert(".".into(), (true, lines));
    let here = |g: &mut Git, here: bool| {
        explain(
            &read(g, here).unwrap_or_else(|e| panic!("{}", e.code)),
            "house R1",
        )
        .unwrap()
    };
    assert!(here(&mut g, true).contains("(HEAD here)"));
    g.answers.remove("/state/house");
    assert!(here(&mut g, false).contains("(HEAD here)"));
    g.files.clear();
    assert!(here(&mut g, false).contains("(HEAD here)"));
    g.answers.clear();
    let e = read(&mut g, false).err().unwrap();
    assert_eq!(
        (e.code, e.field.as_str()),
        ("source_unreadable", "repository")
    );
    // A failed git grep with stdout is never parsed as a valid source.
    g.answers.insert(
        ".".into(),
        (false, printed(&[("specs/ap/house.md", HOUSE)])),
    );
    let e = read(&mut g, true).err().unwrap();
    assert_eq!(
        (e.code, e.field.as_str()),
        ("source_unreadable", "repository")
    );
    // Installed clone passes safe.directory=<dir>; HEAD here never passes safe.directory=. and both
    // disable fsmonitor, pager, textconv and format-breaking grep config.
    let mut g = delivered();
    g.answers.insert(
        "/state/house".into(),
        (true, printed(&[("specs/ap/house.md", HOUSE)])),
    );
    g.answers
        .insert(".".into(), (true, printed(&[("specs/ap/house.md", HOUSE)])));
    read(&mut g, false).unwrap();
    read(&mut g, true).unwrap();
    assert_eq!(g.calls.len(), 2);
    assert!(g.calls[0].contains(&"safe.directory=/state/house".to_owned()));
    assert!(
        !g.calls[1].iter().any(|a| a.starts_with("safe.directory=")),
        "{:?}",
        g.calls[1]
    );
    for call in &g.calls {
        for flag in [
            "--no-pager",
            "core.fsmonitor=false",
            "grep.column=false",
            "grep.heading=false",
            "grep.break=false",
            "grep.patternType=basic",
            "grep.fallbackToNoIndex=false",
            "--no-textconv",
        ] {
            assert!(call.contains(&flag.to_owned()), "{flag}: {call:?}");
        }
    }
    for env in &g.envs {
        assert!(
            env.contains(&("GIT_NO_LAZY_FETCH".to_owned(), "1".to_owned())),
            "{env:?}"
        );
    }
}

// spec: specs/ap/explain.md#R7
#[test]
fn r7_a_refusal_names_the_command_only_where_a_rule_names_its_code() {
    let refusal = |code: &str| json!({"error": {"code": code, "field": "head", "detail": null}});
    let mut g = delivered();
    g.answers
        .insert("/state/house".into(), (true, String::new()));
    let v = pointed(&mut g, refusal("check_not_passed"));
    assert_eq!(
        v,
        json!({"error": {"code": "check_not_passed", "field": "head", "detail": null, "explain": "ap explain check_not_passed"}})
    );
    assert_eq!(g.calls.len(), 1);
    // No rule: the refusal is as it was. A code many rules share, and a host without a delivery, ask nothing.
    g.answers.clear();
    assert_eq!(
        pointed(&mut g, refusal("check_not_passed")),
        refusal("check_not_passed")
    );
    g.calls.clear();
    for code in ["usage", "invalid_input", "a b", ""] {
        assert_eq!(pointed(&mut g, refusal(code)), refusal(code));
    }
    assert_eq!(
        pointed(&mut Git::default(), refusal("held")),
        refusal("held")
    );
    assert!(g.calls.is_empty());
}

// spec: specs/ap/explain.md#R8
#[test]
fn r8_the_command_reads_the_repository_it_stands_in_and_refuses_other_arguments() {
    let ap = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ap"));
        c.arg("explain")
            .args(args)
            .env("AP_CALLS_LOG", "")
            .current_dir(ROOT)
            .output()
            .unwrap()
    };
    let out = ap(&["--here", "status", "R1"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stdout
            .starts_with(b"specs/ap/status.md#R1 (HEAD here)\n- R1: ")
    );
    for args in [
        &[][..],
        &["--here"],
        &["-x"],
        &[" -x"],
        &["#-x"],
        &["a\nb"],
        &["one", "--here"],
        &[""],
        &["#"],
        &[","],
        &["`"],
        &[" # , "],
        &["@foo"],
        &["@"],
        &["deliver", "r83"],
        &["deliver", "83"],
        &["deliver", "R83", "extra"],
        &["R1", "R2"],
    ] {
        let out = ap(args);
        let e: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(
            (out.status.code(), &e["error"]["code"], &e["error"]["field"]),
            (Some(2), &json!("usage"), &json!("args")),
            "{args:?}"
        );
        assert!(out.stdout.is_empty());
    }
    // Direct library calls refuse the same malformed inputs instead of matching empty quotes.
    let with_empty = Source::of(
        "x",
        &printed(&[("specs/ap/house.md", "- R1: Both \"\" and `` stay empty.\n")]),
    )
    .unwrap();
    for bad in [
        "#",
        ",",
        "`",
        "@foo",
        "@",
        " -x",
        "#-x",
        "house r1",
        "house 1",
        "house R1 extra",
        "R1 R2",
    ] {
        let e = explain(&with_empty, bad)
            .err()
            .unwrap_or_else(|| panic!("{bad:?}"));
        assert_eq!((e.code, e.field.as_str()), ("usage", "args"), "{bad:?}");
    }
    let out = ap(&["--here", "no_such_code_at_all"]);
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        (out.status.code(), &e["error"]["code"]),
        (Some(2), &json!("unknown_name"))
    );
}
