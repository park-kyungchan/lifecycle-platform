//! `ap evolve` (`specs/ap/evolve.md`): bounded baseline-vs-candidate evaluation proposal generator
//! enforcing a 1..=5 iteration cap and optional `record_eval_run` store recording.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub const MIN_ITERATIONS: u32 = 1;
pub const MAX_ITERATIONS: u32 = 5;
pub const DEFAULT_ITERATIONS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Goal {
    ReduceCost,
    ImproveAccuracy,
    ReduceLatency,
}

impl Goal {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "reduce_cost" => Some(Self::ReduceCost),
            "improve_accuracy" => Some(Self::ImproveAccuracy),
            "reduce_latency" => Some(Self::ReduceLatency),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReduceCost => "reduce_cost",
            Self::ImproveAccuracy => "improve_accuracy",
            Self::ReduceLatency => "reduce_latency",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub target: String,
    pub candidate: String,
    pub goal: Goal,
    pub suite: String,
    pub max_iterations: u32,
    pub record: bool,
    pub store: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalMetrics {
    pub passed: u64,
    pub total: u64,
    pub pass_rate: f64,
    pub elapsed_ms: u64,
    pub cost_usd_micros: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalDelta {
    pub passed: i64,
    pub pass_rate: f64,
    pub elapsed_ms: i64,
    pub cost_usd_micros: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub verdict: String,
    pub reason: String,
    pub goal: Goal,
    pub target: String,
    pub candidate_path: String,
    pub suite: String,
    pub iterations_budget: u32,
    pub baseline: EvalMetrics,
    pub candidate: EvalMetrics,
    pub delta: EvalDelta,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvolveError {
    pub code: &'static str,
    pub field: &'static str,
    pub detail: String,
    pub exit: u8,
}

impl EvolveError {
    fn new(code: &'static str, field: &'static str, detail: impl Into<String>, exit: u8) -> Self {
        Self {
            code,
            field,
            detail: detail.into(),
            exit,
        }
    }
}

fn round6(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

/// Parse and validate `ap evolve` CLI arguments (`specs/ap/evolve.md` R1, R2).
pub fn parse_args(argv: &[OsString]) -> Result<Config, EvolveError> {
    let mut words = Vec::with_capacity(argv.len());
    for arg in argv {
        let Some(text) = arg.to_str() else {
            return Err(EvolveError::new(
                "invalid_input",
                "args",
                "non-UTF-8 argument",
                2,
            ));
        };
        words.push(text);
    }

    let mut target: Option<String> = None;
    let mut candidate: Option<String> = None;
    let mut goal: Option<Goal> = None;
    let mut suite: Option<String> = None;
    let mut max_iterations: u32 = DEFAULT_ITERATIONS;
    let mut record = false;
    let mut store: Option<String> = None;

    let mut i = 0;
    while i < words.len() {
        match words[i] {
            "--target" => {
                i += 1;
                let Some(val) = words.get(i).copied().filter(|v| !v.is_empty()) else {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "target",
                        "missing --target value",
                        2,
                    ));
                };
                target = Some(val.to_owned());
            }
            "--candidate" => {
                i += 1;
                let Some(val) = words.get(i).copied().filter(|v| !v.is_empty()) else {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "candidate",
                        "missing --candidate value",
                        2,
                    ));
                };
                candidate = Some(val.to_owned());
            }
            "--goal" => {
                i += 1;
                let Some(raw) = words.get(i).copied() else {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "goal",
                        "missing --goal value",
                        2,
                    ));
                };
                let Some(parsed) = Goal::parse(raw) else {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "goal",
                        "goal must be reduce_cost, improve_accuracy, or reduce_latency",
                        2,
                    ));
                };
                goal = Some(parsed);
            }
            "--suite" => {
                i += 1;
                let Some(val) = words.get(i).copied().filter(|v| !v.is_empty()) else {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "suite",
                        "missing --suite value",
                        2,
                    ));
                };
                suite = Some(val.to_owned());
            }
            "--max-iterations" => {
                i += 1;
                let Some(raw) = words.get(i).copied() else {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "max_iterations",
                        "missing --max-iterations value",
                        2,
                    ));
                };
                let parsed: i64 = raw.parse().map_err(|_| {
                    EvolveError::new(
                        "invalid_input",
                        "max_iterations",
                        "max-iterations must be an integer",
                        2,
                    )
                })?;
                if parsed < i64::from(MIN_ITERATIONS) || parsed > i64::from(MAX_ITERATIONS) {
                    return Err(EvolveError::new(
                        "iteration_cap_exceeded",
                        "max_iterations",
                        format!(
                            "max-iterations must be between {MIN_ITERATIONS} and {MAX_ITERATIONS}"
                        ),
                        2,
                    ));
                }
                max_iterations = parsed as u32;
            }
            "--record" => {
                record = true;
            }
            "--store" => {
                i += 1;
                let Some(val) = words.get(i).copied().filter(|v| !v.is_empty()) else {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "store",
                        "missing --store value",
                        2,
                    ));
                };
                store = Some(val.to_owned());
            }
            other => {
                return Err(EvolveError::new(
                    "invalid_input",
                    "args",
                    format!("unknown flag: {other}"),
                    2,
                ));
            }
        }
        i += 1;
    }

    let Some(target) = target else {
        return Err(EvolveError::new(
            "invalid_input",
            "target",
            "--target is required",
            2,
        ));
    };
    let Some(goal) = goal else {
        return Err(EvolveError::new(
            "invalid_input",
            "goal",
            "--goal is required",
            2,
        ));
    };
    let Some(suite) = suite else {
        return Err(EvolveError::new(
            "invalid_input",
            "suite",
            "--suite is required",
            2,
        ));
    };

    if !Path::new(&target).exists() {
        return Err(EvolveError::new(
            "invalid_input",
            "target",
            "target path does not exist",
            2,
        ));
    }
    if !Path::new(&suite).is_file() {
        return Err(EvolveError::new(
            "invalid_input",
            "suite",
            "suite runner file does not exist",
            2,
        ));
    }
    let candidate = match candidate {
        Some(c) => {
            if !Path::new(&c).exists() {
                return Err(EvolveError::new(
                    "invalid_input",
                    "candidate",
                    "candidate path does not exist",
                    2,
                ));
            }
            c
        }
        None => target.clone(),
    };

    Ok(Config {
        target,
        candidate,
        goal,
        suite,
        max_iterations,
        record,
        store,
    })
}

/// Evaluate verdict and delta from baseline and candidate metrics (`specs/ap/evolve.md` R4, R5).
pub fn judge(
    goal: Goal,
    baseline: &EvalMetrics,
    candidate: &EvalMetrics,
) -> (String, String, EvalDelta) {
    let delta = EvalDelta {
        passed: candidate.passed as i64 - baseline.passed as i64,
        pass_rate: round6(candidate.pass_rate - baseline.pass_rate),
        elapsed_ms: candidate.elapsed_ms as i64 - baseline.elapsed_ms as i64,
        cost_usd_micros: candidate.cost_usd_micros as i64 - baseline.cost_usd_micros as i64,
    };

    if candidate.pass_rate < baseline.pass_rate {
        return ("reject".to_owned(), "accuracy_regressed".to_owned(), delta);
    }

    let (accepted, reason) = match goal {
        Goal::ImproveAccuracy => {
            if candidate.pass_rate > baseline.pass_rate {
                (true, "accuracy_improved")
            } else {
                (false, "no_accuracy_gain")
            }
        }
        Goal::ReduceLatency => {
            if candidate.elapsed_ms < baseline.elapsed_ms {
                (true, "latency_reduced")
            } else {
                (false, "no_latency_reduction")
            }
        }
        Goal::ReduceCost => {
            if candidate.cost_usd_micros < baseline.cost_usd_micros {
                (true, "cost_reduced")
            } else {
                (false, "no_cost_reduction")
            }
        }
    };

    (
        if accepted { "accept" } else { "reject" }.to_owned(),
        reason.to_owned(),
        delta,
    )
}

fn run_suite(
    cfg: &Config,
    role: &str,
    subject: &str,
) -> Result<(EvalMetrics, String), EvolveError> {
    let start = Instant::now();
    let mut cmd = if cfg.suite.ends_with(".py") {
        let mut c = Command::new("python3");
        c.args(["-I", "-B", &cfg.suite]);
        c
    } else {
        Command::new(&cfg.suite)
    };
    let output = cmd
        .env("AP_EVOLVE_ROLE", role)
        .env("AP_EVOLVE_SUBJECT", subject)
        .env("AP_EVOLVE_TARGET", &cfg.target)
        .env("AP_EVOLVE_CANDIDATE", &cfg.candidate)
        .env("AP_EVOLVE_GOAL", cfg.goal.as_str())
        .env("AP_EVOLVE_MAX_ITERATIONS", cfg.max_iterations.to_string())
        .stdin(Stdio::null())
        .output()
        .map_err(|_| {
            EvolveError::new("suite_failed", "suite", "failed to spawn suite runner", 3)
        })?;

    let wall_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    if !output.status.success() {
        return Err(EvolveError::new(
            "suite_failed",
            "suite",
            format!("suite runner exited with status {:?}", output.status.code()),
            3,
        ));
    }

    let parsed: Value = serde_json::from_slice(&output.stdout).map_err(|_| {
        EvolveError::new(
            "suite_failed",
            "suite",
            "suite runner output is not valid JSON",
            3,
        )
    })?;

    let passed = parsed["passed"].as_u64().ok_or_else(|| {
        EvolveError::new(
            "suite_failed",
            "suite",
            "suite JSON missing integer passed",
            3,
        )
    })?;
    let total = parsed["total"].as_u64().ok_or_else(|| {
        EvolveError::new(
            "suite_failed",
            "suite",
            "suite JSON missing integer total",
            3,
        )
    })?;
    let pass_rate = parsed["pass_rate"].as_f64().unwrap_or_else(|| {
        if total == 0 {
            0.0
        } else {
            round6(passed as f64 / total as f64)
        }
    });
    let elapsed_ms = parsed["elapsed_ms"].as_u64().unwrap_or(wall_ms);
    let cost_usd_micros = parsed["cost_usd_micros"].as_u64().unwrap_or(0);
    let suite_name = parsed["suite"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("evolve")
        .to_owned();

    Ok((
        EvalMetrics {
            passed,
            total,
            pass_rate: round6(pass_rate),
            elapsed_ms,
            cost_usd_micros,
        },
        suite_name,
    ))
}

fn record_to_ont(
    cfg: &Config,
    suite_name: &str,
    metrics: &EvalMetrics,
) -> Result<Value, EvolveError> {
    let ont_bin = std::env::var_os("ONT_BIN")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| OsString::from("ont"));

    let mut cmd = Command::new(&ont_bin);
    if let Some(store) = &cfg.store {
        cmd.args(["--store", store]);
    }
    cmd.args(["action", "apply", "--client", "ap"]);
    cmd.env_remove("ONT_AGENT").env_remove("ONT_ROLE");

    let failed = metrics.total.saturating_sub(metrics.passed);
    let score_bps = metrics
        .passed
        .saturating_mul(10_000)
        .checked_div(metrics.total)
        .unwrap_or(0);
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let req_id = format!("evolve-{now_secs}-{}", std::process::id());
    let target_label = Path::new(&cfg.candidate)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("evolve-candidate");

    let body = json!({
        "action_type": "record_eval_run",
        "request_id": req_id,
        "agent": "ap-evolve",
        "session": "ap-evolve",
        "role": "measure",
        "parameters": {
            "suite": suite_name,
            "target_model": target_label,
            "effort": cfg.goal.as_str(),
            "passed": metrics.passed,
            "failed": failed,
            "stopped": 0,
            "score_bps": score_bps,
            "cost_usd_micros": metrics.cost_usd_micros,
        }
    });

    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| EvolveError::new("store_unavailable", "ont", "failed to spawn ont", 3))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(body.to_string().as_bytes()).map_err(|_| {
            EvolveError::new("store_unavailable", "ont", "failed to write ont stdin", 3)
        })?;
    }

    let output = child
        .wait_with_output()
        .map_err(|_| EvolveError::new("store_unavailable", "ont", "failed waiting for ont", 3))?;

    let reply: Value = serde_json::from_slice(&output.stdout).map_err(|_| {
        EvolveError::new("store_refused", "ont", "ont output was not valid JSON", 3)
    })?;

    if !output.status.success() || reply["status"].as_str() != Some("ok") {
        return Err(EvolveError::new(
            "store_refused",
            "record_eval_run",
            "ont refused record_eval_run",
            3,
        ));
    }

    Ok(reply)
}

/// Run `ap evolve` end-to-end and return either a Proposal or an EvolveError (`specs/ap/evolve.md` R1..R6).
pub fn execute(argv: &[OsString]) -> Result<Proposal, EvolveError> {
    let cfg = parse_args(argv)?;
    let (baseline, suite_name) = run_suite(&cfg, "baseline", &cfg.target)?;
    let (candidate, _) = run_suite(&cfg, "candidate", &cfg.candidate)?;
    let (verdict, reason, delta) = judge(cfg.goal, &baseline, &candidate);

    let recorded = if cfg.record {
        Some(record_to_ont(&cfg, &suite_name, &candidate)?)
    } else {
        None
    };

    Ok(Proposal {
        verdict,
        reason,
        goal: cfg.goal,
        target: cfg.target,
        candidate_path: cfg.candidate,
        suite: cfg.suite,
        iterations_budget: cfg.max_iterations,
        baseline,
        candidate,
        delta,
        recorded,
    })
}

pub fn cli(argv: &[OsString]) -> ExitCode {
    match execute(argv) {
        Ok(proposal) => {
            let Ok(text) = serde_json::to_string_pretty(&proposal) else {
                return ExitCode::from(4);
            };
            if writeln!(io::stdout().lock(), "{text}").is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(4)
            }
        }
        Err(err) => {
            let payload = json!({
                "error": {
                    "code": err.code,
                    "field": err.field,
                    "detail": err.detail,
                }
            });
            if writeln!(io::stderr().lock(), "{payload}").is_ok() {
                ExitCode::from(err.exit)
            } else {
                ExitCode::from(4)
            }
        }
    }
}
