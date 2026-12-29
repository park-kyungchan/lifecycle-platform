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
    cmd.arg("evolve")
        .args(args)
        .env("AP_CALLS_LOG", "")
        .stdin(Stdio::null());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

/// Mock suite that accepts either a single summary object or a list of per-run summaries.
/// When `AP_EVOLVE_CALL_LOG` is set, appends one JSON line per call.
fn mock_suite_script() -> &'static str {
    r#"#!/usr/bin/env python3
import json, os
from pathlib import Path

role = os.environ["AP_EVOLVE_ROLE"]
run_no = os.environ.get("AP_EVOLVE_RUN")
subject_path = Path(os.environ["AP_EVOLVE_SUBJECT"])
data = json.loads(subject_path.read_text(encoding="utf-8"))

log_path = os.environ.get("AP_EVOLVE_CALL_LOG")
if log_path:
    entry = {
        "role": role,
        "run": run_no,
        "subject": subject_path.name,
        "has_max_iterations": "AP_EVOLVE_MAX_ITERATIONS" in os.environ,
    }
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")

if isinstance(data, list):
    idx = int(run_no) - 1 if run_no else 0
    cfg = data[idx]
else:
    cfg = data

summary = {
    "suite": cfg.get("suite", "mock-suite"),
    "passed": cfg["passed"],
    "total": cfg["total"],
    "pass_rate": cfg["passed"] / cfg["total"],
    "elapsed_ms": cfg["elapsed_ms"],
    "cost_usd_micros": cfg["cost_usd_micros"],
}
if "model" in cfg:
    summary["model"] = cfg["model"]
print(json.dumps(summary))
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
fn r2_max_iterations_refused_as_unknown() {
    let s = Scratch::new("r2");
    let target = s.write(
        "target.json",
        r#"{"passed":18,"total":20,"elapsed_ms":100,"cost_usd_micros":50000}"#,
        false,
    );
    let suite = s.write("suite.py", mock_suite_script(), true);

    for val in ["2", "3", "0", "6"] {
        let out = ap_evolve(
            &[
                "--target",
                target.to_str().unwrap(),
                "--goal",
                "improve_accuracy",
                "--suite",
                suite.to_str().unwrap(),
                "--max-iterations",
                val,
            ],
            &[],
        );
        assert_eq!(out.status.code(), Some(2), "expected refusal for {val}");
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(err["error"]["code"], "invalid_input");
        assert_eq!(err["error"]["field"], "args");
        assert!(
            err["error"]["detail"]
                .as_str()
                .unwrap_or("")
                .contains("unknown flag"),
            "unexpected detail: {err}"
        );
    }
}

// spec: specs/ap/evolve.md#R3
#[test]
fn r3_four_runs_in_abba_order_and_no_fifth() {
    let s = Scratch::new("r3");
    let base = s.write(
        "base.json",
        r#"{"passed":18,"total":20,"elapsed_ms":200,"cost_usd_micros":80000}"#,
        false,
    );
    let cand = s.write(
        "cand.json",
        r#"{"passed":20,"total":20,"elapsed_ms":180,"cost_usd_micros":70000}"#,
        false,
    );
    let suite = s.write("suite.py", mock_suite_script(), true);
    let call_log = s.dir.join("calls.jsonl");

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
        ],
        &[("AP_EVOLVE_CALL_LOG", call_log.to_str().unwrap())],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let proposal: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(proposal["runs_per_side"], 2);
    assert!(proposal.get("iterations_budget").is_none());
    assert_eq!(proposal["baseline"]["runs"].as_array().unwrap().len(), 2);
    assert_eq!(proposal["candidate"]["runs"].as_array().unwrap().len(), 2);

    let lines: Vec<Value> = fs::read_to_string(&call_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 4, "expected exactly 4 calls, got: {lines:?}");
    let order: Vec<(&str, &str, &str)> = lines
        .iter()
        .map(|v| {
            assert_eq!(v["has_max_iterations"], false);
            (
                v["role"].as_str().unwrap(),
                v["run"].as_str().unwrap(),
                v["subject"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        order,
        vec![
            ("baseline", "1", "base.json"),
            ("candidate", "1", "cand.json"),
            ("candidate", "2", "cand.json"),
            ("baseline", "2", "base.json"),
        ]
    );

    // Failing suite exits 3 with suite_failed.
    let bad_suite = s.write(
        "bad.py",
        "#!/usr/bin/env python3\nimport sys\nsys.exit(1)\n",
        true,
    );
    let out_bad = ap_evolve(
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
    assert_eq!(out_bad.status.code(), Some(3));
    let err_bad: Value = serde_json::from_slice(&out_bad.stderr).unwrap();
    assert_eq!(err_bad["error"]["code"], "suite_failed");
}

// spec: specs/ap/evolve.md#R4
// spec: specs/ap/evolve.md#R5
#[test]
fn r4_r5_verdicts_spread_regression_and_model_check() {
    let s = Scratch::new("r45");
    let suite = s.write("suite.py", mock_suite_script(), true);

    let base_eq = s.write(
        "base_eq.json",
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
    let cheaper_equal = s.write(
        "cheaper_equal.json",
        r#"{"passed":18,"total":20,"elapsed_ms":200,"cost_usd_micros":40000}"#,
        false,
    );

    // 1. Equal runs and a gain -> accept (all three goals), model is null.
    let out1 = ap_evolve(
        &[
            "--target",
            base_eq.to_str().unwrap(),
            "--candidate",
            better_acc.to_str().unwrap(),
            "--goal",
            "improve_accuracy",
            "--suite",
            suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out1.status.code(), Some(0));
    let p1: Value = serde_json::from_slice(&out1.stdout).unwrap();
    assert_eq!(p1["verdict"], "accept");
    assert_eq!(p1["reason"], "accuracy_improved");
    assert_eq!(p1["runs_per_side"], 2);
    assert!(p1["model"].is_null());
    assert_eq!(p1["baseline"]["passed"], 18.0);
    assert_eq!(p1["candidate"]["passed"], 20.0);
    assert_eq!(p1["delta"]["passed"], 2.0);
    assert_eq!(p1["baseline"]["spread"]["pass_rate"], 0.0);
    assert_eq!(p1["baseline"]["spread"]["elapsed_ms"], 0);
    assert_eq!(p1["baseline"]["spread"]["cost_usd_micros"], 0);

    let out2 = ap_evolve(
        &[
            "--target",
            base_eq.to_str().unwrap(),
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
    assert_eq!(p2["delta"]["elapsed_ms"], -80.0);

    let out3 = ap_evolve(
        &[
            "--target",
            base_eq.to_str().unwrap(),
            "--candidate",
            cheaper_equal.to_str().unwrap(),
            "--goal",
            "reduce_cost",
            "--suite",
            suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out3.status.code(), Some(0));
    let p3: Value = serde_json::from_slice(&out3.stdout).unwrap();
    assert_eq!(p3["verdict"], "accept");
    assert_eq!(p3["reason"], "cost_reduced");
    assert_eq!(p3["delta"]["cost_usd_micros"], -40000.0);

    // 2. A gain smaller than one side's spread -> not_decided / spread_exceeds_difference.
    let base_noisy = s.write(
        "base_noisy.json",
        r#"[
            {"passed":18,"total":20,"elapsed_ms":150,"cost_usd_micros":80000},
            {"passed":18,"total":20,"elapsed_ms":250,"cost_usd_micros":80000}
        ]"#,
        false,
    );
    let cand_small_gain = s.write(
        "cand_small_gain.json",
        r#"{"passed":18,"total":20,"elapsed_ms":160,"cost_usd_micros":80000}"#,
        false,
    );
    let out4 = ap_evolve(
        &[
            "--target",
            base_noisy.to_str().unwrap(),
            "--candidate",
            cand_small_gain.to_str().unwrap(),
            "--goal",
            "reduce_latency",
            "--suite",
            suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out4.status.code(), Some(0));
    let p4: Value = serde_json::from_slice(&out4.stdout).unwrap();
    assert_eq!(p4["verdict"], "not_decided");
    assert_eq!(p4["reason"], "spread_exceeds_difference");
    assert_eq!(p4["baseline"]["spread"]["elapsed_ms"], 100);
    assert_eq!(p4["delta"]["elapsed_ms"], -40.0);

    // 3. Lower pass rate within spread -> not_decided / accuracy_spread.
    let base_acc_noisy = s.write(
        "base_acc_noisy.json",
        r#"[
            {"passed":16,"total":20,"elapsed_ms":200,"cost_usd_micros":80000},
            {"passed":20,"total":20,"elapsed_ms":200,"cost_usd_micros":80000}
        ]"#,
        false,
    );
    let cand_acc_lower_within = s.write(
        "cand_acc_lower_within.json",
        r#"{"passed":17,"total":20,"elapsed_ms":100,"cost_usd_micros":40000}"#,
        false,
    );
    let out5 = ap_evolve(
        &[
            "--target",
            base_acc_noisy.to_str().unwrap(),
            "--candidate",
            cand_acc_lower_within.to_str().unwrap(),
            "--goal",
            "reduce_cost",
            "--suite",
            suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out5.status.code(), Some(0));
    let p5: Value = serde_json::from_slice(&out5.stdout).unwrap();
    assert_eq!(p5["verdict"], "not_decided");
    assert_eq!(p5["reason"], "accuracy_spread");

    // 4. Lower pass rate beyond spread -> reject / accuracy_regressed.
    let cheaper_but_worse = s.write(
        "cheaper_worse.json",
        r#"{"passed":17,"total":20,"elapsed_ms":90,"cost_usd_micros":30000}"#,
        false,
    );
    let out6 = ap_evolve(
        &[
            "--target",
            base_eq.to_str().unwrap(),
            "--candidate",
            cheaper_but_worse.to_str().unwrap(),
            "--goal",
            "reduce_cost",
            "--suite",
            suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out6.status.code(), Some(0));
    let p6: Value = serde_json::from_slice(&out6.stdout).unwrap();
    assert_eq!(p6["verdict"], "reject");
    assert_eq!(p6["reason"], "accuracy_regressed");

    // 5. No gain -> reject with present reason.
    let out7 = ap_evolve(
        &[
            "--target",
            base_eq.to_str().unwrap(),
            "--candidate",
            base_eq.to_str().unwrap(),
            "--goal",
            "reduce_cost",
            "--suite",
            suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out7.status.code(), Some(0));
    let p7: Value = serde_json::from_slice(&out7.stdout).unwrap();
    assert_eq!(p7["verdict"], "reject");
    assert_eq!(p7["reason"], "no_cost_reduction");

    // 6. Models differ -> not_decided / models_differ (before every other rule).
    let base_model_a = s.write(
        "base_model_a.json",
        r#"{"model":"model-a","passed":18,"total":20,"elapsed_ms":200,"cost_usd_micros":80000}"#,
        false,
    );
    let cand_model_b = s.write(
        "cand_model_b.json",
        r#"{"model":"model-b","passed":20,"total":20,"elapsed_ms":100,"cost_usd_micros":10000}"#,
        false,
    );
    let out8 = ap_evolve(
        &[
            "--target",
            base_model_a.to_str().unwrap(),
            "--candidate",
            cand_model_b.to_str().unwrap(),
            "--goal",
            "improve_accuracy",
            "--suite",
            suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out8.status.code(), Some(0));
    let p8: Value = serde_json::from_slice(&out8.stdout).unwrap();
    assert_eq!(p8["verdict"], "not_decided");
    assert_eq!(p8["reason"], "models_differ");
    assert!(p8["model"].is_null());

    // 7. One run omits model while others name one -> models_differ.
    let cand_mixed_model = s.write(
        "cand_mixed_model.json",
        r#"[
            {"model":"model-a","passed":20,"total":20,"elapsed_ms":100,"cost_usd_micros":10000},
            {"passed":20,"total":20,"elapsed_ms":100,"cost_usd_micros":10000}
        ]"#,
        false,
    );
    let out9 = ap_evolve(
        &[
            "--target",
            base_model_a.to_str().unwrap(),
            "--candidate",
            cand_mixed_model.to_str().unwrap(),
            "--goal",
            "improve_accuracy",
            "--suite",
            suite.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out9.status.code(), Some(0));
    let p9: Value = serde_json::from_slice(&out9.stdout).unwrap();
    assert_eq!(p9["verdict"], "not_decided");
    assert_eq!(p9["reason"], "models_differ");
}

// spec: specs/ap/evolve.md#R6
#[test]
fn r6_record_uses_reported_model_and_whole_numbers() {
    let s = Scratch::new("r6");
    let base = s.write(
        "base.json",
        r#"{"suite":"v2-incidents","model":"claude-test-1","passed":18,"total":20,"elapsed_ms":150,"cost_usd_micros":10000}"#,
        false,
    );
    let cand = s.write(
        "cand.json",
        r#"[
            {"suite":"v2-incidents","model":"claude-test-1","passed":19,"total":20,"elapsed_ms":140,"cost_usd_micros":10000},
            {"suite":"v2-incidents","model":"claude-test-1","passed":20,"total":20,"elapsed_ms":141,"cost_usd_micros":10001}
        ]"#,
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
    assert_eq!(proposal["model"], "claude-test-1");
    assert_eq!(proposal["verdict"], "accept");
    assert_eq!(proposal["recorded"]["status"], "ok");

    let sent: Value =
        serde_json::from_str(&fs::read_to_string(&recorded_body_path).unwrap()).unwrap();
    assert_eq!(sent["action_type"], "record_eval_run");
    assert_eq!(sent["role"], "measure");
    assert_eq!(sent["parameters"]["suite"], "v2-incidents");
    assert_eq!(sent["parameters"]["target_model"], "claude-test-1");
    assert_eq!(sent["parameters"]["passed"], 39);
    assert_eq!(sent["parameters"]["failed"], 1);
    assert_eq!(sent["parameters"]["stopped"], 0);
    assert_eq!(sent["parameters"]["score_bps"], 9750);
    assert_eq!(sent["parameters"]["cost_usd_micros"], 20001);
}

// spec: specs/ap/evolve.md#R6
#[test]
fn r6_record_sums_two_runs_and_floors_score_bps() {
    let s = Scratch::new("r6-floor");
    let base = s.write(
        "base.json",
        r#"{"suite":"v2-incidents","model":"claude-test-1","passed":14,"total":20,"elapsed_ms":150,"cost_usd_micros":10000}"#,
        false,
    );
    let cand = s.write(
        "cand.json",
        r#"[
            {"suite":"v2-incidents","model":"claude-test-1","passed":15,"total":20,"elapsed_ms":140,"cost_usd_micros":10000},
            {"suite":"v2-incidents","model":"claude-test-1","passed":16,"total":20,"elapsed_ms":141,"cost_usd_micros":10002}
        ]"#,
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
    assert_eq!(proposal["recorded"]["status"], "ok");

    let sent: Value =
        serde_json::from_str(&fs::read_to_string(&recorded_body_path).unwrap()).unwrap();
    assert_eq!(sent["action_type"], "record_eval_run");
    assert_eq!(sent["role"], "measure");
    assert_eq!(sent["parameters"]["suite"], "v2-incidents");
    assert_eq!(sent["parameters"]["target_model"], "claude-test-1");
    assert_eq!(sent["parameters"]["passed"], 31);
    assert_eq!(sent["parameters"]["failed"], 9);
    assert_eq!(sent["parameters"]["stopped"], 0);
    assert_eq!(sent["parameters"]["score_bps"], 7750);
    assert_eq!(sent["parameters"]["cost_usd_micros"], 20002);
}

fn run_rec(s: &Scratch, base: &str, name: &str, cand: &str) -> (std::process::Output, PathBuf) {
    let b = s.write("base.json", base, false);
    let c = s.write(name, cand, false);
    let suite = s.write("suite.py", mock_suite_script(), true);
    let log = s.dir.join("recorded.json");
    let sh = format!(
        "#!/bin/sh\ncat > \"{}\"\necho '{{\"status\":\"ok\"}}'\n",
        log.display()
    );
    let ont = s.write("fake-ont", &sh, true);
    let args = [
        "--target",
        b.to_str().unwrap(),
        "--candidate",
        c.to_str().unwrap(),
        "--goal",
        "improve_accuracy",
        "--suite",
        suite.to_str().unwrap(),
        "--record",
    ];
    (ap_evolve(&args, &[("ONT_BIN", ont.to_str().unwrap())]), log)
}

// spec: specs/ap/evolve.md#R3
#[test]
fn r3_passed_above_total_refused_before_record() {
    let s = Scratch::new("r3-over-total");
    let ok = r#"{"passed":18,"total":20,"elapsed_ms":100,"cost_usd_micros":1000}"#;
    let bad = r#"{"passed":25,"total":20,"elapsed_ms":100,"cost_usd_micros":1000}"#;
    let (out, log) = run_rec(&s, ok, "cand.json", bad);
    assert_eq!(out.status.code(), Some(3));
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(err["error"]["code"], "suite_failed");
    let detail = err["error"]["detail"].as_str().unwrap();
    assert!(detail.contains("25") && detail.contains("20"), "{detail}");
    assert!(!log.exists(), "fake ont was called");
}

// spec: specs/ap/evolve.md#R6
#[test]
fn r6_record_falls_back_to_candidate_filename() {
    let s = Scratch::new("r6-fallback-model");
    let ok = r#"{"passed":18,"total":20,"elapsed_ms":100,"cost_usd_micros":1000}"#;
    let (out, log) = run_rec(&s, ok, "fallback-cand.json", ok);
    assert_eq!(out.status.code(), Some(0));
    let sent: Value = serde_json::from_str(&fs::read_to_string(log).unwrap()).unwrap();
    assert_eq!(sent["parameters"]["target_model"], "fallback-cand.json");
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
        "--record",
        "--store",
    ] {
        assert!(text.contains(flag), "missing {flag} in help: {text}");
    }
    assert!(
        !text.contains("--max-iterations"),
        "unexpected --max-iterations in ap evolve --help: {text}"
    );
    let top = Command::new(env!("CARGO_BIN_EXE_ap"))
        .arg("--help")
        .env("AP_CALLS_LOG", "")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(top.status.code(), Some(0));
    let top_text = String::from_utf8(top.stdout).unwrap();
    assert!(
        !top_text.contains("--max-iterations"),
        "unexpected --max-iterations in ap --help: {top_text}"
    );
    let readme =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md")).unwrap();
    assert!(readme.contains("## Evolve"));
}
