//! Tests for `ap evolve` (`specs/ap/evolve.md` R1 to R7).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ap-evolve-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }

    fn write(&self, rel: &str, content: &str, executable: bool) -> PathBuf {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
        if executable {
            let mut perms = fs::metadata(&path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).unwrap();
        }
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn ap_evolve(args: &[&str], extra_env: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ap"));
    cmd.arg("evolve").args(args).stdin(Stdio::null());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn mock_suite_script() -> &'static str {
    r#"#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

subject = Path(os.environ["AP_EVOLVE_SUBJECT"]).read_text(encoding="utf-8")
cfg = json.loads(subject)
print(json.dumps({
    "suite": cfg.get("suite", "mock-suite"),
    "passed": cfg["passed"],
    "total": cfg["total"],
    "pass_rate": cfg["passed"] / cfg["total"],
    "elapsed_ms": cfg["elapsed_ms"],
    "cost_usd_micros": cfg["cost_usd_micros"],
}))
"#
}

// spec: specs/ap/evolve.md#R1
#[test]
fn r1_missing_or_invalid_arguments_refused() {
    let s = Scratch::new("r1");
    let target = s.write("target.json", "{}", false);
    let suite = s.write("suite.py", mock_suite_script(), true);

    let out = ap_evolve(&["--target", target.to_str().unwrap()], &[]);
    assert_eq!(out.status.code(), Some(2));
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(err["error"]["code"], "invalid_input");

    let out_goal = ap_evolve(
        &[
            "--target",
            target.to_str().unwrap(),
            "--goal",
            "bogus_goal",
            "--suite",
            suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out_goal.status.code(), Some(2));
    let err_goal: Value = serde_json::from_slice(&out_goal.stderr).unwrap();
    assert_eq!(err_goal["error"]["code"], "invalid_input");
    assert_eq!(err_goal["error"]["field"], "goal");

    let out_missing = ap_evolve(
        &[
            "--target",
            "/nonexistent/ap-evolve-missing-file",
            "--goal",
            "improve_accuracy",
            "--suite",
            suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out_missing.status.code(), Some(2));
    let err_missing: Value = serde_json::from_slice(&out_missing.stderr).unwrap();
    assert_eq!(err_missing["error"]["code"], "invalid_input");
    assert_eq!(err_missing["error"]["field"], "target");
}

// spec: specs/ap/evolve.md#R2
#[test]
fn r2_iteration_cap_enforced() {
    let s = Scratch::new("r2");
    let target = s.write(
        "target.json",
        r#"{"passed":18,"total":20,"elapsed_ms":100,"cost_usd_micros":50000}"#,
        false,
    );
    let suite = s.write("suite.py", mock_suite_script(), true);

    for bad in ["0", "6", "10", "-1"] {
        let out = ap_evolve(
            &[
                "--target",
                target.to_str().unwrap(),
                "--goal",
                "improve_accuracy",
                "--suite",
                suite.to_str().unwrap(),
                "--max-iterations",
                bad,
            ],
            &[],
        );
        assert_eq!(out.status.code(), Some(2), "expected refusal for {bad}");
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(err["error"]["code"], "iteration_cap_exceeded");
        assert_eq!(err["error"]["field"], "max_iterations");
    }
}

// spec: specs/ap/evolve.md#R3
// spec: specs/ap/evolve.md#R4
// spec: specs/ap/evolve.md#R5
#[test]
fn r3_r4_r5_baseline_vs_candidate_proposals_and_regression_guard() {
    let s = Scratch::new("r345");
    let base = s.write(
        "base.json",
        r#"{"passed":18,"total":20,"elapsed_ms":200,"cost_usd_micros":80000}"#,
        false,
    );
    let better_acc = s.write(
        "better_acc.json",
        r#"{"passed":20,"total":20,"elapsed_ms":210,"cost_usd_micros":85000}"#,
        false,
    );
    let faster = s.write(
        "faster.json",
        r#"{"passed":18,"total":20,"elapsed_ms":120,"cost_usd_micros":80000}"#,
        false,
    );
    let cheaper_but_worse = s.write(
        "cheaper_worse.json",
        r#"{"passed":17,"total":20,"elapsed_ms":90,"cost_usd_micros":30000}"#,
        false,
    );
    let cheaper_equal = s.write(
        "cheaper_equal.json",
        r#"{"passed":18,"total":20,"elapsed_ms":200,"cost_usd_micros":40000}"#,
        false,
    );
    let suite = s.write("suite.py", mock_suite_script(), true);

    // 1. improve_accuracy -> accept
    let out1 = ap_evolve(
        &[
            "--target",
            base.to_str().unwrap(),
            "--candidate",
            better_acc.to_str().unwrap(),
            "--goal",
            "improve_accuracy",
            "--suite",
            suite.to_str().unwrap(),
            "--max-iterations",
            "4",
        ],
        &[],
    );
    assert_eq!(
        out1.status.code(),
        Some(0),
        "{:?}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let p1: Value = serde_json::from_slice(&out1.stdout).unwrap();
    assert_eq!(p1["verdict"], "accept");
    assert_eq!(p1["reason"], "accuracy_improved");
    assert_eq!(p1["iterations_budget"], 4);
    assert_eq!(p1["delta"]["passed"], 2);
    assert_eq!(p1["baseline"]["passed"], 18);
    assert_eq!(p1["candidate"]["passed"], 20);

    // 2. reduce_latency -> accept
    let out2 = ap_evolve(
        &[
            "--target",
            base.to_str().unwrap(),
            "--candidate",
            faster.to_str().unwrap(),
            "--goal",
            "reduce_latency",
            "--suite",
            suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out2.status.code(), Some(0));
    let p2: Value = serde_json::from_slice(&out2.stdout).unwrap();
    assert_eq!(p2["verdict"], "accept");
    assert_eq!(p2["reason"], "latency_reduced");
    assert_eq!(p2["delta"]["elapsed_ms"], -80);

    // 3. reduce_cost with regressed accuracy -> reject (regression guard!)
    let out3 = ap_evolve(
        &[
            "--target",
            base.to_str().unwrap(),
            "--candidate",
            cheaper_but_worse.to_str().unwrap(),
            "--goal",
            "reduce_cost",
            "--suite",
            suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out3.status.code(), Some(0));
    let p3: Value = serde_json::from_slice(&out3.stdout).unwrap();
    assert_eq!(p3["verdict"], "reject");
    assert_eq!(p3["reason"], "accuracy_regressed");

    // 4. reduce_cost with preserved accuracy -> accept
    let out4 = ap_evolve(
        &[
            "--target",
            base.to_str().unwrap(),
            "--candidate",
            cheaper_equal.to_str().unwrap(),
            "--goal",
            "reduce_cost",
            "--suite",
            suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out4.status.code(), Some(0));
    let p4: Value = serde_json::from_slice(&out4.stdout).unwrap();
    assert_eq!(p4["verdict"], "accept");
    assert_eq!(p4["reason"], "cost_reduced");
    assert_eq!(p4["delta"]["cost_usd_micros"], -40000);

    // 5. Failing suite exits 3 with suite_failed.
    let bad_suite = s.write(
        "bad.py",
        "#!/usr/bin/env python3\nimport sys\nsys.exit(1)\n",
        true,
    );
    let out5 = ap_evolve(
        &[
            "--target",
            base.to_str().unwrap(),
            "--goal",
            "improve_accuracy",
            "--suite",
            bad_suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out5.status.code(), Some(3));
    let err5: Value = serde_json::from_slice(&out5.stderr).unwrap();
    assert_eq!(err5["error"]["code"], "suite_failed");
}

// spec: specs/ap/evolve.md#R6
#[test]
fn r6_record_applies_record_eval_run_with_measure_role() {
    let s = Scratch::new("r6");
    let base = s.write(
        "base.json",
        r#"{"suite":"v2-incidents","passed":19,"total":20,"elapsed_ms":150,"cost_usd_micros":10000}"#,
        false,
    );
    let cand = s.write(
        "cand.json",
        r#"{"suite":"v2-incidents","passed":20,"total":20,"elapsed_ms":140,"cost_usd_micros":10000}"#,
        false,
    );
    let suite = s.write("suite.py", mock_suite_script(), true);
    let recorded_body_path = s.dir.join("recorded_body.json");
    let fake_ont = s.write(
        "fake-ont",
        &format!(
            "#!/bin/sh\ncat > \"{}\"\necho '{{\"status\":\"ok\",\"result\":{{\"outcome\":\"applied\"}}}}'\n",
            recorded_body_path.display()
        ),
        true,
    );

    let out = ap_evolve(
        &[
            "--target",
            base.to_str().unwrap(),
            "--candidate",
            cand.to_str().unwrap(),
            "--goal",
            "improve_accuracy",
            "--suite",
            suite.to_str().unwrap(),
            "--record",
            "--store",
            "/tmp/fake-store",
        ],
        &[("ONT_BIN", fake_ont.to_str().unwrap())],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let proposal: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(proposal["verdict"], "accept");
    assert_eq!(proposal["recorded"]["status"], "ok");

    let sent: Value =
        serde_json::from_str(&fs::read_to_string(&recorded_body_path).unwrap()).unwrap();
    assert_eq!(sent["action_type"], "record_eval_run");
    assert_eq!(sent["role"], "measure");
    assert_eq!(sent["parameters"]["suite"], "v2-incidents");
    assert_eq!(sent["parameters"]["passed"], 20);
    assert_eq!(sent["parameters"]["failed"], 0);
    assert_eq!(sent["parameters"]["score_bps"], 10000);
}

// spec: specs/ap/evolve.md#R7
#[test]
fn r7_help_and_readme_document_evolve() {
    let out = ap_evolve(&["--help"], &[]);
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    for flag in [
        "--target",
        "--goal",
        "--suite",
        "--candidate",
        "--max-iterations",
        "--record",
        "--store",
    ] {
        assert!(text.contains(flag), "missing {flag} in help: {text}");
    }
    let readme =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md")).unwrap();
    assert!(readme.contains("## Evolve"));
}
