//! `ap --help` lists the verbs the command dispatches, each with its request form and the heading of
//! the README section that documents it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use std::{collections::BTreeSet, process::Command};

/// The variable that names the file of the skips of `./check` (`specs/ap/check.md` R22).
const CHECK_SKIPS: &str = "CHECK_SKIPS";
/// A test that cannot run here notes its row's id (`ci/skips.json`) as one line of the file `var`
/// names, when that is set and not empty (`specs/ap/check.md` R22).
fn skipped(var: &str, id: &str) {
    let Some(path) = std::env::var_os(var).filter(|p| !p.is_empty()) else {
        return;
    };
    let options = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path);
    let mut file = options.expect(var);
    std::io::Write::write_all(&mut file, format!("{id}\n").as_bytes()).expect(var);
}

fn ap(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(args)
        .env("AP_CALLS_LOG", "")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap()
}
/// The words that follow `needle` in `source`, each between double quotes, as the content check
/// (`ci/check-content.py`) reads the dispatch: `arg == "gate"`, `args[0] == "version"`.
fn quoted_after(source: &str, needle: &str, out: &mut BTreeSet<String>) {
    for part in source.split(needle).skip(1) {
        let word: String = part
            .strip_prefix('"')
            .unwrap_or("")
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if word.starts_with(|c: char| c.is_ascii_lowercase()) {
            out.insert(word);
        }
    }
}
// spec: specs/ap/verbs.md#R1
// spec: specs/ap/verbs.md#R2
#[test]
fn r2_help_lists_every_verb() {
    let help = ap(&["--help"]);
    assert!(help.status.success());
    assert_eq!(help.stdout, ap(&["-h"]).stdout, "-h differs from --help");
    let help = String::from_utf8(help.stdout).unwrap();
    // One line per verb: `<verb>: <request form> (README "<heading>")`.
    let mut listed = vec![];
    for line in help.lines().filter(|l| l.contains(" (README \"")) {
        let (verb, rest) = line.trim().split_once(": ").unwrap();
        let (form, heading) = rest.rsplit_once(" (README \"").unwrap();
        assert!(!form.is_empty(), "{line}");
        listed.push((
            verb.to_owned(),
            heading.strip_suffix("\")").unwrap().to_owned(),
        ));
    }
    assert!(!listed.is_empty(), "no verb listed:\n{help}");
    let names: BTreeSet<_> = listed.iter().map(|(v, _)| v.clone()).collect();
    assert_eq!(names.len(), listed.len(), "a verb is listed twice");

    // Every listed verb answers its own help.
    for (verb, _) in &listed {
        let answer = ap(&[verb, "--help"]);
        assert_eq!(answer.status.code(), Some(0), "ap {verb} --help");
        assert!(!answer.stdout.is_empty(), "ap {verb} --help prints nothing");
    }

    // Every verb the dispatch knows is listed.
    let mut dispatched = BTreeSet::new();
    let source = include_str!("../src/main.rs");
    quoted_after(source, "arg == ", &mut dispatched);
    quoted_after(source, "args[0] == ", &mut dispatched);
    quoted_after(source, "args[0] != ", &mut dispatched);
    assert!(dispatched.contains("gate") && dispatched.contains("version"));
    let missing: Vec<_> = dispatched.difference(&names).collect();
    assert!(missing.is_empty(), "dispatched and not listed: {missing:?}");

    // Every heading the help names is a `##` heading of the README.
    let readme = include_str!("../README.md");
    let headings: BTreeSet<_> = readme
        .lines()
        .filter_map(|l| l.strip_prefix("## "))
        .collect();
    for (verb, heading) in &listed {
        assert!(
            headings.contains(heading.as_str()),
            "{verb}: no `## {heading}` in the README"
        );
    }
}

// spec: specs/ap/status.md#R23
#[test]
fn r23_the_help_of_status_names_the_wait_form() {
    let form =
        "ap status --wait <intent> [--timeout <seconds>] [--since-seq <seq>] [--store <path>]";
    let help = String::from_utf8(ap(&["--help"]).stdout).unwrap();
    assert!(help.contains(form));
    let status = String::from_utf8(ap(&["status", "--help"]).stdout).unwrap();
    assert!(status.contains(form));
}

// spec: specs/ap/status.md#R34
#[test]
fn r34_the_help_of_status_names_the_indicators_form() {
    let form = "ap status --indicators [<intent>] [--text] [--store <path>]";
    let help = String::from_utf8(ap(&["--help"]).stdout).unwrap();
    assert!(help.contains(form));
    let status = String::from_utf8(ap(&["status", "--help"]).stdout).unwrap();
    assert!(status.contains(form));
}

// spec: specs/ap/status.md#R43
#[test]
fn r43_the_help_of_status_names_the_brief_and_requests_forms() {
    let form = "ap status --brief [<intent>] [--directory <absolute path>] [--store <path>]";
    let help = String::from_utf8(ap(&["--help"]).stdout).unwrap();
    assert!(help.contains(form));
    let status = String::from_utf8(ap(&["status", "--help"]).stdout).unwrap();
    assert!(status.contains(form));
    assert!(status.contains("<key> [--requests | --full]"));
}

// spec: specs/ap/verbs.md#R4
#[test]
fn verbs_r4_an_argument_list_that_reaches_no_verb_is_refused_usage() {
    let refusal =
        b"{\"error\":{\"code\":\"usage\",\"field\":\"args\",\"hint\":\"Usage: ap <verb> [< request.json]\"}}\n";
    for args in [
        &[][..],
        &["install"][..],
        &["doctor"][..],
        &["render"][..],
        &["orchestrate", "status"][..],
        &["wave", "plan"][..],
        &["program", "status"][..],
        &["lead", "start"][..],
        &["work"][..],
        &["work", "--help"][..],
        &["unit"][..],
        &["unit", "--help"][..],
        &["unit", "run", "u1"][..],
        &["no-such-verb"][..],
        &["--help", "run"][..],
        &["-h", "x"][..],
        &["help", "run"][..],
        &["help", "--help"][..],
        &["--version", "x"][..],
        &["version", "x"][..],
        &["version", "help"][..],
    ] {
        let answer = ap(args);
        assert_eq!(answer.status.code(), Some(2), "ap {args:?}");
        assert!(answer.stdout.is_empty(), "ap {args:?}");
        assert_eq!(answer.stderr, refusal, "ap {args:?}");
    }
}

// spec: specs/ap/verbs.md#R4
#[test]
fn verbs_r4_horizon_function_is_retired_with_exit_2() {
    let answer = Command::new(env!("CARGO_BIN_EXE_ap"))
        .env("ONT_FN_NAME", "horizon")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(answer.status.code(), Some(2));
    assert!(answer.stdout.is_empty());
    assert_eq!(
        answer.stderr,
        b"{\"error\":{\"code\":\"function_retired\",\"field\":\"horizon\",\"detail\":null}}\n"
    );
}

// spec: specs/ap/verbs.md#R4
#[test]
fn verbs_r4_unit_is_retired_and_not_listed_in_help() {
    let refusal =
        b"{\"error\":{\"code\":\"usage\",\"field\":\"args\",\"hint\":\"Usage: ap <verb> [< request.json]\"}}\n";
    for args in [
        &["unit"][..],
        &["unit", "--help"][..],
        &["unit", "write", "u-example"][..],
    ] {
        let answer = ap(args);
        assert_eq!(answer.status.code(), Some(2), "ap {args:?}");
        assert!(answer.stdout.is_empty(), "ap {args:?}");
        assert_eq!(answer.stderr, refusal, "ap {args:?}");
    }
    let help = String::from_utf8(ap(&["--help"]).stdout).unwrap();
    assert!(
        !help.lines().any(|l| l.trim_start().starts_with("unit ")),
        "{help}"
    );
}

// spec: specs/ap/verbs.md#R1
// spec: specs/ap/verbs.md#R2
#[test]
fn r1_ap_help_and_ap_request_help_match_dash_dash_help() {
    let help = ap(&["--help"]);
    let ap_help = ap(&["help"]);
    assert_eq!(ap_help.status.code(), Some(0));
    assert!(ap_help.stderr.is_empty());
    assert_eq!(
        ap_help.stdout, help.stdout,
        "ap help differs from ap --help"
    );

    let req_dash = ap(&["request", "--help"]);
    let req_help = ap(&["request", "help"]);
    assert_eq!(req_dash.status.code(), Some(0));
    assert_eq!(req_help.status.code(), Some(0));
    assert!(req_help.stderr.is_empty());
    assert_eq!(
        req_help.stdout, req_dash.stdout,
        "ap request help differs from ap request --help"
    );
    assert!(
        String::from_utf8(req_dash.stdout)
            .unwrap()
            .starts_with("Usage: ap request [--store <path>] [--text] < request.json\n")
    );

    // Other verbs keep their own meaning for `help` (e.g., `ap status help` looks up key `help`).
    let status_help = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["status", "help"])
        .env("PATH", "/nonexistent")
        .env("AP_CALLS_LOG", "")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let status_usage = ap(&["status", "--help"]);
    assert_ne!(status_help.status.code(), Some(0));
    assert_ne!(status_help.stdout, status_usage.stdout);
}

// spec: specs/ap/verbs.md#R1
// spec: specs/ap/verbs.md#R2
#[test]
fn verbs_r1_r2_the_list_begins_with_the_usage_and_a_verb_without_a_usage_prints_its_line() {
    let help = String::from_utf8(ap(&["-h"]).stdout).unwrap();
    let mut lines = help.lines();
    assert_eq!(lines.next(), Some("Usage: ap <verb> [< request.json]"));
    assert_eq!(
        lines.next(),
        Some("Verbs; the section is of crates/ap/README.md:")
    );
    let line = help.lines().find(|l| l.starts_with("  version: ")).unwrap();
    let answer = ap(&["version", "--help"]);
    assert_eq!(answer.status.code(), Some(0), "ap version --help");
    assert_eq!(answer.stdout, format!("{line}\n").into_bytes());
}

// spec: specs/ap/verbs.md#R5
#[test]
fn verbs_r5_an_answer_that_cannot_be_written_exits_4() {
    let Ok(full) = std::fs::OpenOptions::new().write(true).open("/dev/full") else {
        eprintln!("skipped: no /dev/full");
        skipped(CHECK_SKIPS, "help-dev-full");
        return;
    };
    for args in [
        &["--version"][..],
        &["--help"][..],
        &["help"][..],
        &["version", "--help"][..],
        &["request", "help"][..],
    ] {
        let answer = Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(args)
            .env("AP_CALLS_LOG", "")
            .stdin(std::process::Stdio::null())
            .stdout(full.try_clone().unwrap())
            .output()
            .unwrap();
        assert_eq!(answer.status.code(), Some(4), "ap {args:?}");
        assert_eq!(
            answer.stderr, b"{\"error\":{\"code\":\"io_error\",\"field\":\"stdout\"}}\n",
            "ap {args:?}"
        );
    }
}

// spec: specs/ap/deliver.md#R10
// spec: specs/ap/deliver.md#R75
#[test]
fn r10_r75_the_help_names_deliver_accepts() {
    let form = "deliver accepts --clone <dir> <commit>";
    let all = String::from_utf8(ap(&["--help"]).stdout).unwrap();
    let line = all
        .lines()
        .find(|l| l.trim_start().starts_with("deliver: "))
        .unwrap();
    assert!(line.contains(form), "{line}");
    let deliver = String::from_utf8(ap(&["deliver", "--help"]).stdout).unwrap();
    assert!(deliver.contains(&format!("ap {form}")), "{deliver}");
}

// spec: specs/ap/merge.md#R1
// spec: specs/ap/verbs.md#R1
// spec: specs/ap/verbs.md#R2
#[test]
fn merge_r1_the_help_names_merge_and_its_forms() {
    let all = String::from_utf8(ap(&["--help"]).stdout).unwrap();
    let line = all
        .lines()
        .find(|l| l.trim_start().starts_with("merge: "))
        .unwrap();
    assert!(
        line.contains("merge request|run|status|withdraw|approve"),
        "{line}"
    );
    let merge = String::from_utf8(ap(&["merge", "--help"]).stdout).unwrap();
    for form in [
        "ap merge request < request.json",
        "ap merge run [--once | --trunk <key>]",
        "ap merge status [--text]",
        "ap merge withdraw < request.json",
        "ap merge approve < request.json",
    ] {
        assert!(merge.contains(form), "{form} missing from:\n{merge}");
    }
}

// spec: specs/ap/merge.md#R16
#[test]
fn merge_r16_gate_help_omits_merge() {
    let all = String::from_utf8(ap(&["--help"]).stdout).unwrap();
    let line = all
        .lines()
        .find(|l| l.trim_start().starts_with("gate: "))
        .unwrap();
    assert!(line.contains("ap gate < request.json"), "{line}");
    assert!(!line.contains("merge"), "{line}");

    let gate = String::from_utf8(ap(&["gate", "--help"]).stdout).unwrap();
    assert!(gate.contains("Usage: ap gate < request.json"), "{gate}");
    assert!(!gate.contains("ap gate merge"), "{gate}");
}
// spec: specs/ap/status.md#R63
// spec: specs/ap/status.md#R64
#[test]
fn r63_r64_status_help_and_readme_name_first_rules_and_bounds() {
    let help = String::from_utf8(ap(&["status", "--help"]).stdout).unwrap();
    assert!(
        help.contains("3,072") && help.contains("1,024") && help.contains("00."),
        "ap status --help must describe the 00. first-rules 3,072-byte block and 1,024-byte body:\n{help}"
    );
    for stale in [
        "in at most 2 KB",
        "2,048",
        "5,120",
        "sql_front_door",
        "sql_builder_outcomes",
        "left out",
    ] {
        assert!(
            !help.contains(stale),
            "ap status --help must not claim stale brief text `{stale}`:\n{help}"
        );
    }
    let readme = include_str!("../README.md");
    let section = readme
        .split("## The status\n")
        .nth(1)
        .unwrap()
        .split("\n## ")
        .next()
        .unwrap();
    assert!(
        section.contains("3,072") && section.contains("1,024") && section.contains("00."),
        "crates/ap/README.md ## The status must describe the 00. first-rules 3,072-byte block and 1,024-byte body:\n{section}"
    );
    for stale in [
        "prints in at most 2 KB",
        "2,048",
        "5,120",
        "sql_front_door",
        "sql_builder_outcomes",
        "left out:",
    ] {
        assert!(
            !section.contains(stale),
            "crates/ap/README.md ## The status must not claim stale brief text `{stale}`:\n{section}"
        );
    }
}
