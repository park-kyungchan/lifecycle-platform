#![allow(clippy::expect_used, clippy::unwrap_used)]
//! CLI contract tests for `ont pg check-ddl | refresh-ddl | rollback-ddl`
//! (`SF3-1`, `SF3-2`, `MF3-4`, `N4-6`).
use ont::cli::run;
use serde_json::Value;
use std::io::Cursor;

fn invoke(args: &[&str]) -> (i32, Value) {
    let argv: Vec<String> = args.iter().copied().map(String::from).collect();
    let out = run(&argv, Cursor::new(Vec::<u8>::new()), 0, 0);
    let val: Value = serde_json::from_str(out.stdout.trim())
        .unwrap_or_else(|e| panic!("non-JSON stdout ({e}): {:?}", out.stdout));
    (out.code, val)
}

#[test]
fn ont_help_lists_pg_subcommands_without_now_or_password() {
    // spec: specs/ont/cli.md#R17
    let (code, val) = invoke(&["help"]);
    assert_eq!(code, 0);
    let cmds = val["commands"].as_array().expect("commands array");
    for name in [
        "pg check-ddl",
        "pg refresh-ddl",
        "pg rollback-ddl",
        "pg reconcile-indexes",
    ] {
        let entry = cmds
            .iter()
            .find(|c| c["command"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("missing {name} in ont help"));
        let opts: Vec<&str> = entry["options"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            !opts.contains(&"--password"),
            "{name} must not accept --password"
        );
        assert!(!opts.contains(&"--now"), "{name} must not accept --now");
        if name == "pg refresh-ddl" {
            for required in [
                "--batch-sleep-ms",
                "--clear-rollback-hold",
                "--allow-unverified-restore",
                "--verified-backup",
            ] {
                assert!(opts.contains(&required), "missing {required} on {name}");
            }
            assert!(
                !opts.contains(&"--reason"),
                "{name} must not accept --reason"
            );
        }
        if name == "pg rollback-ddl" {
            for required in ["--reason", "--verified-backup"] {
                assert!(opts.contains(&required), "missing {required} on {name}");
            }
        }
        if name == "pg check-ddl" {
            assert!(
                !opts.contains(&"--reason"),
                "{name} must not accept --reason"
            );
        }
    }
}

#[test]
fn ont_pg_rejects_now_password_store_and_cross_command_flags() {
    for bad in [
        &["pg", "check-ddl", "--now", "123"][..],
        &["pg", "reconcile-indexes", "--now", "123"][..],
        &["pg", "reconcile-indexes", "--password", "secret"][..],
        &["pg", "reconcile-indexes", "--store", "/tmp"][..],
        &["pg", "reconcile-indexes", "--dry-run"][..],
        &["pg", "reconcile-indexes", "--verified-backup", "/tmp/x"][..],
        &["pg", "refresh-ddl", "--now", "123"][..],
        &["pg", "rollback-ddl", "--now", "123"][..],
        &["pg", "check-ddl", "--password", "secret"][..],
        &["pg", "check-ddl", "--store", "/tmp"][..],
        &["pg", "check-ddl", "--drop-column"][..],
        &["pg", "check-ddl", "--reason", "pack-upgrade"][..],
        &["pg", "refresh-ddl", "--reason", "pack-upgrade"][..],
        &["pg", "rollback-ddl", "--batch-sleep-ms", "10"][..],
    ] {
        let (code, val) = invoke(bad);
        assert_eq!(code, 2, "expected refusal for {bad:?}, got {val}");
        assert_eq!(
            val["code"].as_str(),
            Some("invalid_argument"),
            "{bad:?}: {val}"
        );
    }
}

#[test]
fn ont_pg_validates_numeric_and_enum_bounds_before_connecting() {
    for bad in [
        &["pg", "refresh-ddl", "--batch-size", "0"][..],
        &["pg", "refresh-ddl", "--batch-size", "5001"][..],
        &["pg", "refresh-ddl", "--batch-sleep-ms", "5001"][..],
        &["pg", "refresh-ddl", "--lock-timeout-ms", "50"][..],
        &["pg", "refresh-ddl", "--mode", "bogus"][..],
        &["pg", "rollback-ddl", "--target", "bogus"][..],
        &["pg", "rollback-ddl", "--reason", "bogus"][..],
        &["pg", "rollback-ddl", "--domain", "--dry-run"][..],
        &[
            "pg",
            "rollback-ddl",
            "--sql-store",
            "--dry-run",
            "--sql-store",
            "/tmp/store",
        ][..],
        &["pg", "check-ddl", "--pg-port", "0"][..],
    ] {
        let (code, val) = invoke(bad);
        assert_eq!(code, 2, "expected refusal for {bad:?}, got {val}");
        assert_eq!(
            val["code"].as_str(),
            Some("invalid_argument"),
            "{bad:?}: {val}"
        );
    }
}

#[test]
fn ont_pg_refuses_sqlite_store_without_backend_json() {
    let dir = std::env::temp_dir().join(format!("ont-pg-sqlite-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (code, val) = invoke(&["pg", "check-ddl", "--sql-store", dir.to_str().unwrap()]);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(code, 2, "got {val}");
    assert_eq!(val["code"].as_str(), Some("store_failure"));
}

#[test]
fn ont_pg_rollback_rejects_verified_backup_with_operator_reason() {
    // W10C-F10 / R17: option combo validation runs BEFORE resolving backend.json or connecting.
    let dir = std::env::temp_dir().join(format!("ont-pg-rb-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (code, val) = invoke(&[
        "pg",
        "rollback-ddl",
        "--sql-store",
        dir.to_str().unwrap(),
        "--reason",
        "operator",
        "--verified-backup",
        "/var/lib/agent-platform/pg/ddl-backups/x.verify.json",
    ]);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(code, 2, "got {val}");
    assert_eq!(val["code"].as_str(), Some("invalid_argument"));
}

#[test]
fn verifier_rejects_path_outside_canonical_root() {
    let p = std::path::Path::new("/tmp/not-allowed-manifest.json");
    let err = ont::pg_ddl::load_verified_backup(p).expect_err("must refuse outside root");
    assert_eq!(err.code, "pg_backup_invalid");
}
