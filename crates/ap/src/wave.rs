//! `ap wave brief|result|plan`: wave packet reads (`sql_wave_brief`, `sql_open_questions`), the
//! derived wave result (`sql_wave_brief`, `sql_wave_result`), and
//! deterministic wave-plan compilation from JSON (`add_unit` as draft, dependency-gated
//! `ready_unit` via `ap unit ready`, and optional `ap unit write` without a page look for repo
//! units) under Lead authority (`specs/ap/wave.md`).
use crate::client;
use crate::host::{
    Answer, Examined, Failure, Host, LIMIT, Network, System, WayOut, digest, error, fail,
};
use crate::status::{self, DeliveryFiles};
use crate::store::{self, at, work::objects};
use crate::unit::{
    SESSION_VARIABLES, drawn_request_id,
    object::{self, Call as UnitCall},
    page_write,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::Write,
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

pub const HELP: &str = "Usage: ap wave brief <wave> [--store <path>] [--text]\n       ap wave result <wave> [--store <path>] [--text]\n       ap wave plan <wave> <plan-file> [--store <path>] [--session <id>] [--agent <name>] [--dry-run] [--write]\nReads a wave brief packet from sql_wave_brief and sql_open_questions (read-only), reads the derived wave result from sql_wave_brief and sql_wave_result (read-only), or compiles a JSON wave plan into draft units and readies only drafts whose depends_on are merged/done and whose depends_delivered are installed (specs/ap/wave.md).\n";

/// Page properties copied from a plan unit block into an `ap unit add` request.
const ADD_PROPERTIES: [&str; 22] = [
    "class",
    "origin",
    "objective",
    "interface",
    "invariants",
    "acceptance",
    "not_built",
    "write_set",
    "read_first",
    "specs",
    "notes",
    "verifier_questions",
    "report",
    "repository",
    "branch",
    "implementer",
    "verifier",
    "estimate_lines",
    "depends_on",
    "kind",
    "use",
    "depends_delivered",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BriefArgs {
    pub wave: String,
    pub store: Option<String>,
    pub text: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanArgs {
    pub wave: String,
    pub plan_file: String,
    pub store: Option<String>,
    pub session: Option<String>,
    pub agent: Option<String>,
    pub dry_run: bool,
    pub write: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Brief(BriefArgs),
    /// `ap wave result`: same arguments as `brief` (`specs/ap/wave.md` R8).
    Result(BriefArgs),
    Plan(PlanArgs),
}

fn plain_key(k: &str) -> bool {
    !k.starts_with('-') && (1..=512).contains(&k.len()) && !k.chars().any(char::is_control)
}

fn plain_path(p: &str) -> bool {
    !p.is_empty() && !p.starts_with('-') && !p.chars().any(char::is_control)
}

/// Parses arguments after `ap wave` (`specs/ap/wave.md` R1).
pub fn parse(argv: &[OsString]) -> Result<Command, Failure> {
    let usage = || error("usage", "args");
    let words: Option<Vec<&str>> = argv.iter().map(|a| a.to_str()).collect();
    let words = words.ok_or_else(usage)?;
    let (sub, rest) = words.split_first().ok_or_else(usage)?;
    match *sub {
        "brief" => parse_brief(rest).map(Command::Brief),
        "result" => parse_brief(rest).map(Command::Result),
        "plan" => parse_plan(rest),
        _ => Err(usage()),
    }
}

fn parse_brief(words: &[&str]) -> Result<BriefArgs, Failure> {
    let usage = || error("usage", "args");
    let (mut wave, mut store, mut text) = (None, None, false);
    let mut it = words.iter().copied();
    while let Some(arg) = it.next() {
        match arg {
            "--text" if !text => text = true,
            "--store" if store.is_none() => {
                let p = it.next().filter(|p| p.starts_with('/'));
                store = Some(p.ok_or_else(usage)?.to_owned());
            }
            w if wave.is_none() && plain_key(w) => wave = Some(w.to_owned()),
            _ => return Err(usage()),
        }
    }
    let wave = wave.ok_or_else(usage)?;
    Ok(BriefArgs { wave, store, text })
}

fn parse_plan(words: &[&str]) -> Result<Command, Failure> {
    let usage = || error("usage", "args");
    let (mut wave, mut plan_file) = (None, None);
    let (mut store, mut session, mut agent) = (None, None, None);
    let (mut dry_run, mut write) = (false, false);
    let mut it = words.iter().copied();
    while let Some(arg) = it.next() {
        match arg {
            "--store" if store.is_none() => {
                let p = it.next().filter(|p| p.starts_with('/'));
                store = Some(p.ok_or_else(usage)?.to_owned());
            }
            "--session" if session.is_none() => {
                let v = it.next().filter(|v| !v.is_empty());
                session = Some(v.ok_or_else(usage)?.to_owned());
            }
            "--agent" if agent.is_none() => {
                let v = it.next().filter(|v| !v.is_empty());
                agent = Some(v.ok_or_else(usage)?.to_owned());
            }
            "--dry-run" if !dry_run => dry_run = true,
            "--write" if !write => write = true,
            w if wave.is_none() && plain_key(w) => wave = Some(w.to_owned()),
            p if wave.is_some() && plan_file.is_none() && plain_path(p) => {
                plan_file = Some(p.to_owned());
            }
            _ => return Err(usage()),
        }
    }
    let (Some(wave), Some(plan_file)) = (wave, plan_file) else {
        return Err(usage());
    };
    Ok(Command::Plan(PlanArgs {
        wave,
        plan_file,
        store,
        session,
        agent,
        dry_run,
        write,
    }))
}

fn env_var(s: &impl System, key: &str) -> Option<String> {
    s.environment()
        .into_iter()
        .rev()
        .find(|(k, v)| k == key && !v.is_empty())
        .map(|(_, v)| v)
}

fn one(t: &str) -> String {
    t.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn dash(v: &Value) -> String {
    match v.as_str() {
        Some(s) if !s.is_empty() => one(s),
        _ => "-".to_owned(),
    }
}

fn cell(v: &Value) -> String {
    match v {
        Value::Null => "-".to_owned(),
        Value::String(s) if s.is_empty() => "-".to_owned(),
        Value::String(s) => one(s),
        other => other.to_string(),
    }
}

/// Read-only wave brief packet from `sql_wave_brief` and `sql_open_questions` (`specs/ap/wave.md` R2).
pub fn brief(s: &mut impl System, store: Option<&str>, wave: &str) -> Result<Value, Failure> {
    if !plain_key(wave) {
        return Err(error("invalid_input", "wave"));
    }
    let remote = client::resolve(s, store)?;
    match remote {
        Some(endpoint) => {
            let mut transport = client::Transport::new(s, endpoint);
            brief_inner(&mut transport, None, wave)
        }
        None => brief_inner(s, store, wave),
    }
}

fn brief_inner(s: &mut impl System, store: Option<&str>, wave: &str) -> Result<Value, Failure> {
    let briefs = at(
        store::function(s, store, "sql_wave_brief", &json!({"wave": wave})),
        "sql_wave_brief",
    )?;
    let row = briefs
        .as_array()
        .and_then(|rows| rows.first())
        .cloned()
        .ok_or_else(|| fail("unknown_wave", "wave", json!(wave)))?;
    let questions = at(
        store::function(s, store, "sql_open_questions", &json!({"wave": wave})),
        "sql_open_questions",
    )?;
    if !questions.is_array() {
        return Err(error("store_answer_unreadable", "sql_open_questions"));
    }
    Ok(json!({
        "wave": wave,
        "brief": row,
        "open_questions": questions,
    }))
}

/// Compact plain-text formatting of `ap wave brief --text` for P13 exception Lead packets (`specs/ap/wave.md` R2).
pub fn brief_text(v: &Value) -> String {
    let b = &v["brief"];
    let mut out = String::new();
    out.push_str(&format!(
        "wave {} intent={} number={} priority={} state={}\n",
        dash(&v["wave"]),
        dash(&b["intent_key"]),
        cell(&b["number"]),
        cell(&b["priority"]),
        dash(&b["state"]),
    ));
    out.push_str(&format!(
        "design path={} heading={} digest={} plan_digest={}\n",
        dash(&b["design_path"]),
        dash(&b["design_heading"]),
        dash(&b["design_digest"]),
        dash(&b["plan_digest"]),
    ));
    out.push_str(&format!(
        "lease session={} until={} limits={}\n",
        dash(&b["lead_session"]),
        dash(&b["lead_lease_until"]),
        dash(&b["limits"]),
    ));
    out.push_str(&format!(
        "counts units={} open={} merged={} decisions={} holds={} open_questions={} user_questions={}\n",
        cell(&b["units"]),
        cell(&b["units_open"]),
        cell(&b["units_merged"]),
        cell(&b["decisions"]),
        cell(&b["active_holds"]),
        cell(&b["open_questions"]),
        cell(&b["open_user_questions"]),
    ));
    let questions = v["open_questions"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    if questions.is_empty() {
        out.push_str("open_questions none\n");
    } else {
        for q in questions {
            out.push_str(&format!(
                "question {} to={} class={} unit={} due={}: {}\n",
                dash(&q["question"]),
                dash(&q["to"]),
                dash(&q["class"]),
                dash(&q["unit_key"]),
                dash(&q["due_at"]),
                dash(&q["text"]),
            ));
        }
    }
    out
}

/// Read-only derived wave result from `sql_wave_brief` and `sql_wave_result` (`specs/ap/wave.md` R8).
pub fn result(s: &mut impl System, store: Option<&str>, wave: &str) -> Result<Value, Failure> {
    if !plain_key(wave) {
        return Err(error("invalid_input", "wave"));
    }
    match client::resolve(s, store)? {
        Some(endpoint) => {
            let mut transport = client::Transport::new(s, endpoint);
            result_inner(&mut transport, None, wave)
        }
        None => result_inner(s, store, wave),
    }
}

fn result_inner(s: &mut impl System, store: Option<&str>, wave: &str) -> Result<Value, Failure> {
    let briefs = at(
        store::function(s, store, "sql_wave_brief", &json!({"wave": wave})),
        "sql_wave_brief",
    )?;
    let row = briefs
        .as_array()
        .and_then(|rows| rows.first())
        .cloned()
        .ok_or_else(|| fail("unknown_wave", "wave", json!(wave)))?;
    let rows = at(
        store::function(s, store, "sql_wave_result", &json!({"wave": wave})),
        "sql_wave_result",
    )?;
    if !rows.is_array() {
        return Err(error("store_answer_unreadable", "sql_wave_result"));
    }
    Ok(json!({
        "status": "ok",
        "wave": wave,
        "brief": row,
        "rows": rows,
    }))
}

/// Deterministic plain-text summary of `ap wave result --text` (`specs/ap/wave.md` R8): the wave
/// header, its state and counts, then one line per `sql_wave_result` row in the store's order.
pub fn result_text(v: &Value) -> String {
    let b = &v["brief"];
    let rows = v["rows"].as_array().map_or(&[][..], Vec::as_slice);
    let mut out = String::new();
    out.push_str(&format!(
        "wave {} intent={} number={} priority={} state={}\n",
        dash(&v["wave"]),
        dash(&b["intent_key"]),
        cell(&b["number"]),
        cell(&b["priority"]),
        dash(&b["state"]),
    ));
    out.push_str(&format!(
        "opened={} ended={} end_reason={}\n",
        dash(&b["opened_at"]),
        dash(&b["ended_at"]),
        dash(&b["end_reason"]),
    ));
    out.push_str(&format!(
        "counts units={} open={} merged={} decisions={} holds={} open_questions={} user_questions={} rows={}\n",
        cell(&b["units"]),
        cell(&b["units_open"]),
        cell(&b["units_merged"]),
        cell(&b["decisions"]),
        cell(&b["active_holds"]),
        cell(&b["open_questions"]),
        cell(&b["open_user_questions"]),
        rows.len(),
    ));
    if rows.is_empty() {
        out.push_str("rows none\n");
    }
    for r in rows {
        out.push_str(&format!(
            "{} {} state={} at={}: {}\n",
            cell(&r["kind"]),
            cell(&r["key"]),
            cell(&r["state"]),
            cell(&r["at"]),
            cell(&r["detail"]),
        ));
    }
    out
}

/// Enforces VPS Lead authority before any read or write of `ap wave plan` (`specs/ap/wave.md` R3,
/// `specs/ap/roles.md` R8, R9).
fn guard_lead(s: &impl System, store: Option<&str>) -> Result<(), Failure> {
    if let Some(role) = env_var(s, "ONT_ROLE")
        && role != "lead"
    {
        return Err(fail("role_not_admitted", "ONT_ROLE", json!(role)));
    }
    if env_var(s, "AP_DOOR").is_some() {
        return Err(fail("role_not_admitted", "AP_DOOR", json!("stage_door")));
    }
    for key in ["ONT_PRINCIPAL", "AP_PRINCIPAL"] {
        if let Some(principal) = env_var(s, key)
            && principal.starts_with("ts:")
        {
            return Err(fail("role_not_admitted", "principal", json!(principal)));
        }
    }
    if env_var(s, "AP_CHECK_HOST").as_deref() == Some("pc") {
        return Err(fail("role_not_admitted", "principal", json!("pc")));
    }
    if client::resolve(s, store)?.is_some() {
        return Err(fail("remote_mode_unsupported", "verb", json!("wave plan")));
    }
    Ok(())
}

/// Delegates to `S` while stripping `ONT_ROLE=lead` from `environment()` so `object::execute` and
/// `page_write::execute` (which check `lead_in_environment`) do not reject a Lead caller whose
/// environment explicitly carries `ONT_ROLE=lead`.
struct StripLeadRole<'a, S: System>(&'a mut S);

impl<S: System> System for StripLeadRole<'_, S> {
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        self.0.call(program, args, input, ms)
    }
    fn call_limit(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        limit: u64,
    ) -> Answer {
        self.0.call_limit(program, args, input, ms, limit)
    }
    fn call_env(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        env: &[(&str, &str)],
    ) -> Answer {
        self.0.call_env(program, args, input, ms, env)
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.0.read(path)
    }
    fn workspace_root(&self) -> PathBuf {
        self.0.workspace_root()
    }
    fn work_root(&self) -> PathBuf {
        self.0.work_root()
    }
    fn platforms_root(&self) -> PathBuf {
        self.0.platforms_root()
    }
    fn external_root(&self) -> PathBuf {
        self.0.external_root()
    }
    fn home(&self) -> Option<PathBuf> {
        self.0.home()
    }
    fn cwd(&self) -> std::io::Result<PathBuf> {
        self.0.cwd()
    }
    fn directory(&self, path: &str) -> std::io::Result<PathBuf> {
        self.0.directory(path)
    }
    fn now(&self) -> Instant {
        self.0.now()
    }
    fn wall(&self) -> SystemTime {
        self.0.wall()
    }
    fn pause(&mut self, duration: Duration) {
        self.0.pause(duration);
    }
    fn launch(
        &mut self,
        argv: &[String],
        env: &[(String, String)],
        cwd: &str,
        files: [std::fs::File; 3],
    ) -> std::io::Result<std::process::Child> {
        self.0.launch(argv, env, cwd, files)
    }
    fn launched_finished(&self, pid: u32) {
        self.0.launched_finished(pid);
    }
    fn units(&self) -> bool {
        self.0.units()
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.0.policy_file()
    }
    fn git_hooks(&self) -> Option<PathBuf> {
        self.0.git_hooks()
    }
    fn examine_key(&self, path: &str) -> std::io::Result<Examined> {
        self.0.examine_key(path)
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.0
            .environment()
            .into_iter()
            .filter(|(k, v)| !(k == "ONT_ROLE" && v == "lead"))
            .collect()
    }
    fn network(&mut self) -> std::io::Result<Network> {
        self.0.network()
    }
    fn way_out(&self) -> Arc<dyn WayOut> {
        self.0.way_out()
    }
    fn store_url_env(&self) -> Option<OsString> {
        self.0.store_url_env()
    }
    fn client_policy_file(&self) -> Option<PathBuf> {
        self.0.client_policy_file()
    }
}

fn resolve_session(
    s: &impl System,
    explicit: Option<&str>,
    dry_run: bool,
) -> Result<String, Failure> {
    if let Some(id) = explicit {
        return Ok(id.to_owned());
    }
    let env = s.environment();
    if let Some(found) = SESSION_VARIABLES.iter().find_map(|name| {
        env.iter()
            .rev()
            .find(|(k, v)| k == name && !v.is_empty())
            .map(|(_, v)| v.clone())
    }) {
        return Ok(found);
    }
    if dry_run {
        return Ok("dry-run".to_owned());
    }
    Err(error("usage", "session"))
}

struct ParsedPlan {
    sha256: String,
    default_lane: String,
    default_intent: Option<String>,
    blocks: Vec<(String, Map<String, Value>)>,
    add_order: Vec<usize>,
}

fn dep_strings(block: &Map<String, Value>, field: &str) -> Vec<String> {
    block
        .get(field)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().or_else(|| v["native_key"].as_str()))
        .map(str::to_owned)
        .collect()
}

/// Topological sort of intra-plan dependencies (`depends_on` and `depends_delivered`), preserving
/// original plan order for ties; refuses cycles with `dependency_cycle`.
fn topological_order(blocks: &[(String, Map<String, Value>)]) -> Result<Vec<usize>, Failure> {
    let index: BTreeMap<&str, usize> = blocks
        .iter()
        .enumerate()
        .map(|(i, (k, _))| (k.as_str(), i))
        .collect();
    let n = blocks.len();
    let mut indeg = vec![0usize; n];
    let mut adj: Vec<Vec<usize>> = vec![vec![]; n];
    for (i, (_, block)) in blocks.iter().enumerate() {
        let mut seen = BTreeSet::new();
        for dep in dep_strings(block, "depends_on")
            .into_iter()
            .chain(dep_strings(block, "depends_delivered"))
        {
            if let Some(&j) = index.get(dep.as_str())
                && seen.insert(j)
            {
                adj[j].push(i);
                indeg[i] += 1;
            }
        }
    }
    let mut ready: BTreeSet<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
    let mut order = Vec::with_capacity(n);
    while let Some(u) = ready.pop_first() {
        order.push(u);
        for &v in &adj[u] {
            indeg[v] -= 1;
            if indeg[v] == 0 {
                ready.insert(v);
            }
        }
    }
    if order.len() != n {
        let stuck: Vec<&str> = (0..n)
            .filter(|&i| indeg[i] > 0)
            .map(|i| blocks[i].0.as_str())
            .collect();
        return Err(fail("dependency_cycle", "units", json!(stuck)));
    }
    Ok(order)
}

fn load_plan(s: &impl System, wave: &str, plan_file: &str) -> Result<ParsedPlan, Failure> {
    let bytes = s
        .read(plan_file)
        .map_err(|_| error("plan_unreadable", "plan_file"))?;
    if bytes.len() as u64 > LIMIT {
        return Err(error("input_too_large", "plan_file"));
    }
    let sha256 = digest(&bytes);
    let doc: Value =
        serde_json::from_slice(&bytes).map_err(|_| error("invalid_input", "plan_file"))?;
    let obj = doc
        .as_object()
        .ok_or_else(|| error("invalid_input", "plan_file"))?;
    if let Some(plan_wave) = obj.get("wave")
        && plan_wave.as_str() != Some(wave)
    {
        return Err(fail(
            "invalid_input",
            "wave",
            json!({"expected": wave, "got": plan_wave}),
        ));
    }
    let default_lane = match obj.get("lane") {
        None | Some(Value::Null) => "objective".to_owned(),
        Some(Value::String(l)) => l.clone(),
        _ => return Err(error("invalid_input", "lane")),
    };
    let default_intent = match obj.get("intent") {
        None | Some(Value::Null) => None,
        Some(Value::String(i)) if !i.is_empty() => Some(i.clone()),
        _ => return Err(error("invalid_input", "intent")),
    };
    let units = obj
        .get("units")
        .and_then(Value::as_array)
        .ok_or_else(|| error("invalid_input", "units"))?;
    let mut blocks = Vec::with_capacity(units.len());
    let mut seen = BTreeSet::new();
    for (i, item) in units.iter().enumerate() {
        let map = item
            .as_object()
            .ok_or_else(|| error("invalid_input", &format!("units.{i}")))?;
        let key = map
            .get("unit")
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
            .ok_or_else(|| error("invalid_input", &format!("units.{i}.unit")))?;
        if !seen.insert(key.to_owned()) {
            return Err(fail(
                "invalid_input",
                &format!("units.{i}.unit"),
                json!({"duplicate": key}),
            ));
        }
        if let Some(uc) = map.get("use_check")
            && !uc.is_null()
            && !uc.is_string()
        {
            return Err(error("invalid_input", &format!("units.{i}.use_check")));
        }
        blocks.push((key.to_owned(), map.clone()));
    }
    let add_order = topological_order(&blocks)?;
    Ok(ParsedPlan {
        sha256,
        default_lane,
        default_intent,
        blocks,
        add_order,
    })
}

/// Builds an `ap unit add` request body from a plan unit block (`specs/ap/wave.md` R5).
fn build_add_request(
    wave_key: &str,
    plan_sha256: &str,
    wave_intent: Option<&str>,
    wave_number: Option<u64>,
    default_lane: &str,
    (agent, session): (&str, &str),
    (unit_key, block): (&str, &Map<String, Value>),
) -> Value {
    let rid_hash = digest(format!("{wave_key}:{plan_sha256}:add:{unit_key}").as_bytes());
    let rid = format!("wp-{}", &rid_hash[..32]);
    let mut req = Map::new();
    req.insert("request_id".into(), json!(rid));
    req.insert("agent".into(), json!(agent));
    req.insert("session".into(), json!(session));
    req.insert("unit".into(), json!(unit_key));

    let lane = block
        .get("lane")
        .and_then(Value::as_str)
        .unwrap_or(default_lane);
    req.insert("lane".into(), json!(lane));

    if lane == "objective" {
        let intent = block
            .get("intent")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or(wave_intent);
        if let Some(intent) = intent {
            req.insert("intent".into(), json!(intent));
        }
    }

    for prop in ADD_PROPERTIES {
        if let Some(val) = block.get(prop)
            && !val.is_null()
        {
            req.insert(prop.into(), val.clone());
        }
    }

    // Attach the wave's integer number (schema v42 `add_unit` has `wave`, not `wave_ref`).
    if let Some(num) = block.get("wave").and_then(Value::as_u64).or(wave_number) {
        req.insert("wave".into(), json!(num));
    }

    // Default `branch` to `unit/<unit>` for repository units when omitted in the plan block.
    if req
        .get("repository")
        .and_then(Value::as_str)
        .is_some_and(|r| !r.is_empty())
        && !req.contains_key("branch")
    {
        req.insert("branch".into(), json!(format!("unit/{unit_key}")));
    }

    // Fallback `use` from `use_check` when `use` is omitted.
    if !req.contains_key("use")
        && let Some(uc) = block
            .get("use_check")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        req.insert("use".into(), json!(uc));
    }

    Value::Object(req)
}

fn has_acceptance(u: &Value) -> bool {
    u.get("acceptance")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
}

fn ref_keys(v: &Value, field: &str) -> Vec<String> {
    v.get(field)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|d| d["native_key"].as_str().or_else(|| d.as_str()))
        .map(str::to_owned)
        .collect()
}

/// Whether `d` in `depends_delivered` is delivered on this host (matches `work::delivered` /
/// `specs/ap/work.md` R26).
fn delivered(s: &mut impl System, files: &DeliveryFiles, d: &Value) -> bool {
    let merged = d["state"] == "merged" || d["state"] == "done";
    let Some(repository) = d["repository"].as_str().filter(|r| !r.is_empty()) else {
        return d["state"] == "done";
    };
    let Some(request) = &files.request else {
        return false;
    };
    let named = |v: &Value| {
        v.as_str()
            .is_some_and(|r| object::same_repository(r, repository))
    };
    let main = named(&request["repository"]);
    let etc = !main && named(&request["etc"]["repository"]);
    if !main && !etc {
        return merged;
    }
    let Some(record) = files.record.as_ref().filter(|_| merged) else {
        return false;
    };
    let ended = matches!(record["end"].as_str(), Some("current" | "installed"));
    if !ended || record["target"] != status::AP_TARGET {
        return false;
    }
    let tip = match etc {
        false => record["tip"].as_str(),
        true => {
            let e = &record["etc"];
            let done = e.is_object() && matches!(e["result"].as_str(), Some("same" | "installed"));
            e["tip"].as_str().filter(|_| done)
        }
    };
    let hex = |t: &&str| t.len() == 40 && t.bytes().all(|c| c.is_ascii_hexdigit());
    let (Some(tip), Some(commit)) = (tip.filter(hex), d["merged_commit"].as_str().filter(hex))
    else {
        return false;
    };
    let name = repository.split_once('/').map(|(_, n)| n);
    let name = name.filter(|n| !n.is_empty() && !n.contains('/') && *n != "." && *n != "..");
    let Some(name) = name else {
        return false;
    };
    let clone = format!("{}/{name}", files.state);
    let words = ["merge-base", "--is-ancestor", commit, tip];
    crate::review::git(s, &clone, &words).is_ok()
}

/// Checks whether all `depends_on` are `merged`/`done` and all `depends_delivered` are installed.
fn deps_satisfied(
    s: &mut impl System,
    store: Option<&str>,
    unit: &Value,
    delivery_cache: &mut Option<DeliveryFiles>,
) -> Result<bool, Failure> {
    for dep_key in ref_keys(unit, "depends_on") {
        let dep = at(store::get_of::<objects::Unit>(s, store, &dep_key), "unit")?;
        let merged = dep
            .as_ref()
            .is_some_and(|d| d["state"] == "merged" || d["state"] == "done");
        if !merged {
            return Ok(false);
        }
    }
    let deliv_keys = ref_keys(unit, "depends_delivered");
    if !deliv_keys.is_empty() {
        let files = delivery_cache
            .get_or_insert_with(|| status::delivery_files(s))
            .clone();
        for dep_key in deliv_keys {
            let dep = at(
                store::get_of::<objects::Unit>(s, store, &dep_key),
                "depends_delivered",
            )?;
            let ok = dep.as_ref().is_some_and(|d| delivered(s, &files, d));
            if !ok {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Compiles a wave plan JSON into draft units and readies unblocked drafts (`specs/ap/wave.md` R3 to R7).
pub fn plan(s: &mut impl System, args: &PlanArgs) -> Result<(Value, u8), Failure> {
    if !plain_key(&args.wave) {
        return Err(error("invalid_input", "wave"));
    }
    guard_lead(s, args.store.as_deref())?;
    let session = resolve_session(s, args.session.as_deref(), args.dry_run)?;
    let agent = args.agent.as_deref().unwrap_or("lead");
    let parsed = load_plan(s, &args.wave, &args.plan_file)?;

    let store = args.store.as_deref();
    let wave_obj = at(store::get_of::<objects::Wave>(s, store, &args.wave), "wave")?
        .ok_or_else(|| fail("unknown_wave", "wave", json!(args.wave)))?;
    if wave_obj["state"] == "done" {
        return Err(fail("wave_done", "wave", json!(args.wave)));
    }
    let wave_intent = wave_obj["intent"]["native_key"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(parsed.default_intent);
    let wave_number = wave_obj["number"].as_u64();

    let mut added: Vec<String> = vec![];
    let mut existing: Vec<String> = vec![];
    let mut readied: Vec<String> = vec![];
    let mut waiting_deps: Vec<String> = vec![];
    let mut needs_writer: Vec<String> = vec![];
    let mut errors: Vec<Value> = vec![];
    let mut failed_add: BTreeSet<String> = BTreeSet::new();
    let mut existing_states: BTreeMap<String, Value> = BTreeMap::new();

    // Pass 1: Add missing units as `draft` in topological order.
    for &idx in &parsed.add_order {
        let (unit_key, block) = &parsed.blocks[idx];
        if let Some(stored) = at(store::get_of::<objects::Unit>(s, store, unit_key), "unit")? {
            existing.push(unit_key.clone());
            existing_states.insert(unit_key.clone(), stored);
            continue;
        }
        if args.dry_run {
            added.push(unit_key.clone());
            continue;
        }
        let req = build_add_request(
            &args.wave,
            &parsed.sha256,
            wave_intent.as_deref(),
            wave_number,
            &parsed.default_lane,
            (agent, &session),
            (unit_key, block),
        );
        let call = UnitCall {
            op: "add",
            store: args.store.clone(),
            key: None,
            role: None,
            digest: false,
            claim: "lead",
        };
        let mut stripped = StripLeadRole(s);
        match object::execute(&mut stripped, &call, &req) {
            Ok(_) => added.push(unit_key.clone()),
            Err(e) if e.code == "unit_exists" => existing.push(unit_key.clone()),
            Err(e) => {
                failed_add.insert(unit_key.clone());
                errors.push(json!({
                    "unit": unit_key,
                    "step": "add",
                    "code": e.code,
                    "field": e.field,
                    "detail": e.detail,
                }));
            }
        }
    }

    // Pass 2: Ready only `draft` units whose dependencies are satisfied and whose acceptance is non-empty.
    let mut delivery_cache: Option<DeliveryFiles> = None;
    for (unit_key, block) in &parsed.blocks {
        if failed_add.contains(unit_key) {
            continue;
        }
        let current = if args.dry_run {
            match existing_states.get(unit_key) {
                Some(stored) => stored.clone(),
                None => {
                    let mut sim = Value::Object(block.clone());
                    sim["state"] = json!("draft");
                    sim
                }
            }
        } else {
            match at(store::get_of::<objects::Unit>(s, store, unit_key), "unit")? {
                Some(u) => u,
                None => continue,
            }
        };

        if current["state"] != "draft" {
            continue;
        }

        if !deps_satisfied(s, store, &current, &mut delivery_cache)? {
            waiting_deps.push(unit_key.clone());
            continue;
        }

        let mut unit_now = current;
        if !has_acceptance(&unit_now) {
            if !args.write || args.dry_run {
                needs_writer.push(unit_key.clone());
                continue;
            }
            let mut stripped = StripLeadRole(s);
            match page_write::execute(&mut stripped, unit_key, store) {
                Ok((ans, 0)) => {
                    let _ = ans;
                    match at(store::get_of::<objects::Unit>(s, store, unit_key), "unit")? {
                        Some(refreshed) if has_acceptance(&refreshed) => unit_now = refreshed,
                        _ => {
                            needs_writer.push(unit_key.clone());
                            continue;
                        }
                    }
                }
                Ok((ans, _)) => {
                    needs_writer.push(unit_key.clone());
                    errors.push(json!({
                        "unit": unit_key,
                        "step": "write",
                        "code": ans["end"],
                        "field": "unit",
                        "detail": ans["refusal"],
                    }));
                    continue;
                }
                Err(e) => {
                    needs_writer.push(unit_key.clone());
                    errors.push(json!({
                        "unit": unit_key,
                        "step": "write",
                        "code": e.code,
                        "field": e.field,
                        "detail": e.detail,
                    }));
                    continue;
                }
            }
        }

        if args.dry_run {
            readied.push(unit_key.clone());
            continue;
        }

        // Re-check dependencies in case a writer ran; ready via `ap unit ready` logic.
        let _ = unit_now;
        let rid = drawn_request_id(s)?;
        let req = json!({
            "request_id": rid,
            "agent": agent,
            "session": session,
            "unit": unit_key,
        });
        let call = UnitCall {
            op: "ready",
            store: args.store.clone(),
            key: None,
            role: None,
            digest: false,
            claim: "lead",
        };
        let mut stripped = StripLeadRole(s);
        match object::execute(&mut stripped, &call, &req) {
            Ok(_) => readied.push(unit_key.clone()),
            Err(e) => errors.push(json!({
                "unit": unit_key,
                "step": "ready",
                "code": e.code,
                "field": e.field,
                "detail": e.detail,
            })),
        }
    }

    let summary = json!({
        "wave": args.wave,
        "plan_sha256": parsed.sha256,
        "dry_run": args.dry_run,
        "added": added,
        "existing": existing,
        "readied": readied,
        "waiting_deps": waiting_deps,
        "needs_writer": needs_writer,
        "errors": errors,
    });
    let status = if summary["errors"].as_array().is_some_and(Vec::is_empty) {
        0
    } else {
        3
    };
    Ok((summary, status))
}

pub fn cli(argv: &[OsString]) -> ExitCode {
    let answer = parse(argv).and_then(|cmd| match cmd {
        Command::Brief(a) => {
            let v = brief(&mut Host, a.store.as_deref(), &a.wave)?;
            let out = if a.text {
                brief_text(&v)
            } else {
                format!("{v}\n")
            };
            Ok((out, 0u8))
        }
        Command::Result(a) => {
            let v = result(&mut Host, a.store.as_deref(), &a.wave)?;
            let out = if a.text {
                result_text(&v)
            } else {
                format!("{v}\n")
            };
            Ok((out, 0u8))
        }
        Command::Plan(a) => {
            let (v, status) = plan(&mut Host, &a)?;
            Ok((format!("{v}\n"), status))
        }
    });
    let (written, status) = match answer {
        Ok((out, status)) => (std::io::stdout().write_all(out.as_bytes()), status),
        Err(f) => {
            let v =
                json!({"error": {"code": store::code(&f), "field": f.field, "detail": f.detail}});
            (writeln!(std::io::stderr(), "{v}"), 2)
        }
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}
