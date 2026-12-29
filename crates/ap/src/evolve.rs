//! `ap evolve` (`specs/ap/evolve.md`): two-run ABBA baseline-vs-candidate evaluation proposal
//! generator with spread-aware verdicts, `store.rs`-disciplined `record_eval_run` recording, and
//! safe `check_criterion_payload` emission.
use crate::host::{Failure, Host};
use crate::store::{self, Actor};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub const RUNS_PER_SIDE: u32 = 2;
const MAX_SUITE_BYTES: usize = 128;
const MAX_MODEL_BYTES: usize = 80;
const MAX_EFFORT_BYTES: usize = 20;
const MAX_REQUEST_ID_BYTES: usize = 44;
const MAX_ACTOR_BYTES: usize = 64;
const MAX_KEY_BYTES: usize = 512;
const MAX_EVIDENCE_BYTES: usize = 1000;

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
    pub effort: Option<String>,
    pub request_id: Option<String>,
    pub intent: Option<String>,
    pub criterion: Option<String>,
    pub agent: Option<String>,
    pub session: Option<String>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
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
    pub effort: Option<String>,
    pub baseline: SideSummary,
    pub candidate: SideSummary,
    pub delta: EvalDelta,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_criterion_payload: Option<Option<Value>>,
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

fn clamp_utf8(text: &str, max_bytes: usize) -> &str {
    crate::status::cut(text, max_bytes).0
}

fn shaped_ascii(val: &str, max: usize, extra: &str) -> bool {
    (1..=max).contains(&val.len())
        && val
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || extra.as_bytes().contains(&c))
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

fn common_effort(runs: [&EvalMetrics; 4]) -> Option<String> {
    let first = runs[0].effort.as_deref()?;
    if first.len() > MAX_EFFORT_BYTES {
        return None;
    }
    runs[1..]
        .iter()
        .all(|r| r.effort.as_deref() == Some(first))
        .then(|| first.to_owned())
}

fn env_ont_bin() -> Result<Option<String>, EvolveError> {
    let Some(raw) = std::env::var_os("ONT_BIN").filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    raw.into_string()
        .map(Some)
        .map_err(|_| EvolveError::new("invalid_input", "ONT_BIN", "ONT_BIN must be valid UTF-8", 2))
}

fn store_err_detail(f: &Failure) -> String {
    match &f.detail {
        Value::String(s) if !s.is_empty() => s.clone(),
        Value::Null => f.code.to_owned(),
        other => other.to_string(),
    }
}

fn map_store_error(f: &Failure, default_field: &'static str) -> EvolveError {
    match f.code {
        store::REFUSED => EvolveError::new("store_refused", default_field, store_err_detail(f), 3),
        "store_answer_unreadable" => {
            EvolveError::new("store_refused", default_field, store_err_detail(f), 3)
        }
        _ => EvolveError::new("store_unavailable", "ont", store_err_detail(f), 3),
    }
}

/// Parse and validate `ap evolve` CLI arguments (`specs/ap/evolve.md` R1, R2, R8).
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
    let mut effort: Option<String> = None;
    let mut request_id: Option<String> = None;
    let mut intent: Option<String> = None;
    let mut criterion: Option<String> = None;
    let mut agent: Option<String> = None;
    let mut session: Option<String> = None;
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
            "--effort" => {
                i += 1;
                let Some(val) = words.get(i).copied().filter(|v| !v.is_empty()) else {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "effort",
                        "missing --effort value",
                        2,
                    ));
                };
                if val.len() > MAX_EFFORT_BYTES {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "effort",
                        format!("effort exceeds {MAX_EFFORT_BYTES} UTF-8 bytes"),
                        2,
                    ));
                }
                effort = Some(val.to_owned());
            }
            "--request-id" => {
                i += 1;
                let Some(val) = words.get(i).copied().filter(|v| !v.is_empty()) else {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "request_id",
                        "missing --request-id value",
                        2,
                    ));
                };
                if !shaped_ascii(val, MAX_REQUEST_ID_BYTES, "._-") {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "request_id",
                        format!(
                            "request_id must be 1..={MAX_REQUEST_ID_BYTES} ASCII [A-Za-z0-9._-]"
                        ),
                        2,
                    ));
                }
                request_id = Some(val.to_owned());
            }
            "--intent" => {
                i += 1;
                let Some(val) = words.get(i).copied().filter(|v| !v.is_empty()) else {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "intent",
                        "missing --intent value",
                        2,
                    ));
                };
                if val.len() > MAX_KEY_BYTES {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "intent",
                        format!("intent key exceeds {MAX_KEY_BYTES} bytes"),
                        2,
                    ));
                }
                intent = Some(val.to_owned());
            }
            "--criterion" => {
                i += 1;
                let Some(val) = words.get(i).copied().filter(|v| !v.is_empty()) else {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "criterion",
                        "missing --criterion value",
                        2,
                    ));
                };
                if val.len() > MAX_KEY_BYTES {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "criterion",
                        format!("criterion key exceeds {MAX_KEY_BYTES} bytes"),
                        2,
                    ));
                }
                criterion = Some(val.to_owned());
            }
            "--agent" => {
                i += 1;
                let Some(val) = words.get(i).copied().filter(|v| !v.is_empty()) else {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "agent",
                        "missing --agent value",
                        2,
                    ));
                };
                if !shaped_ascii(val, MAX_ACTOR_BYTES, "._:-") {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "agent",
                        format!("agent must be 1..={MAX_ACTOR_BYTES} ASCII [A-Za-z0-9._:-]"),
                        2,
                    ));
                }
                agent = Some(val.to_owned());
            }
            "--session" => {
                i += 1;
                let Some(val) = words.get(i).copied().filter(|v| !v.is_empty()) else {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "session",
                        "missing --session value",
                        2,
                    ));
                };
                if !shaped_ascii(val, MAX_ACTOR_BYTES, "._:-") {
                    return Err(EvolveError::new(
                        "invalid_input",
                        "session",
                        format!("session must be 1..={MAX_ACTOR_BYTES} ASCII [A-Za-z0-9._:-]"),
                        2,
                    ));
                }
                session = Some(val.to_owned());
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

    if criterion.is_some() && intent.is_none() {
        return Err(EvolveError::new(
            "invalid_input",
            "criterion",
            "--criterion requires --intent",
            2,
        ));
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
        effort,
        request_id,
        intent,
        criterion,
        agent,
        session,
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

fn preflight_intent_criterion(cfg: &Config, ont_bin: Option<&str>) -> Result<(), EvolveError> {
    let Some(intent_key) = cfg.intent.as_deref() else {
        return Ok(());
    };
    let intent = store::evolve_get(
        &mut Host,
        ont_bin,
        cfg.store.as_deref(),
        "intent",
        intent_key,
    )
    .map_err(|f| map_store_error(&f, "intent"))?;
    let Some(intent) = intent else {
        return Err(EvolveError::new(
            "unknown_intent",
            "intent",
            format!("intent not found: {intent_key}"),
            2,
        ));
    };
    if matches!(intent["status"].as_str(), Some("met" | "retired")) {
        return Err(EvolveError::new(
            "intent_closed",
            "intent",
            format!("intent is closed: {intent_key}"),
            2,
        ));
    }

    let Some(crit_key) = cfg.criterion.as_deref() else {
        return Ok(());
    };
    let criterion = store::evolve_get(
        &mut Host,
        ont_bin,
        cfg.store.as_deref(),
        "criterion",
        crit_key,
    )
    .map_err(|f| map_store_error(&f, "criterion"))?;
    let Some(criterion) = criterion else {
        return Err(EvolveError::new(
            "unknown_criterion",
            "criterion",
            format!("criterion not found: {crit_key}"),
            2,
        ));
    };
    if criterion["intent"]["native_key"].as_str() != Some(intent_key) {
        return Err(EvolveError::new(
            "criterion_intent_mismatch",
            "criterion",
            format!("criterion {crit_key} does not belong to intent {intent_key}"),
            2,
        ));
    }
    if criterion["state"].as_str() == Some("waived") {
        return Err(EvolveError::new(
            "criterion_waived",
            "criterion",
            format!("criterion is waived: {crit_key}"),
            2,
        ));
    }
    Ok(())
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
    let effort = parsed["effort"]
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
            effort,
        },
        suite_name,
    ))
}

fn default_request_id(cfg: &Config, suite_name: &str, now_secs: u64) -> String {
    let hash_input = format!(
        "{}:{}:{}:{}",
        cfg.target,
        cfg.candidate,
        suite_name,
        cfg.goal.as_str()
    );
    let hash = crate::host::digest(hash_input.as_bytes());
    format!("evolve-{now_secs}-{}-{}", std::process::id(), &hash[..12])
}

fn check_criterion_request_id(cfg: &Config, suite_name: &str, now_secs: u64) -> String {
    if let Some(rid) = cfg.request_id.as_deref() {
        return if rid.len() <= MAX_REQUEST_ID_BYTES - 3 {
            format!("{rid}-cc")
        } else {
            let hash = crate::host::digest(rid.as_bytes());
            format!("evolve-cc-{}", &hash[..16])
        };
    }
    let hash_input = format!(
        "{}:{}:{}:{}",
        cfg.target,
        cfg.candidate,
        suite_name,
        cfg.goal.as_str()
    );
    let hash = crate::host::digest(hash_input.as_bytes());
    format!("evolve-cc-{now_secs}-{}-{}", std::process::id(), &hash[..8])
}

fn extract_eval_run_key(recorded: Option<&Value>) -> Option<String> {
    let edits = recorded?.pointer("/result/edits")?.as_array()?;
    edits
        .iter()
        .find(|e| e.pointer("/id/object_type").and_then(Value::as_str) == Some("eval_run"))
        .and_then(|e| e.pointer("/id/native_key").and_then(Value::as_str))
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
}

#[allow(
    clippy::too_many_arguments,
    reason = "building check_criterion_payload directly from the proposal fields keeps it a pure, self-contained helper"
)]
fn build_check_criterion_payload(
    cfg: &Config,
    verdict: &str,
    reason: &str,
    suite_name: &str,
    model: Option<&str>,
    effort: Option<&str>,
    baseline: &SideSummary,
    candidate: &SideSummary,
    recorded: Option<&Value>,
    now_secs: u64,
) -> Option<Option<Value>> {
    let crit_key = cfg.criterion.as_deref()?;
    let state = if verdict == "accept" {
        "pass"
    } else if verdict == "reject" && reason == "accuracy_regressed" {
        "fail"
    } else {
        return Some(None);
    };
    let agent = cfg.agent.as_deref().unwrap_or("ap-evolve");
    let session = cfg.session.as_deref().unwrap_or("ap-evolve");
    let req_id = check_criterion_request_id(cfg, suite_name, now_secs);
    let eval_run_part = extract_eval_run_key(recorded)
        .map(|k| format!("eval_run={k}; "))
        .unwrap_or_default();
    let model_part = model.unwrap_or("null");
    let effort_part = effort.unwrap_or("unspecified");
    let raw_evidence = format!(
        "ap evolve {verdict}/{reason} ({eval_run_part}goal={}; suite={suite_name}; model={model_part}; effort={effort_part}; baseline pass_rate={} elapsed_ms={} cost_usd_micros={} spread_pass_rate={}; candidate pass_rate={} elapsed_ms={} cost_usd_micros={} spread_pass_rate={})",
        cfg.goal.as_str(),
        baseline.pass_rate,
        baseline.elapsed_ms,
        baseline.cost_usd_micros,
        baseline.spread.pass_rate,
        candidate.pass_rate,
        candidate.elapsed_ms,
        candidate.cost_usd_micros,
        candidate.spread.pass_rate,
    );
    let evidence = clamp_utf8(&raw_evidence, MAX_EVIDENCE_BYTES);
    Some(Some(json!({
        "op": "criterion",
        "do": "check",
        "request_id": req_id,
        "agent": agent,
        "session": session,
        "criterion": crit_key,
        "state": state,
        "evidence": evidence,
    })))
}

fn record_to_ont(
    cfg: &Config,
    ont_bin: Option<&str>,
    suite_name: &str,
    model: Option<&str>,
    effort: Option<&str>,
    metrics: &SideSummary,
    now_secs: u64,
) -> Result<Value, EvolveError> {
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

    let suite_clamped = clamp_utf8(suite_name, MAX_SUITE_BYTES);
    let suite_param = if suite_clamped.is_empty() {
        "evolve"
    } else {
        suite_clamped
    };
    let req_id = cfg
        .request_id
        .clone()
        .unwrap_or_else(|| default_request_id(cfg, suite_param, now_secs));
    let raw_target_label = model.unwrap_or_else(|| {
        Path::new(&cfg.candidate)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("evolve-candidate")
    });
    let target_clamped = clamp_utf8(raw_target_label, MAX_MODEL_BYTES);
    let target_label = if target_clamped.is_empty() {
        "evolve-candidate"
    } else {
        target_clamped
    };
    let effort_clamped = clamp_utf8(effort.unwrap_or("unspecified"), MAX_EFFORT_BYTES);
    let effort_param = if effort_clamped.is_empty() {
        "unspecified"
    } else {
        effort_clamped
    };

    let actor = Actor {
        agent: cfg.agent.as_deref().unwrap_or("ap-evolve"),
        session: cfg.session.as_deref().unwrap_or("ap-evolve"),
        role: "measure",
    };
    let parameters = json!({
        "suite": suite_param,
        "target_model": target_label,
        "effort": effort_param,
        "passed": passed,
        "failed": failed,
        "stopped": 0,
        "score_bps": score_bps,
        "cost_usd_micros": cost_usd_micros,
    });
    store::evolve_record_eval_run(
        &mut Host,
        ont_bin,
        cfg.store.as_deref(),
        &actor,
        req_id,
        parameters,
    )
    .map_err(|f| map_store_error(&f, "record_eval_run"))
}

/// Run `ap evolve` end-to-end and return either a Proposal or an EvolveError (`specs/ap/evolve.md` R1..R8).
pub fn execute(argv: &[OsString]) -> Result<Proposal, EvolveError> {
    let cfg = parse_args(argv)?;
    let ont_bin = env_ont_bin()?;
    preflight_intent_criterion(&cfg, ont_bin.as_deref())?;

    let (b1, suite_name) = run_suite(&cfg, "baseline", &cfg.target, 1)?;
    let (c1, _) = run_suite(&cfg, "candidate", &cfg.candidate, 1)?;
    let (c2, _) = run_suite(&cfg, "candidate", &cfg.candidate, 2)?;
    let (b2, _) = run_suite(&cfg, "baseline", &cfg.target, 2)?;
    let (model, models_same) = common_model([&b1, &c1, &c2, &b2]);
    let effort = cfg
        .effort
        .clone()
        .or_else(|| common_effort([&b1, &c1, &c2, &b2]));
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

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    let recorded = if cfg.record {
        Some(record_to_ont(
            &cfg,
            ont_bin.as_deref(),
            &suite_name,
            model.as_deref(),
            effort.as_deref(),
            &candidate,
            now_secs,
        )?)
    } else {
        None
    };

    let check_criterion_payload = build_check_criterion_payload(
        &cfg,
        &verdict,
        &reason,
        &suite_name,
        model.as_deref(),
        effort.as_deref(),
        &baseline,
        &candidate,
        recorded.as_ref(),
        now_secs,
    );

    Ok(Proposal {
        verdict,
        reason,
        goal: cfg.goal,
        target: cfg.target,
        candidate_path: cfg.candidate,
        suite: cfg.suite,
        runs_per_side: RUNS_PER_SIDE,
        model,
        effort,
        baseline,
        candidate,
        delta,
        recorded,
        check_criterion_payload,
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
