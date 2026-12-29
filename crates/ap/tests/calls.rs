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

#[test]
fn format_filters_word_and_options() {
    // spec: specs/ap/calls.md#R1 // spec: specs/ap/calls.md#R2
    let at = "2026-12-29T00:00:00Z".to_owned();
    let v = parse(&format_line(
        at.clone(),
        "intent",
        &["check-design", "--strict", "--k=v", "x", "/p", "--", "--a"].map(OsStr::new),
        Some("s-1:a".into()),
    ));
    assert_eq!(
        (&v["word"], &v["options"], &v["session"]),
        (&json!("check-design"), &json!(["strict"]), &json!("s-1:a"))
    );
    let many: Vec<&OsStr> = std::iter::repeat_n(OsStr::new("--opt"), 20).collect();
    let v2 = parse(&format_line(at.clone(), "status", &many, None));
    assert_eq!(
        (&v2["word"], v2["options"].as_array().map(Vec::len)),
        (&Value::Null, Some(16))
    );
    let long = "a".repeat(65);
    let v3 = parse(&format_line(at, "status", &[OsStr::new(&long)], None));
    assert_eq!(v3["word"], Value::Null);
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
    let _ = fs::remove_dir_all(&dir);
}
