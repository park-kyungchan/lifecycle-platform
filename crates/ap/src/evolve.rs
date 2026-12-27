//! `ap evolve` (`specs/ap/evolve.md`): two-run ABBA baseline-vs-candidate evaluation proposal
//! generator with spread-aware verdicts and optional `record_eval_run` store recording.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub const RUNS_PER_SIDE: u32 = 2;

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SideSpread {
    pub pass_rate: f64,
    pub elapsed_ms: u64,
    pub cost_usd_micros: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SideSummary {
    pub passed: f64,
    pub total: f64,
    pub pass_rate: f64,
    pub elapsed_ms: f64,
    pub cost_usd_micros: f64,
    pub spread: SideSpread,
    pub runs: [EvalMetrics; 2],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalDelta {
    pub passed: f64,
    pub pass_rate: f64,
    pub elapsed_ms: f64,
    pub cost_usd_micros: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub verdict: String,
    pub reason: String,
    pub goal: Goal,
    pub target: String,
    pub candidate_path: String,
    pub suite: String,
    pub runs_per_side: u32,
    pub model: Option<String>,
    pub baseline: SideSummary,
    pub candidate: SideSummary,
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

fn mean_u64(a: u64, b: u64) -> f64 {
    (u128::from(a) + u128::from(b)) as f64 / 2.0
}

fn summarize(runs: [EvalMetrics; 2]) -> SideSummary {
    let [r1, r2] = &runs;
    let spread = SideSpread {
        pass_rate: round6((r1.pass_rate - r2.pass_rate).abs()),
        elapsed_ms: r1.elapsed_ms.abs_diff(r2.elapsed_ms),
        cost_usd_micros: r1.cost_usd_micros.abs_diff(r2.cost_usd_micros),
    };
    SideSummary {
        passed: mean_u64(r1.passed, r2.passed),
        total: mean_u64(r1.total, r2.total),
        pass_rate: round6((r1.pass_rate + r2.pass_rate) / 2.0),
        elapsed_ms: mean_u64(r1.elapsed_ms, r2.elapsed_ms),
        cost_usd_micros: mean_u64(r1.cost_usd_micros, r2.cost_usd_micros),
        spread,
        runs,
    }
}

fn delta_of(baseline: &SideSummary, candidate: &SideSummary) -> EvalDelta {
    EvalDelta {
        passed: round6(candidate.passed - baseline.passed),
        pass_rate: round6(candidate.pass_rate - baseline.pass_rate),
        elapsed_ms: round6(candidate.elapsed_ms - baseline.elapsed_ms),
        cost_usd_micros: round6(candidate.cost_usd_micros - baseline.cost_usd_micros),
    }
}

fn common_model(runs: [&EvalMetrics; 4]) -> (Option<String>, bool) {
    let first = runs[0].model.as_deref();
    if runs[1..].iter().all(|r| r.model.as_deref() == first) {
        (first.map(str::to_owned), true)
    } else {
        (None, false)
    }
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
        record,
        store,
    })
}

/// Evaluate verdict and delta from baseline and candidate summaries (`specs/ap/evolve.md` R4, R5).
pub fn judge(
    goal: Goal,
    baseline: &SideSummary,
    candidate: &SideSummary,
) -> (String, String, EvalDelta) {
    let delta = delta_of(baseline, candidate);
    let acc_d = round6((candidate.pass_rate - baseline.pass_rate).abs());
    let acc_s = baseline.spread.pass_rate.max(candidate.spread.pass_rate);

    if candidate.pass_rate < baseline.pass_rate {
        let reason = if acc_s > acc_d {
            ("not_decided", "accuracy_spread")
        } else {
            ("reject", "accuracy_regressed")
        };
        return (reason.0.to_owned(), reason.1.to_owned(), delta);
    }

    let (gained, d, s, accept_reason, reject_reason) = match goal {
        Goal::ImproveAccuracy => (
            candidate.pass_rate > baseline.pass_rate,
            acc_d,
            acc_s,
            "accuracy_improved",
            "no_accuracy_gain",
        ),
        Goal::ReduceLatency => (
            candidate.elapsed_ms < baseline.elapsed_ms,
            (candidate.elapsed_ms - baseline.elapsed_ms).abs(),
            baseline.spread.elapsed_ms.max(candidate.spread.elapsed_ms) as f64,
            "latency_reduced",
            "no_latency_reduction",
        ),
        Goal::ReduceCost => (
            candidate.cost_usd_micros < baseline.cost_usd_micros,
            (candidate.cost_usd_micros - baseline.cost_usd_micros).abs(),
            baseline
                .spread
                .cost_usd_micros
                .max(candidate.spread.cost_usd_micros) as f64,
            "cost_reduced",
            "no_cost_reduction",
        ),
    };

    let (verdict, reason) = if !gained {
        ("reject", reject_reason)
    } else if s > d {
        ("not_decided", "spread_exceeds_difference")
    } else {
        ("accept", accept_reason)
    };

    (verdict.to_owned(), reason.to_owned(), delta)
}

fn run_suite(
    cfg: &Config,
    role: &str,
    subject: &str,
    run_no: u32,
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
        .env("AP_EVOLVE_RUN", run_no.to_string())
        .env("AP_EVOLVE_SUBJECT", subject)
        .env("AP_EVOLVE_TARGET", &cfg.target)
        .env("AP_EVOLVE_CANDIDATE", &cfg.candidate)
        .env("AP_EVOLVE_GOAL", cfg.goal.as_str())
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
    if passed > total {
        return Err(EvolveError::new(
            "suite_failed",
            "suite",
            format!("suite JSON passed ({passed}) exceeds total ({total})"),
            3,
        ));
    }
    let pass_rate = parsed["pass_rate"].as_f64().unwrap_or_else(|| {
        if total == 0 {
            0.0
        } else {
            round6(passed as f64 / total as f64)
        }
    });
    let elapsed_ms = parsed["elapsed_ms"].as_u64().unwrap_or(wall_ms);
    let cost_usd_micros = parsed["cost_usd_micros"].as_u64().unwrap_or(0);
    let model = parsed["model"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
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
            model,
        },
        suite_name,
    ))
}

fn record_to_ont(
    cfg: &Config,
    suite_name: &str,
    model: Option<&str>,
    metrics: &SideSummary,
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

    let [r1, r2] = &metrics.runs;
    let passed = r1.passed.saturating_add(r2.passed);
    let failed = r1
        .total
        .saturating_sub(r1.passed)
        .saturating_add(r2.total.saturating_sub(r2.passed));
    let total = passed.saturating_add(failed);
    let score_bps = u128::from(passed)
        .saturating_mul(10_000)
        .checked_div(u128::from(total))
        .unwrap_or(0) as u64;
    let cost_usd_micros = r1.cost_usd_micros.saturating_add(r2.cost_usd_micros);
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let req_id = format!("evolve-{now_secs}-{}", std::process::id());
    let target_label = model.unwrap_or_else(|| {
        Path::new(&cfg.candidate)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("evolve-candidate")
    });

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
            "passed": passed,
            "failed": failed,
            "stopped": 0,
            "score_bps": score_bps,
            "cost_usd_micros": cost_usd_micros,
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
    let (b1, suite_name) = run_suite(&cfg, "baseline", &cfg.target, 1)?;
    let (c1, _) = run_suite(&cfg, "candidate", &cfg.candidate, 1)?;
    let (c2, _) = run_suite(&cfg, "candidate", &cfg.candidate, 2)?;
    let (b2, _) = run_suite(&cfg, "baseline", &cfg.target, 2)?;
    let (model, models_same) = common_model([&b1, &c1, &c2, &b2]);
    let baseline = summarize([b1, b2]);
    let candidate = summarize([c1, c2]);
    let (verdict, reason, delta) = if models_same {
        judge(cfg.goal, &baseline, &candidate)
    } else {
        (
            "not_decided".to_owned(),
            "models_differ".to_owned(),
            delta_of(&baseline, &candidate),
        )
    };

    let recorded = if cfg.record {
        Some(record_to_ont(
            &cfg,
            &suite_name,
            model.as_deref(),
            &candidate,
        )?)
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
        runs_per_side: RUNS_PER_SIDE,
        model,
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
