use std::{
    ffi::OsStr,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    process::Command,
};

use ap::calls::{append_at, format_line};
use serde_json::{Value, json};

fn tmp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ap-calls-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    assert!(fs::create_dir_all(&dir).is_ok());
    dir
}

fn parse(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or(Value::Null)
}

fn fmt(at: &str, verb: &str, args: &[&str], session: Option<&str>) -> Value {
    let os: Vec<&OsStr> = args.iter().map(|s| OsStr::new(*s)).collect();
    parse(&format_line(
        at.to_owned(),
        verb,
        &os,
        session.map(str::to_owned),
    ))
}

#[test]
fn format_filters_word_and_options() {
    // spec: specs/ap/calls.md#R1 // spec: specs/ap/calls.md#R2
    let at = "2026-12-29T00:00:00Z";
    let v = fmt(
        at,
        "intent",
        &[
            "check-design",
            "--strict",
            "--store=/secret",
            "--k=v",
            "--Bad",
            "--a_b",
            "---x",
            "--1a",
            "--abcdefghijklmnopqrstuvwxy",
            "x",
            "/p",
            "--",
            "--after",
        ],
        Some("s-1:a"),
    );
    assert_eq!(v["word"], json!("check-design"));
    assert_eq!(v["options"], json!(["strict", "store"]));
    assert_eq!(v["session"], json!("s-1:a"));
    let many = vec!["--text"; 20];
    let v2 = fmt(at, "status", &many, None);
    assert_eq!(
        (&v2["word"], v2["options"].as_array().map(Vec::len)),
        (&Value::Null, Some(16))
    );
    // Verbs without words of their own and invalid word forms yield null.
    for (verb, arg) in [
        ("status", "alpha-report"),
        ("explain", "deliver"),
        ("check", "my-repo"),
        ("fn", "sql_open_questions"),
        ("unknown", "check-design"),
        ("policy", "a"),
        ("policy", "abcdefghijklmnopq"),
        ("policy", "Check"),
        ("policy", "-check"),
        ("policy", "a/b"),
    ] {
        assert_eq!(
            fmt(at, verb, &[arg], None)["word"],
            Value::Null,
            "{verb} {arg}"
        );
    }
    let rw = fmt(
        at,
        "policy",
        &["guard", "--base=main", "--head", "/b"],
        None,
    );
    assert_eq!(
        (&rw["word"], &rw["options"]),
        (&json!("guard"), &json!(["base", "head"]))
    );
    // Known limit: a value shaped like an option cannot be told from an option without a table.
    let rs = fmt(at, "check", &[".", "--reason", "--private-note"], None);
    assert_eq!(rs["options"], json!(["reason", "private-note"]));
}

#[test]
fn append_mode_rotate_and_symlink() {
    // spec: specs/ap/calls.md#R1 // spec: specs/ap/calls.md#R3
    let dir = tmp("io");
    let log = dir.join("calls.jsonl");
    append_at(&log, "{\"a\":1}\n");
    assert_eq!(
        fs::metadata(&log)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0),
        0o600
    );
    assert!(fs::write(&log, vec![b'x'; 8 * 1024 * 1024 + 1]).is_ok());
    append_at(&log, "{\"b\":2}\n");
    assert_eq!(
        fs::read_to_string(&log).ok().as_deref(),
        Some("{\"b\":2}\n")
    );
    assert_eq!(
        fs::metadata(dir.join("calls.jsonl.1"))
            .map(|m| m.len())
            .ok(),
        Some(8 * 1024 * 1024 + 1)
    );
    let (target, link) = (dir.join("target"), dir.join("link.jsonl"));
    assert!(fs::write(&target, "keep").is_ok() && symlink(&target, &link).is_ok());
    append_at(&link, "{\"c\":3}\n");
    assert_eq!(fs::read_to_string(&target).ok().as_deref(), Some("keep"));
    // FIFO is never written to.
    let fifo = dir.join("pipe.jsonl");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .is_ok_and(|s| s.success())
    );
    append_at(&fifo, "{\"d\":4}\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_logs_known_verb_and_ignores_errors() {
    // spec: specs/ap/calls.md#R1 // spec: specs/ap/calls.md#R2
    let (dir, bin) = (tmp("cli"), env!("CARGO_BIN_EXE_ap"));
    let log = dir.join("calls.jsonl");
    let out = Command::new(bin)
        .arg("version")
        .env("AP_CALLS_LOG", &log)
        .env("AP_SESSION", "bad space")
        .env("CLAUDE_CODE_SESSION_ID", "sess_1.2:a-b")
        .output();
    assert!(out.is_ok_and(|o| o.status.success() && o.stderr.is_empty()));
    let _ = Command::new(bin)
        .arg("--version")
        .env("AP_CALLS_LOG", &log)
        .output();
    let lines = fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(lines.lines().count(), 1);
    let v = parse(lines.trim());
    assert_eq!(
        (&v["verb"], &v["session"]),
        (&json!("version"), &json!("sess_1.2:a-b"))
    );
    assert!(
        Command::new(bin)
            .arg("version")
            .env("AP_CALLS_LOG", dir.join("no/such/calls.jsonl"))
            .output()
            .is_ok_and(|o| o.status.success() && o.stderr.is_empty())
    );
    // Empty AP_CALLS_LOG disables logging.
    assert!(
        Command::new(bin)
            .arg("version")
            .env("AP_CALLS_LOG", "")
            .output()
            .is_ok_and(|o| o.status.success() && o.stderr.is_empty())
    );
    let _ = fs::remove_dir_all(&dir);
}
