//! `ap unit < request.json`: the refusal of a request with `op`, and the forms and verbs that reach
//! no verb (`specs/ap/unit.md` R1, `specs/ap/verbs.md` R4).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::unit::execute;
use serde_json::{Value, json};
use std::process::Command;

/// `ap` with `args`, `input` on standard input: exit, stdout, stderr.
fn ap(args: &[&str], input: &[u8]) -> (Option<i32>, Vec<u8>, Vec<u8>) {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // A form that reads no standard input may exit before the write: a broken pipe is no failure.
    let _ = child.stdin.take().unwrap().write_all(input);
    let out = child.wait_with_output().unwrap();
    (out.status.code(), out.stdout, out.stderr)
}

const UNKNOWN: &[u8] = b"{\"error\":{\"code\":\"usage\",\"field\":\"args\"}}\n";
const MAIN_USAGE: &[u8] =
    b"{\"error\":{\"code\":\"usage\",\"field\":\"args\",\"hint\":\"Usage: ap <verb> [< request.json]\"}}\n";

// ---- I1 a request of the unit object -----------------------------------------------------------

// spec: specs/ap/unit.md#R1
#[test]
fn i1_a_request_with_the_member_op_names_the_op_as_the_first_argument() {
    const SAID: &str = "ap unit <op> < request.json: the op is the first argument";
    let object = json!({"op": "amend", "request_id": "m", "agent": "lead", "session": "s",
        "unit": "u-one"});
    let with_case = json!({"case": "/srv/cases/tc-1.json", "op": "add", "agent": "lead"});
    for r in [object.clone(), with_case] {
        let e = execute(&r);
        assert_eq!(
            (e.code, e.field.as_str(), &e.detail),
            ("usage", "op", &json!(SAID)),
            "{r}"
        );
    }
    let (code, stdout, stderr) = ap(&["unit"], object.to_string().as_bytes());
    assert_eq!((code, stdout.is_empty()), (Some(2), true));
    let e: Value = serde_json::from_slice(&stderr).unwrap();
    assert_eq!(
        (
            &e["error"]["code"],
            &e["error"]["field"],
            &e["error"]["detail"]
        ),
        (&json!("usage"), &json!("op"), &json!(SAID))
    );
}

// ---- What reaches no verb ----------------------------------------------------------------------

// spec: specs/ap/unit.md#R1
// spec: specs/ap/verbs.md#R4
#[test]
fn r1_a_request_without_op_or_no_json_is_refused_as_no_verb() {
    for input in [
        &br#"{"bogus":1}"#[..],
        br#"{"case":"cases/tc-1.json"}"#,
        br"{}",
        br"[]",
        br#""case""#,
        b"not json",
        b"",
    ] {
        let said = String::from_utf8_lossy(input);
        assert_eq!(
            ap(&["unit"], input),
            (Some(2), vec![], UNKNOWN.to_vec()),
            "{said}"
        );
    }
}

// spec: specs/ap/verbs.md#R4
#[test]
fn r4_the_removed_verbs_and_the_page_forms_of_unit_reach_no_verb() {
    let page = "/srv/task/PAGE.md";
    for args in [
        &["unit", page][..],
        &["unit", "--compose-only", page][..],
        &["unit", "--compose-only"][..],
        &["unit", "no-such-word"][..],
    ] {
        assert_eq!(
            ap(args, br#"{"case":"/x.json"}"#),
            (Some(2), vec![], UNKNOWN.to_vec()),
            "ap {args:?}"
        );
    }
    for args in [
        &["accept", page][..],
        &["accept", "--help"][..],
        &["backlog", "task"][..],
        &["backlog", "--help"][..],
        &["row"][..],
        &["row", "--help"][..],
        &["state", "/srv/task"][..],
        &["state", "--help"][..],
    ] {
        assert_eq!(
            ap(args, br#"{"case":"/x.json"}"#),
            (Some(2), vec![], MAIN_USAGE.to_vec()),
            "ap {args:?}"
        );
    }
    let help = String::from_utf8(ap(&["--help"], b"").1).unwrap();
    for verb in ["accept", "backlog", "row", "state"] {
        assert!(!help.contains(&format!("  {verb}: ")), "{verb}: {help}");
    }
    assert!(
        !help.contains("<page>") && !help.contains("compose-only"),
        "{help}"
    );
}
