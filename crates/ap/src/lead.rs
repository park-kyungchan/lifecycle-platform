//! `ap lead start`: the launch of one Lead session of a wave on the Claude Code CLI or the
//! Antigravity CLI, in a new Herdr tab, with its model held to the policy's model lists and its
//! context profile from the policy's `roles` (`specs/ap/program.md` R4 to R10). It starts one new
//! session and sends no input to any session that is already running.
use crate::client;
use crate::host::{Failure, Host, System, error, fail, new_session_id};
use crate::store;
use serde_json::{Map, Value, json};
use std::{ffi::OsString, io::Write, process::ExitCode};

pub const HELP: &str = "Usage: ap lead start --cli <claude|agy> --model <model> --wave <wave> [--account <dir>] [--role <execution_lead|exception_lead|program_lead>] [--minutes <1-60>] [--dry-run] [--store <path>] [--policy <file>]\nStarts one Lead session of a wave in a new Herdr tab: the CLI claude or agy (codex and any other word are refused unsupported_cli), a model of models.allowed that matches no pattern of models.never (else model_not_allowed), the role's context window, compaction point, denied tools and limits from the policy's roles.<role> (else the defaults), and the wave brief as its first prompt. With --minutes the session's command runs under timeout and ends after at most that many minutes (1 to 60). An agy Lead runs with HOME=<account> (default /root/.agy-accounts/a), GH_CONFIG_DIR=/root/.config/gh and GIT_CONFIG_GLOBAL=/root/.gitconfig. With --dry-run it prints the launch plan and starts nothing; without it, outside Herdr it is refused herdr_unavailable. It never sends input to a running session (specs/ap/program.md).\n";

/// The CLIs a Lead starts on (R4); `codex` is not one of them.
pub const CLIS: [&str; 2] = ["claude", "agy"];
/// The roles of a Lead, the first the default (R1).
pub const ROLES: [&str; 3] = ["execution_lead", "exception_lead", "program_lead"];
/// The account of an `agy` Lead without `--account` (R7).
pub const AGY_ACCOUNT: &str = "/root/.agy-accounts/a";
/// The state of `gh` and the global Git configuration an `agy` Lead reads although its `HOME` is
/// its account (R7).
pub const GH_CONFIG_DIR: &str = "/root/.config/gh";
pub const GIT_CONFIG_GLOBAL: &str = "/root/.gitconfig";
/// The `agy` flag that runs the first prompt and keeps the session open.
pub const AGY_PROMPT_FLAG: &str = "--prompt-interactive";
/// The effort of a Claude Lead whose role names none (R7).
pub const EFFORT: &str = "high";
/// The bound of one call of `herdr` (R9).
const HERDR_MS: u64 = 60_000;
/// The longest bound `--minutes` admits: an exception Lead session is at most an hour.
pub const MINUTES_MAX: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartArgs {
    pub cli: String,
    pub model: String,
    pub wave: String,
    pub account: Option<String>,
    pub role: String,
    pub dry_run: bool,
    pub store: Option<String>,
    pub policy: Option<String>,
    /// The bound of the session in minutes, 1 to [`MINUTES_MAX`]; none leaves it unbounded.
    pub minutes: Option<u64>,
}

/// The context profile of a role (R5): the policy's `roles.<role>`, else the defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub context_window: u64,
    pub compact_at: f64,
    pub denied_tools: Vec<String>,
    pub limits: Option<String>,
    pub effort: Option<String>,
    pub from_policy: bool,
}

/// The default profile of `role` (R5).
pub fn default_profile(role: &str) -> Profile {
    let context_window = match role {
        "exception_lead" => 200_000,
        "program_lead" => 850_000,
        _ => 400_000,
    };
    Profile {
        context_window,
        compact_at: 0.9,
        denied_tools: vec![],
        limits: None,
        effort: None,
        from_policy: false,
    }
}

fn plain_key(k: &str) -> bool {
    !k.starts_with('-') && (1..=512).contains(&k.len()) && !k.chars().any(char::is_control)
}
fn plain_word(w: &str) -> bool {
    !w.starts_with('-') && (1..=200).contains(&w.len()) && !w.chars().any(char::is_control)
}
/// An absolute path without a NUL or control character, without a `..` component and without a
/// final `/` (R1).
fn absolute(p: &str) -> bool {
    p.starts_with('/')
        && p.len() > 1
        && !p.ends_with('/')
        && !p.chars().any(char::is_control)
        && !p.split('/').any(|c| c == "..")
}

fn minutes_word(w: &str) -> bool {
    w.len() <= 2
        && w.bytes().all(|b| b.is_ascii_digit())
        && w.parse::<u64>()
            .is_ok_and(|m| (1..=MINUTES_MAX).contains(&m))
}

/// The arguments after `ap lead` (R1): `start`, the three required options, the optional ones, each
/// at most once.
pub fn parse(argv: &[OsString]) -> Result<StartArgs, Failure> {
    let usage = || error("usage", "args");
    let words: Option<Vec<&str>> = argv.iter().map(|a| a.to_str()).collect();
    let words = words.ok_or_else(usage)?;
    let (sub, rest) = words.split_first().ok_or_else(usage)?;
    if *sub != "start" {
        return Err(usage());
    }
    let (mut cli, mut model, mut wave, mut account) = (None, None, None, None);
    let (mut role, mut dry_run, mut store, mut policy) = (None, false, None, None);
    let mut minutes: Option<u64> = None;
    let mut it = rest.iter().copied();
    fn value<'a>(
        it: &mut impl Iterator<Item = &'a str>,
        ok: fn(&str) -> bool,
    ) -> Result<String, Failure> {
        let v = it.next().filter(|v| ok(v)).map(str::to_owned);
        v.ok_or_else(|| error("usage", "args"))
    }
    while let Some(arg) = it.next() {
        match arg {
            "--cli" if cli.is_none() => cli = Some(value(&mut it, plain_word)?),
            "--model" if model.is_none() => model = Some(value(&mut it, plain_word)?),
            "--wave" if wave.is_none() => wave = Some(value(&mut it, plain_key)?),
            "--account" if account.is_none() => account = Some(value(&mut it, absolute)?),
            "--role" if role.is_none() => {
                role = Some(value(&mut it, |r| ROLES.contains(&r))?);
            }
            "--store" if store.is_none() => store = Some(value(&mut it, absolute)?),
            "--policy" if policy.is_none() => policy = Some(value(&mut it, absolute)?),
            "--minutes" if minutes.is_none() => {
                let m = value(&mut it, minutes_word)?;
                minutes = Some(m.parse().map_err(|_| usage())?);
            }
            "--dry-run" if !dry_run => dry_run = true,
            _ => return Err(usage()),
        }
    }
    let (Some(cli), Some(model), Some(wave)) = (cli, model, wave) else {
        return Err(usage());
    };
    Ok(StartArgs {
        cli,
        model,
        wave,
        account,
        role: role.unwrap_or_else(|| ROLES[0].to_owned()),
        dry_run,
        store,
        policy,
        minutes,
    })
}

/// The policy file as one JSON object (R5): `--policy`, else the host's path.
pub(crate) fn policy(s: &impl System, given: Option<&str>) -> Result<Value, Failure> {
    let path = match given {
        Some(p) => p.to_owned(),
        None => {
            let file = s
                .policy_file()
                .ok_or_else(|| error("policy_absent", "policy"))?;
            file.to_str()
                .ok_or_else(|| error("policy_invalid", "policy"))?
                .to_owned()
        }
    };
    let bytes = match s.read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(error("policy_absent", "policy"));
        }
        Err(_) => return Err(fail("policy_invalid", "policy", json!("unreadable"))),
    };
    let v: Value = serde_json::from_slice(&bytes)
        .map_err(|_| fail("policy_invalid", "policy", json!("not JSON")))?;
    if !v.is_object() {
        return Err(fail(
            "policy_invalid",
            "policy",
            json!("not one JSON object"),
        ));
    }
    Ok(v)
}

/// Whether `model` is in `models.allowed` and matches no pattern of `models.never` (R5).
pub fn model_allowed(policy: &Value, model: &str) -> bool {
    let allowed = policy["models"]["allowed"].as_array();
    let listed = allowed.is_some_and(|a| a.iter().any(|m| m == model));
    let never = policy["models"]["never"].as_array().into_iter().flatten();
    let barred = never
        .filter_map(Value::as_str)
        .any(|p| crate::run::glob(p, model));
    listed && !barred
}

/// The profile of `role` (R5): the policy's `roles.<role>` read as `ap policy check` reads it.
pub fn profile(policy: &Value, role: &str) -> Result<Profile, Failure> {
    let roles = crate::policy::roles(policy)?;
    Ok(match roles.into_iter().find(|(name, _)| name == role) {
        Some((_, r)) => Profile {
            context_window: r.context_window,
            compact_at: r.compact_at,
            denied_tools: r.denied_tools,
            limits: r.limits,
            effort: r.effort,
            from_policy: true,
        },
        None => default_profile(role),
    })
}

/// The wave as the store holds it (R6): absent `unknown_wave`, ended `wave_done`.
fn wave(s: &mut impl System, store: Option<&str>, key: &str) -> Result<Value, Failure> {
    let found = match client::resolve(s, store)? {
        Some(endpoint) => store::get(&mut client::Transport::new(s, endpoint), None, "wave", key),
        None => store::get(s, store, "wave", key),
    };
    let found = store::at(found, "wave")?;
    let w = found.ok_or_else(|| fail("unknown_wave", "wave", json!(key)))?;
    if w["state"] == "done" {
        return Err(fail("wave_done", "wave", json!(key)));
    }
    Ok(w)
}

/// The command that prints the wave brief, the Lead's first read (R7).
pub fn brief_command(wave: &str, store: Option<&str>) -> Vec<String> {
    let mut c = vec!["ap", "wave", "brief", wave, "--text"];
    if let Some(store) = store {
        c.extend(["--store", store]);
    }
    c.into_iter().map(str::to_owned).collect()
}

/// The first prompt of the Lead (R7): its role, the wave and the command of its brief.
pub fn prompt(role: &str, wave: &str, store: Option<&str>, limits: Option<&str>) -> String {
    let command = brief_command(wave, store).join(" ");
    let mut p = format!(
        "You are the {role} of the wave {wave}. Read its brief first with `{command}`, then lead the wave by the lead skill."
    );
    if let Some(limits) = limits {
        p.push_str(&format!(" The limits of the role: {limits}."));
    }
    p
}

/// The launch plan (R7, R8): the argv, the environment the launch sets, the profile, the brief.
pub fn plan(
    s: &mut impl System,
    a: &StartArgs,
    policy: &Value,
    wave: &Value,
) -> Result<Value, Failure> {
    let profile = profile(policy, &a.role)?;
    let session = new_session_id(s)?;
    let prompt = prompt(
        &a.role,
        &a.wave,
        a.store.as_deref(),
        profile.limits.as_deref(),
    );
    let mut env: Vec<(&str, String)> = vec![];
    let mut argv: Vec<String> = vec![a.cli.clone(), "--model".into(), a.model.clone()];
    let effort = profile.effort.clone().unwrap_or_else(|| EFFORT.to_owned());
    match a.cli.as_str() {
        "claude" => {
            let pct = (profile.compact_at * 100.0).round();
            env.push((
                "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
                profile.context_window.to_string(),
            ));
            env.push(("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE", format!("{pct:.0}")));
            env.push(("DISABLE_AUTOUPDATER", "1".into()));
            if let Some(account) = &a.account {
                env.push(("CLAUDE_CONFIG_DIR", account.clone()));
            }
            argv.extend(["--effort".into(), effort.clone()]);
            if !profile.denied_tools.is_empty() {
                argv.extend(["--disallowedTools".into(), profile.denied_tools.join(",")]);
            }
        }
        _ => {
            let home = a.account.clone().unwrap_or_else(|| AGY_ACCOUNT.to_owned());
            env.push(("HOME", home));
            env.push(("GH_CONFIG_DIR", GH_CONFIG_DIR.into()));
            env.push(("GIT_CONFIG_GLOBAL", GIT_CONFIG_GLOBAL.into()));
            env.push(("AGY_CLI_DISABLE_AUTO_UPDATE", "true".into()));
            // `agy` reads a prompt only from `-p`, `-i` or stdin; a bare
            // positional prompt is refused, so the first prompt goes in
            // interactively and the session continues.
            argv.push(AGY_PROMPT_FLAG.into());
        }
    }
    env.push(("AP_SESSION_ID", session.clone()));
    argv.push(prompt.clone());
    let env: Map<String, Value> = env
        .into_iter()
        .map(|(k, v)| (k.to_owned(), json!(v)))
        .collect();
    let mut plan = json!({
        "cli": a.cli,
        "model": a.model,
        "role": a.role,
        "wave": a.wave,
        "session": session,
        "dry_run": a.dry_run,
        "profile": {
            "source": if profile.from_policy { "policy" } else { "default" },
            "context_window": profile.context_window,
            "compact_at": profile.compact_at,
            "denied_tools": profile.denied_tools,
            "limits": profile.limits,
            "effort": if a.cli == "claude" { json!(effort) } else { Value::Null },
        },
        "argv": argv,
        "env": env,
        "brief": {
            "command": brief_command(&a.wave, a.store.as_deref()),
            "intent": wave["intent"]["native_key"],
            "state": wave["state"],
        },
        "prompt": prompt,
        "label": label(&a.wave),
    });
    // The bound is shown only when one is given, so a plan without `--minutes` is unchanged.
    if let Some(m) = a.minutes {
        plan["minutes"] = json!(m);
    }
    Ok(plan)
}

/// The Herdr label of the tab (R9): `lead-` and the wave's key, at most 32 bytes of
/// `[a-z0-9_-]`.
pub fn label(wave: &str) -> String {
    let word: String = wave
        .chars()
        .map(|c| c.to_ascii_lowercase())
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let mut l = format!("lead-{word}");
    l.truncate(32);
    l
}

/// One word for a POSIX shell: in single quotes, a single quote as `'\''`.
pub fn quote(w: &str) -> String {
    format!("'{}'", w.replace('\'', r"'\''"))
}

/// The command line the new tab's shell runs (R9): `env`, the plan's variables, then its argv;
/// with a bound of minutes, `timeout` and the bound in seconds first, so the session ends then.
pub fn command_line(plan: &Value) -> String {
    let mut words = vec![];
    if let Some(m) = plan["minutes"].as_u64() {
        words.extend(["timeout".to_owned(), format!("{}s", m * 60)]);
    }
    words.push("env".to_owned());
    for (k, v) in plan["env"].as_object().into_iter().flatten() {
        words.push(quote(&format!("{k}={}", v.as_str().unwrap_or_default())));
    }
    for w in plan["argv"].as_array().into_iter().flatten() {
        words.push(quote(w.as_str().unwrap_or_default()));
    }
    words.join(" ")
}

fn herdr(s: &mut impl System, args: &[&str]) -> Result<Value, Failure> {
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let reply = s
        .call("herdr", &args, &Value::Null, HERDR_MS)
        .map_err(|f| {
            fail(
                "herdr_failed",
                "herdr",
                json!({"step": args[0], "cause": f.code}),
            )
        })?;
    let v: Value = serde_json::from_slice(&reply.stdout).unwrap_or(Value::Null);
    if !reply.success {
        return Err(fail(
            "herdr_failed",
            "herdr",
            json!({"step": args[0], "exit": reply.exit}),
        ));
    }
    Ok(v)
}

/// Whether the caller runs in a Herdr pane (R9): `HERDR_ENV` is `1`.
fn in_herdr(s: &impl System) -> bool {
    s.environment()
        .into_iter()
        .rev()
        .find(|(k, _)| k == "HERDR_ENV")
        .is_some_and(|(_, v)| v == "1")
}

/// Query `sql_pool_daily_share` best-effort (`None` on pre-56 stores or unreadable answer).
pub fn pool_daily_share(
    s: &mut impl System,
    store: Option<&str>,
    provider: Option<&str>,
) -> Option<Value> {
    let mut params = json!({});
    if let Some(p) = provider.filter(|t| !t.is_empty()) {
        params["provider"] = json!(p);
    }
    store::function(s, store, "sql_pool_daily_share", &params).ok()
}

/// `ap lead start` (R4 to R9): the plan, and without `--dry-run` the launch in a new Herdr tab.
pub fn start(s: &mut impl System, a: &StartArgs) -> Result<Value, Failure> {
    if !CLIS.contains(&a.cli.as_str()) {
        return Err(fail("unsupported_cli", "cli", json!(a.cli)));
    }
    let policy = policy(s, a.policy.as_deref())?;
    if !model_allowed(&policy, &a.model) {
        return Err(fail("model_not_allowed", "model", json!(a.model)));
    }
    // A malformed `roles` is refused before the store is read.
    profile(&policy, &a.role)?;
    let w = wave(s, a.store.as_deref(), &a.wave)?;
    let mut plan = plan(s, a, &policy, &w)?;
    if let Some(share) = pool_daily_share(s, a.store.as_deref(), None) {
        plan["pool_daily_share"] = share;
    }
    if a.dry_run {
        plan["status"] = json!("planned");
        return Ok(plan);
    }
    if !in_herdr(s) {
        return Err(error("herdr_unavailable", "herdr"));
    }
    let cwd = s
        .cwd()
        .ok()
        .and_then(|d| d.to_str().map(str::to_owned))
        .ok_or_else(|| error("io_error", "cwd"))?;
    let label = label(&a.wave);
    let tab = herdr(
        s,
        &[
            "tab",
            "create",
            "--cwd",
            &cwd,
            "--label",
            &label,
            "--no-focus",
        ],
    )?;
    let pane = tab["result"]["root_pane"]["pane_id"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| fail("herdr_failed", "herdr", json!({"step": "tab"})))?;
    let line = command_line(&plan);
    herdr(s, &["pane", "run", &pane, &line])?;
    plan["status"] = json!("started");
    plan["tab"] = tab["result"]["tab"]["tab_id"].clone();
    plan["pane"] = json!(pane);
    Ok(plan)
}

/// `ap lead <args>`: the plan or the launch on standard output, exit 0; a refusal as one JSON line on
/// standard error, exit 2 (3 when a call of `herdr` failed); a failed write of the answer, exit 4.
pub fn cli(argv: &[OsString]) -> ExitCode {
    let result = parse(argv).and_then(|a| start(&mut Host, &a));
    let (written, code) = match result {
        Ok(v) => (std::io::stdout().write_all(format!("{v}\n").as_bytes()), 0),
        Err(f) => {
            let code = if f.code == "herdr_failed" { 3 } else { 2 };
            let v =
                json!({"error": {"code": store::code(&f), "field": f.field, "detail": f.detail}});
            (writeln!(std::io::stderr(), "{v}"), code)
        }
    };
    ExitCode::from(if written.is_ok() { code } else { 4 })
}
