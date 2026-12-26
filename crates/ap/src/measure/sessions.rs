//! The pass `ap measure sessions` (`specs/ap/measure.md` R2 to R8): the session records of each account, the
//! stage records, and the door's record are read as specified in `specs/ap/measure.md`; each
//! run of route `engineering` is matched to the store's runs, recorded when it has none (carrying stage `end_state`
//! and `duration_seconds`), extended when it grew, and measured by UTC day; the transcript of an `agy` Lead's
//! conversation (the `lead_session` of an intent) is a run of role `lead` the same way (R3). The pass copies no CI run and no
//! line of the check log (R20). Nothing is written but the three actions; no path, cwd, text or input leaves this file but a
//! run's `record`.
use super::count::{Counts, DomainClis, of_agy_tool, of_tool_with, policy_domain_clis, refusals};
use crate::host::{Failure, System, error, id};
use crate::run::{MAX_TIMEOUT, parse_rfc3339};
use crate::store::{self, Actor};
use crate::watch::{epoch, utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque, btree_map::Entry},
    ffi::OsString,
    io::{BufRead, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// The default mtime+size cache of parsed session JSONL summaries (used when `--store` is unset or
/// `AP_SESSIONS_CACHE` names a path). Holds only numeric/metadata aggregates, never message text or tool inputs.
const DEFAULT_CACHE: &str = "/var/lib/agent-platform/measure/sessions-cache.json";
const CACHE_VERSION: u32 = 3;

/// The prices `ap` was built with (R2).
const PRICES: &str = include_str!("../../../../evals/prices.tsv");
pub const STAGE_DIRS: [&str; 3] = [
    "/var/lib/agent-platform/units",
    "/var/lib/agent-platform/reviews",
    "/var/lib/agent-platform/pages",
];
const DOOR_LOG: &str = "/var/lib/agent-platform/door.jsonl";
const ADHOC_DIR: &str = "/var/lib/agent-platform/runs/adhoc";
const VERTEX_LEDGER: &str = "/var/lib/agent-platform/api/vertex-ledger.jsonl";
const CLAUDE_LEDGER: &str = "/var/lib/agent-platform/api/claude-ledger.jsonl";
const TEMP_ROOTS: [&str; 2] = ["/tmp", "/var/tmp"];
/// The word `crates/ap/src/run.rs` gives a Claude stage's `runtime` (`Runtime::word`), also the pass's default.
const RUNTIME: &str = "claude";
/// The runtimes `ap measure sessions` reads and measures (`crates/ap/src/run.rs` `Runtime::word`).
const RUNTIMES: [&str; 3] = ["claude", "agy", "codex"];
/// Additional runtimes ingested from batch ledgers and adhoc sidecars (queried separately when present).
const EXTRA_RUNTIMES: [&str; 3] = ["batch-vertex", "batch-claude", "adhoc"];
/// Stored `run.role` value for batch ledger runs (named constant so static actor-role scan stays clean).
const BATCH_RUN_ROLE: &str = "batch";
/// The model of the lines a code-mode script produces: no model of its own (R5).
const SYNTHETIC: &str = "<synthetic>";
const DAY: u64 = 86_400;

/// Whether a walk skips a directory of this name (R3): a name that begins with `edu-` or `academy-`, and, for a
/// project directory (one directly in a `projects` directory), a name that holds `-edu-`, `-academy-` or
/// `-education-platform`. Bypassed for local numeric telemetry when `AP_MEASURE_INCLUDE_ACADEMY=1` (no message text
/// or tool input is ever stored).
pub fn academy(name: &str, project: bool) -> bool {
    name.starts_with("edu-")
        || name.starts_with("academy-")
        || (project
            && (name.contains("-edu-")
                || name.contains("-academy-")
                || name.contains("-education-platform")))
}

/// Whether a request's topic keeps its session's `agy` conversation unopened (R3): it holds `academy`,
/// `lesson` or `phone`, or a word that begins with `edu` (so that `schedule` and `reduce` do not).
fn barred_topic(topic: &str) -> bool {
    let topic = topic.to_lowercase();
    ["academy", "lesson", "phone"]
        .iter()
        .any(|w| topic.contains(w))
        || topic
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w.starts_with("edu"))
}

// The options (R2).

type Rates = BTreeMap<String, BTreeMap<String, f64>>;
struct Options {
    since: String,
    accounts: Vec<PathBuf>,
    default_accounts: bool,
    work_root: String,
    platforms_root: String,
    stage_dirs: Vec<String>,
    adhoc_dirs: Vec<String>,
    adhoc_explicit: bool,
    vertex_ledger: Option<String>,
    claude_ledger: Option<String>,
    rates: Rates,
    store: Option<String>,
}

/// The rows of a price file as the read-out's `load_prices` reads them: `model`, `kind`, `rate` by a tab.
fn load_prices(text: &str) -> Option<Rates> {
    let mut rates = Rates::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        let [model, kind, value] = cols.as_slice() else {
            return None;
        };
        let value: f64 = value.trim().parse().ok().filter(|v: &f64| v.is_finite())?;
        rates
            .entry((*model).to_owned())
            .or_default()
            .insert((*kind).to_owned(), value);
    }
    Some(rates)
}

/// A UTC day `YYYY-MM-DD` of the calendar, as seconds since 1970 at its start.
pub(super) fn day_start(day: &str) -> Option<u64> {
    let t = epoch(&format!("{day}T00:00:00Z"))?;
    (utc(t).get(..10) == Some(day)).then_some(t)
}

fn options(s: &impl System, argv: &[OsString]) -> Result<Options, Failure> {
    let usage = || error("usage", "args");
    let mut words = vec![];
    for a in argv {
        words.push(a.to_str().ok_or_else(usage)?.to_owned());
    }
    let mut once: BTreeMap<&str, String> = BTreeMap::new();
    let (mut accounts, mut stage_dirs, mut adhoc_dirs) = (vec![], vec![], vec![]);
    let mut it = words.iter();
    while let Some(w) = it.next() {
        let name = match w.as_str() {
            n @ ("--since" | "--accounts" | "--work-root" | "--platforms-root" | "--stage-dir"
            | "--adhoc-dir" | "--vertex-ledger" | "--claude-ledger" | "--prices"
            | "--store") => n,
            _ => return Err(usage()),
        };
        let value = it.next().ok_or_else(usage)?.clone();
        match name {
            "--accounts" => accounts.push(value),
            "--stage-dir" => stage_dirs.push(value),
            "--adhoc-dir" => adhoc_dirs.push(value),
            _ => {
                if once.insert(name, value).is_some() {
                    return Err(usage());
                }
            }
        }
    }
    let invalid = |f: &str| error("invalid_input", f);
    let absolute = |v: &String| v.starts_with('/');
    if !accounts.iter().all(absolute) {
        return Err(invalid("accounts"));
    }
    if !stage_dirs.iter().all(absolute) {
        return Err(invalid("stage-dir"));
    }
    if !adhoc_dirs.iter().all(absolute) {
        return Err(invalid("adhoc-dir"));
    }
    for (option, field) in [
        ("--work-root", "work-root"),
        ("--platforms-root", "platforms-root"),
        ("--vertex-ledger", "vertex-ledger"),
        ("--claude-ledger", "claude-ledger"),
        ("--prices", "prices"),
        ("--store", "store"),
    ] {
        if once.get(option).is_some_and(|v| !absolute(v)) {
            return Err(invalid(field));
        }
    }
    let today = s
        .wall()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        / DAY
        * DAY;
    let since = match once.get("--since") {
        Some(d) => {
            day_start(d).ok_or_else(|| invalid("since"))?;
            d.clone()
        }
        None => utc(today.saturating_sub(2 * DAY))[..10].to_owned(),
    };
    let rates = match once.get("--prices") {
        Some(p) => std::fs::read_to_string(p)
            .ok()
            .and_then(|t| load_prices(&t))
            .ok_or_else(|| invalid("prices"))?,
        None => load_prices(PRICES).ok_or_else(|| invalid("prices"))?,
    };
    let default_accounts = accounts.is_empty();
    let accounts = if default_accounts {
        default_accounts_of(s)
    } else {
        accounts.into_iter().map(PathBuf::from).collect()
    };
    let default_work = s.work_root().to_string_lossy().into_owned();
    let default_platforms = s.platforms_root().to_string_lossy().into_owned();
    let adhoc_explicit = !adhoc_dirs.is_empty();
    let env_adhoc = variable(s, "AP_ADHOC_DIR");
    let adhoc_dirs = if adhoc_explicit {
        adhoc_dirs
    } else if let Some(d) = env_adhoc {
        vec![d]
    } else {
        vec![]
    };
    let adhoc_explicit = adhoc_explicit || !adhoc_dirs.is_empty();
    let vertex_ledger = once
        .remove("--vertex-ledger")
        .or_else(|| variable(s, "AP_VERTEX_LEDGER"));
    let claude_ledger = once
        .remove("--claude-ledger")
        .or_else(|| variable(s, "AP_CLAUDE_LEDGER"));
    Ok(Options {
        since,
        accounts,
        default_accounts,
        work_root: once.remove("--work-root").unwrap_or(default_work),
        platforms_root: once.remove("--platforms-root").unwrap_or(default_platforms),
        stage_dirs: if stage_dirs.is_empty() {
            STAGE_DIRS.iter().map(|d| (*d).to_owned()).collect()
        } else {
            stage_dirs
        },
        adhoc_dirs,
        adhoc_explicit,
        vertex_ledger,
        claude_ledger,
        rates,
        store: once.remove("--store"),
    })
}

pub(super) fn variable(s: &impl System, name: &str) -> Option<String> {
    s.environment()
        .into_iter()
        .find(|(k, v)| k == name && !v.is_empty())
        .map(|(_, v)| v)
}

/// Each directory `$HOME/.claude*` that holds a directory `projects`, by name.
pub(super) fn default_accounts_of(s: &impl System) -> Vec<PathBuf> {
    let Some(home) = variable(s, "HOME") else {
        return vec![];
    };
    let mut found: Vec<PathBuf> = std::fs::read_dir(&home)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".claude"))
        .map(|e| e.path())
        .filter(|p| p.join("projects").is_dir())
        .collect();
    found.sort();
    found
}

// The walks (R3).

#[derive(Default)]
struct Walked {
    files: Vec<(PathBuf, String)>,
    skipped: u64,
}
/// Every `*.jsonl` under `dir`, not through a link; unless `include_academy` is set, a directory the Academy's is
/// skipped and counted.
fn walk(dir: &Path, project: bool, account: &str, include_academy: bool, w: &mut Walked) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for e in entries {
        let Ok(kind) = e.file_type() else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        if kind.is_dir() {
            if !include_academy && academy(&name, project) {
                w.skipped += 1;
            } else {
                walk(&e.path(), false, account, include_academy, w);
            }
        } else if kind.is_file() && name.ends_with(".jsonl") {
            w.files.push((e.path(), account.to_owned()));
        }
    }
}
/// The session files of the accounts: `<account>/projects`, then `<account>/homes/<name>/projects` by name.
fn session_files(accounts: &[PathBuf], include_academy: bool) -> Walked {
    let mut w = Walked::default();
    for account in accounts {
        let name = account
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        walk(
            &account.join("projects"),
            true,
            &name,
            include_academy,
            &mut w,
        );
        let mut homes: Vec<_> = std::fs::read_dir(account.join("homes"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|k| k.is_dir()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        homes.sort();
        for h in homes {
            if !include_academy && academy(&h, false) {
                w.skipped += 1;
                continue;
            }
            walk(
                &account.join("homes").join(h).join("projects"),
                true,
                &name,
                include_academy,
                &mut w,
            );
        }
    }
    let mut seen = BTreeSet::new();
    w.files
        .retain(|(p, _)| seen.insert(std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())));
    w.files.sort_by(|a, b| a.0.cmp(&b.0));
    w
}

/// Cap on dead `"running"` records (and object close retries) handled in one pass.
const MAX_DEAD_CLOSES: usize = 50;

struct Stage {
    path: String,
    runtime: String,
    model: String,
    session: String,
    role: String,
    account: String,
    cwd: String,
    start: String,
    end: String,
    state: String,
    turns: u64,
    tokens: [u64; KINDS],
    nullable_tokens: NullableTokens,
    has_tokens: bool,
    from_store: bool,
    run_object_key: Option<String>,
    raw: Option<Value>,
    first_stamp: Option<crate::run::FileStamp>,
}
fn stage_walk(
    dir: &Path,
    depth: usize,
    max: Option<usize>,
    include_academy: bool,
    out: &mut Vec<PathBuf>,
    skipped: &mut u64,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let Ok(kind) = e.file_type() else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        if kind.is_dir() {
            if !include_academy && academy(&name, false) {
                *skipped += 1;
            } else if max.is_none_or(|m| depth < m) {
                stage_walk(&e.path(), depth + 1, max, include_academy, out, skipped);
            }
        } else if kind.is_file() && name.ends_with(".run.json") {
            out.push(e.path());
        }
    }
}
/// The stage records as the read-out's `read_stages` reads them: the work root's `*/**/*.run.json` and each stage
/// directory's `*.run.json` and `*/*.run.json` (marked as read from a stage directory); a file reached both ways is
/// read once.
fn read_stages(
    work_root: &str,
    stage_dirs: &[String],
    include_academy: bool,
    skipped: &mut u64,
) -> Vec<Stage> {
    let mut found: BTreeMap<PathBuf, (PathBuf, bool)> = BTreeMap::new();
    let mut work = vec![];
    stage_walk(
        Path::new(work_root),
        0,
        None,
        include_academy,
        &mut work,
        skipped,
    );
    for f in work {
        // `*/**/*.run.json`: not a file directly in the work root.
        if f.parent() != Some(Path::new(work_root)) {
            found.insert(
                std::fs::canonicalize(&f).unwrap_or_else(|_| f.clone()),
                (f, false),
            );
        }
    }
    for d in stage_dirs {
        let mut files = vec![];
        stage_walk(
            Path::new(d),
            0,
            Some(1),
            include_academy,
            &mut files,
            skipped,
        );
        for f in files {
            found.insert(
                std::fs::canonicalize(&f).unwrap_or_else(|_| f.clone()),
                (f, true),
            );
        }
    }
    let mut records: Vec<(PathBuf, bool)> = found.into_values().collect();
    records.sort();
    let mut stages = vec![];
    for (f, from_store) in records {
        let Ok(meta_l) = std::fs::symlink_metadata(&f) else {
            continue;
        };
        if !meta_l.file_type().is_file() {
            continue;
        }
        let Ok(mut file) = std::fs::File::open(&f) else {
            continue;
        };
        let Ok(meta) = file.metadata() else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let stamp_l = crate::run::FileStamp::from_meta(&meta_l);
        let stamp_open = crate::run::FileStamp::from_meta(&meta);
        let mut bytes = Vec::new();
        if std::io::Read::read_to_end(&mut file, &mut bytes).is_err() {
            continue;
        }
        let stamp_after = file
            .metadata()
            .ok()
            .map(|m| crate::run::FileStamp::from_meta(&m));
        let stable = stamp_l == stamp_open && stamp_after == Some(stamp_open);
        if let Some(stage) = stage_from_bytes(&f, from_store, stamp_open, stable, &bytes) {
            stages.push(stage);
        }
    }
    stages
}
fn stage_from_bytes(
    f: &Path,
    from_store: bool,
    stamp_open: crate::run::FileStamp,
    stable: bool,
    bytes: &[u8],
) -> Option<Stage> {
    let Value::Object(o) = serde_json::from_str::<Value>(&String::from_utf8_lossy(bytes)).ok()?
    else {
        return None;
    };
    let text = |k: &str, default: &str| match o.get(k) {
        Some(Value::String(v)) if !v.is_empty() => v.clone(),
        _ => default.to_owned(),
    };
    let account = o
        .get("account")
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty())
        .and_then(|a| Path::new(a).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();
    let tok_obj = o.get("tokens").and_then(Value::as_object);
    let tok_of = |k: &str| tok_obj.and_then(|t| t.get(k)).and_then(Value::as_u64);
    let (ti, to, tcr, tcc) = (
        tok_of("input"),
        tok_of("output"),
        tok_of("cache_read"),
        tok_of("cache_creation"),
    );
    let has_tokens = ti.is_some() || to.is_some() || tcr.is_some() || tcc.is_some();
    let nullable_tokens: NullableTokens = [ti, to, tcr, tcc];
    let tokens = [
        ti.unwrap_or(0),
        to.unwrap_or(0),
        tcr.unwrap_or(0),
        tcc.unwrap_or(0),
        0,
    ];
    let state = text("state", "");
    let run_object_key = o
        .get("run_object")
        .and_then(|ro| ro.get("key"))
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
        .map(str::to_owned);
    let dead_closed = state == "killed"
        && o.get("cause")
            .and_then(|c| c.get("code"))
            .and_then(Value::as_str)
            .is_some_and(|c| c == "driver_gone" || c == "pc_patch_waiting");
    let raw = if (state == "running" && stable) || (dead_closed && run_object_key.is_some()) {
        Some(Value::Object(o.clone()))
    } else {
        None
    };
    let first_stamp = (state == "running" && stable).then_some(stamp_open);
    Some(Stage {
        path: f.to_string_lossy().into_owned(),
        runtime: text("runtime", RUNTIME),
        model: text("model", "unknown"),
        session: text("session", ""),
        role: text("role", "unknown"),
        account,
        cwd: text("cwd", ""),
        start: text("start", ""),
        end: text("end", ""),
        state,
        turns: o.get("turns").and_then(Value::as_u64).unwrap_or(0),
        tokens,
        nullable_tokens,
        has_tokens,
        from_store,
        run_object_key,
        raw,
        first_stamp,
    })
}

// The session records (R4, R7).

const KINDS: usize = 5; // input, output, cache_read, cache_write_5m, cache_write_1h
/// Per-field nullable token counts (`input`, `output`, `cache_read`, `cache_write`).
/// `None` means unmeasured / omitted by the CLI and MUST be omitted from `record_session`
/// and `extend_session` (never fabricated as `0`).
type NullableTokens = [Option<u64>; 4];
fn merge_opt_max(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}
fn merge_opt_sum(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.saturating_add(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}
fn opt_to_pricing(tok: &[Option<u64>; KINDS]) -> [u64; KINDS] {
    [
        tok[0].unwrap_or(0),
        tok[1].unwrap_or(0),
        tok[2].unwrap_or(0),
        tok[3].unwrap_or(0),
        tok[4].unwrap_or(0),
    ]
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Message {
    ts: String,
    model: Option<String>,
    sessions: BTreeSet<String>,
    tok: [Option<u64>; KINDS],
    cwd: String,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Call {
    name: String,
    counts: Counts,
    ts: String,
    message: Option<String>,
    session: String,
}
/// The refusals of one tool result, by code and field.
type Refusals = BTreeMap<(String, String), u64>;
struct Shown {
    use_id: String,
    ts: String,
    session: String,
    refusals: Refusals,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct CachedShown {
    use_id: String,
    ts: String,
    session: String,
    refusals: Vec<(String, String, u64)>,
}
impl CachedShown {
    fn from_shown(s: Shown) -> Self {
        Self {
            use_id: s.use_id,
            ts: s.ts,
            session: s.session,
            refusals: s
                .refusals
                .into_iter()
                .map(|((c, f), n)| (c, f, n))
                .collect(),
        }
    }
    fn into_shown(self) -> Shown {
        Shown {
            use_id: self.use_id,
            ts: self.ts,
            session: self.session,
            refusals: self
                .refusals
                .into_iter()
                .map(|(c, f, n)| ((c, f), n))
                .collect(),
        }
    }
}
/// Streaming minimal parser for old session JSONL lines (`mtime < since_epoch`): avoids allocating
/// `serde_json::Value` trees for message bodies and tool outputs that old files never use.
#[derive(serde::Deserialize)]
struct OldLine<'a> {
    #[serde(rename = "sessionId", default, borrow)]
    session_id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    cwd: Option<Cow<'a, str>>,
}
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct SessionCache {
    version: u32,
    files: BTreeMap<String, CachedFile>,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct CachedFile {
    mtime_sec: u64,
    mtime_nsec: u32,
    size: u64,
    full: bool,
    #[serde(default)]
    since: String,
    #[serde(default)]
    domain_clis_sha256: String,
    #[serde(default)]
    starts: BTreeMap<String, String>,
    #[serde(default)]
    first_cwds: BTreeMap<String, (String, String)>,
    #[serde(default)]
    accounts: BTreeMap<String, String>,
    #[serde(default)]
    messages: BTreeMap<String, Message>,
    #[serde(default)]
    calls: BTreeMap<String, Call>,
    #[serde(default)]
    shown: BTreeMap<String, CachedShown>,
    #[serde(default)]
    unreadable: u64,
}
#[derive(Default)]
struct Read {
    messages: BTreeMap<String, Message>,
    calls: BTreeMap<String, Call>,
    shown: BTreeMap<String, Shown>,
    start: BTreeMap<String, String>,
    first_cwd: BTreeMap<String, (String, String)>,
    account: BTreeMap<String, String>,
    files: u64,
    cached: u64,
    unreadable: u64,
}
fn opt_num(v: Option<&Value>) -> Option<u64> {
    v.and_then(Value::as_u64)
}
fn text_of(content: &Value) -> String {
    match content {
        Value::String(t) => t.clone(),
        Value::Array(a) => a
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}
impl Read {
    fn line(
        &mut self,
        o: &serde_json::Map<String, Value>,
        account: &str,
        old: bool,
        since: &str,
        domain_clis: &DomainClis,
    ) {
        let sid = o
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let ts = o
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !sid.is_empty() && !ts.is_empty() {
            let start = self
                .start
                .entry(sid.to_owned())
                .or_insert_with(|| ts.to_owned());
            if ts < start.as_str() {
                *start = ts.to_owned();
            }
            if let Some(cwd) = o
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty())
            {
                let first = self.first_cwd.get(sid);
                if first.is_none_or(|(t, c)| (ts, cwd) < (t.as_str(), c.as_str())) {
                    self.first_cwd
                        .insert(sid.to_owned(), (ts.to_owned(), cwd.to_owned()));
                }
            }
        }
        if !sid.is_empty() {
            self.account
                .entry(sid.to_owned())
                .or_insert_with(|| account.to_owned());
        }
        if old || sid.is_empty() {
            return;
        }
        let m = o.get("message").unwrap_or(&Value::Null);
        let day_ok = ts.get(..10).is_some_and(|d| d >= since);
        match o.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                let mid = m["id"].as_str();
                if let (Some(mid), Some(u)) = (mid, m["usage"].as_object()) {
                    let cc = u.get("cache_creation");
                    let (w5, w1) = match cc.and_then(Value::as_object) {
                        Some(obj) => (
                            opt_num(obj.get("ephemeral_5m_input_tokens")),
                            opt_num(obj.get("ephemeral_1h_input_tokens")),
                        ),
                        None => (opt_num(u.get("cache_creation_input_tokens")), None),
                    };
                    let tok = [
                        opt_num(u.get("input_tokens")),
                        opt_num(u.get("output_tokens")),
                        opt_num(u.get("cache_read_input_tokens")),
                        w5,
                        w1,
                    ];
                    let cwd = o.get("cwd").and_then(Value::as_str).unwrap_or_default();
                    match self.messages.get_mut(mid) {
                        None => {
                            self.messages.insert(
                                mid.to_owned(),
                                Message {
                                    ts: ts.to_owned(),
                                    model: m["model"].as_str().map(str::to_owned),
                                    sessions: BTreeSet::from([sid.to_owned()]),
                                    tok,
                                    cwd: cwd.to_owned(),
                                },
                            );
                        }
                        Some(rec) => {
                            for (k, v) in tok.iter().enumerate() {
                                rec.tok[k] = merge_opt_max(rec.tok[k], *v);
                            }
                            rec.sessions.insert(sid.to_owned());
                            if !ts.is_empty() && ts < rec.ts.as_str() {
                                rec.ts = ts.to_owned();
                            }
                        }
                    }
                }
                for b in m["content"].as_array().into_iter().flatten() {
                    let (Some("tool_use"), Some(use_id), Some(name)) =
                        (b["type"].as_str(), b["id"].as_str(), b["name"].as_str())
                    else {
                        continue;
                    };
                    if self.calls.contains_key(use_id) {
                        continue;
                    }
                    let counts = if day_ok {
                        of_tool_with(name, &b["input"], domain_clis)
                    } else {
                        Counts::default()
                    };
                    self.calls.insert(
                        use_id.to_owned(),
                        Call {
                            name: name.to_owned(),
                            counts,
                            ts: ts.to_owned(),
                            message: mid.map(str::to_owned),
                            session: sid.to_owned(),
                        },
                    );
                }
            }
            Some("user") => {
                for b in m["content"].as_array().into_iter().flatten() {
                    let (Some("tool_result"), Some(use_id)) =
                        (b["type"].as_str(), b["tool_use_id"].as_str())
                    else {
                        continue;
                    };
                    if self.shown.contains_key(use_id) || !day_ok {
                        continue;
                    }
                    let found = refusals(&text_of(&b["content"]));
                    self.shown.insert(
                        use_id.to_owned(),
                        Shown {
                            use_id: use_id.to_owned(),
                            ts: ts.to_owned(),
                            session: sid.to_owned(),
                            refusals: found,
                        },
                    );
                }
            }
            _ => {}
        }
    }
    fn note_meta(&mut self, sid: &str, ts: &str, cwd: Option<&str>, account: &str) {
        if !sid.is_empty() && !ts.is_empty() {
            let start = self
                .start
                .entry(sid.to_owned())
                .or_insert_with(|| ts.to_owned());
            if ts < start.as_str() {
                *start = ts.to_owned();
            }
            if let Some(cwd) = cwd.filter(|c| !c.is_empty()) {
                let first = self.first_cwd.get(sid);
                if first.is_none_or(|(t, c)| (ts, cwd) < (t.as_str(), c.as_str())) {
                    self.first_cwd
                        .insert(sid.to_owned(), (ts.to_owned(), cwd.to_owned()));
                }
            }
        }
        if !sid.is_empty() {
            self.account
                .entry(sid.to_owned())
                .or_insert_with(|| account.to_owned());
        }
    }
    fn merge_cached_owned(&mut self, entry: CachedFile, include_full: bool) {
        for (sid, ts) in entry.starts {
            match self.start.entry(sid) {
                Entry::Vacant(v) => {
                    v.insert(ts);
                }
                Entry::Occupied(mut o) => {
                    if ts.as_str() < o.get().as_str() {
                        *o.get_mut() = ts;
                    }
                }
            }
        }
        for (sid, (ts, cwd)) in entry.first_cwds {
            match self.first_cwd.entry(sid) {
                Entry::Vacant(v) => {
                    v.insert((ts, cwd));
                }
                Entry::Occupied(mut o) => {
                    if (ts.as_str(), cwd.as_str()) < (o.get().0.as_str(), o.get().1.as_str()) {
                        *o.get_mut() = (ts, cwd);
                    }
                }
            }
        }
        for (sid, acc) in entry.accounts {
            self.account.entry(sid).or_insert(acc);
        }
        if !include_full {
            return;
        }
        self.unreadable += entry.unreadable;
        for (mid, m) in entry.messages {
            match self.messages.entry(mid) {
                Entry::Vacant(v) => {
                    v.insert(m);
                }
                Entry::Occupied(mut o) => {
                    let rec = o.get_mut();
                    for (k, v) in m.tok.iter().enumerate() {
                        rec.tok[k] = merge_opt_max(rec.tok[k], *v);
                    }
                    rec.sessions.extend(m.sessions);
                    if !m.ts.is_empty() && m.ts.as_str() < rec.ts.as_str() {
                        rec.ts = m.ts;
                    }
                }
            }
        }
        for (use_id, call) in entry.calls {
            self.calls.entry(use_id).or_insert(call);
        }
        for (use_id, sh) in entry.shown {
            self.shown.entry(use_id).or_insert_with(|| sh.into_shown());
        }
    }
    fn into_cached(
        self,
        mtime_sec: u64,
        mtime_nsec: u32,
        size: u64,
        full: bool,
        since: &str,
        domain_clis_sha256: &str,
    ) -> CachedFile {
        CachedFile {
            mtime_sec,
            mtime_nsec,
            size,
            full,
            since: if full {
                since.to_owned()
            } else {
                String::new()
            },
            domain_clis_sha256: domain_clis_sha256.to_owned(),
            starts: self.start,
            first_cwds: self.first_cwd,
            accounts: self.account,
            messages: if full { self.messages } else { BTreeMap::new() },
            calls: if full { self.calls } else { BTreeMap::new() },
            shown: if full {
                self.shown
                    .into_iter()
                    .map(|(k, v)| (k, CachedShown::from_shown(v)))
                    .collect()
            } else {
                BTreeMap::new()
            },
            unreadable: if full { self.unreadable } else { 0 },
        }
    }
}
fn cache_path(s: &impl System, o: &Options) -> Option<PathBuf> {
    for (k, v) in s.environment() {
        if k == "AP_SESSIONS_CACHE" {
            return (!v.is_empty() && v.starts_with('/')).then(|| PathBuf::from(v));
        }
    }
    let default_work = s.work_root();
    let default_work = default_work.to_string_lossy();
    let live_host = o.store.is_none()
        && o.default_accounts
        && o.work_root.trim_end_matches('/') == default_work.trim_end_matches('/');
    live_host.then(|| PathBuf::from(DEFAULT_CACHE))
}
fn load_cache(path: Option<&Path>) -> SessionCache {
    let Some(path) = path else {
        return SessionCache::default();
    };
    let Ok(file) = std::fs::File::open(path) else {
        return SessionCache::default();
    };
    let reader = std::io::BufReader::with_capacity(64 * 1024, file);
    match serde_json::from_reader::<_, SessionCache>(reader) {
        Ok(c) if c.version == CACHE_VERSION => c,
        _ => SessionCache::default(),
    }
}
fn save_cache(path: &Path, cache: &SessionCache) {
    let Some(parent) = path.parent() else {
        return;
    };
    let mut dir = std::fs::DirBuilder::new();
    dir.recursive(true).mode(0o700);
    if dir.create(parent).is_err() {
        return;
    }
    let tmp = parent.join(format!(".sessions-cache.{}.tmp", std::process::id()));
    let wrote = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|f| {
            let mut w = std::io::BufWriter::with_capacity(64 * 1024, f);
            serde_json::to_writer(&mut w, cache).map_err(std::io::Error::other)?;
            w.flush()
        });
    if wrote.is_ok() {
        let _ = std::fs::rename(&tmp, path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}
fn read_jsonl_lines(file: std::fs::File, mut on_line: impl FnMut(&str)) -> std::io::Result<()> {
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => return Ok(()),
            Err(e) => return Err(e),
            Ok(_) => {
                if buf.last() == Some(&b'\n') {
                    buf.pop();
                }
                if buf.last() == Some(&b'\r') {
                    buf.pop();
                }
                let line = String::from_utf8_lossy(&buf);
                on_line(&line);
            }
        }
    }
}
fn read_sessions(
    files: &[(PathBuf, String)],
    since_epoch: u64,
    since: &str,
    cache_file: Option<&Path>,
    domain_clis: &DomainClis,
    domain_clis_sha256: &str,
) -> Read {
    let mut r = Read::default();
    let mut prev = load_cache(cache_file);
    let prev_len = prev.files.len();
    let mut next = SessionCache {
        version: CACHE_VERSION,
        files: BTreeMap::new(),
    };
    let mut dirty = false;
    for (f, account) in files {
        let Ok(meta) = std::fs::metadata(f) else {
            continue;
        };
        let dur = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .unwrap_or_default();
        let (mtime_sec, mtime_nsec, size) = (dur.as_secs(), dur.subsec_nanos(), meta.len());
        let old = mtime_sec < since_epoch;
        let key = f.to_string_lossy().into_owned();
        if let Some(hit) = prev.files.remove(&key)
            && hit.mtime_sec == mtime_sec
            && hit.mtime_nsec == mtime_nsec
            && hit.size == size
            && hit.domain_clis_sha256 == domain_clis_sha256
            && (old || (hit.full && hit.since == since))
        {
            r.files += 1;
            r.cached += 1;
            if cache_file.is_some() {
                next.files.insert(key, hit);
            } else {
                r.merge_cached_owned(hit, !old);
            }
            continue;
        }
        let Ok(file) = std::fs::File::open(f) else {
            continue;
        };
        let mut one = Read::default();
        let read_result = if old {
            read_jsonl_lines(file, |raw| {
                if let Ok(line) = serde_json::from_str::<OldLine<'_>>(raw) {
                    one.note_meta(
                        line.session_id.as_deref().unwrap_or_default(),
                        line.timestamp.as_deref().unwrap_or_default(),
                        line.cwd.as_deref(),
                        account,
                    );
                }
            })
        } else {
            read_jsonl_lines(file, |raw| match serde_json::from_str::<Value>(raw) {
                Ok(Value::Object(o)) => one.line(&o, account, false, since, domain_clis),
                _ => one.unreadable += 1,
            })
        };
        if read_result.is_err() {
            continue;
        }
        let entry = one.into_cached(mtime_sec, mtime_nsec, size, !old, since, domain_clis_sha256);
        r.files += 1;
        if cache_file.is_some() {
            next.files.insert(key, entry);
            dirty = true;
        } else {
            r.merge_cached_owned(entry, !old);
        }
    }
    drop(prev);
    if let Some(path) = cache_file {
        if dirty || next.files.len() != prev_len {
            save_cache(path, &next);
        }
        // Drain `next` in `files` order so first-wins merges match uncached traversal without holding both.
        for (f, _) in files {
            let key = f.to_string_lossy();
            if let Some(entry) = next.files.remove(key.as_ref()) {
                let include_full = entry.mtime_sec >= since_epoch;
                r.merge_cached_owned(entry, include_full);
            }
        }
    }
    r
}

// The runs (R5, R6).

/// A run of the pass: one stage record of a session, or a session without one.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Record(String),
    Session(String),
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Day {
    messages: u64,
    usd_micros: i64,
    refusals: u64,
    counts: Counts,
}
#[derive(Default)]
struct Run {
    runtime: String,
    session: String,
    role: String,
    cwd: String,
    account: String,
    stage_read: bool,
    messages: Vec<(String, [Option<u64>; KINDS])>,
    models: BTreeMap<String, u64>,
    days: BTreeMap<String, Day>,
    started_at: Option<String>,
    ended_at: Option<String>,
    /// The intent whose `lead_session` this run's session is, for an `agy` Lead's run (R3).
    lead_of: Option<String>,
    /// Explicit reasoning effort (`low`, `medium`, `high`) from sidecar/metadata.
    effort: Option<String>,
    /// Correlation trace id (`work@54`).
    trace_id: Option<String>,
    /// Authoritative settled USD in micros (`work@54`, from batch ledgers).
    settled_usd_micros: Option<i64>,
    /// Explicit duration in whole seconds when provided by sidecar/ledger.
    duration_seconds: Option<i64>,
    /// Explicit end state (`ok`, `failed`, `partial`) when provided by sidecar/ledger.
    end_state: Option<String>,
    /// When true, request id uses `measure-batch-<sha256[:32]>`.
    is_batch: bool,
    /// Explicit per-field nullable token counts when tracked (sidecars, stages, batch ledgers).
    nullable_tokens: Option<NullableTokens>,
    /// True when the run carries at least one measured token field (or native transcript messages).
    has_tokens: bool,
    /// True when the run originated from an authoritative native CLI transcript (Claude/AGY).
    is_native: bool,
    /// Legacy `Key::Record(path)` sidecar path for pre-upgrade deduplication.
    legacy_record: Option<String>,
}

fn under(path: &str, root: &str) -> bool {
    let root = root.trim_end_matches('/');
    path == root || path.starts_with(&format!("{root}/"))
}
/// The read-out's `route_of` (R5): lesson, a record of a stage directory, the two roots, a temporary directory.
fn route_of(cwd: &str, o: &Options, stage: Option<&Stage>) -> &'static str {
    let lesson = format!("{}/edu-lessons", o.work_root.trim_end_matches('/'));
    if under(cwd, &lesson) {
        return "lesson";
    }
    if stage.is_some_and(|s| s.from_store)
        || under(cwd, &o.work_root)
        || under(cwd, &o.platforms_root)
    {
        return "engineering";
    }
    if stage.is_none() && TEMP_ROOTS.iter().any(|t| under(cwd, t)) {
        "temporary"
    } else {
        "other"
    }
}
/// The read-out's `role_without_stage` with no `--lead-cwd`.
fn role_without_stage(cwd: &str, o: &Options) -> &'static str {
    let work = format!("{}/", o.work_root.trim_end_matches('/'));
    let platforms = format!("{}/", o.platforms_root.trim_end_matches('/'));
    let lesson = format!("{}/edu-lessons/", o.work_root.trim_end_matches('/'));
    let here = format!("{cwd}/");
    let in_worktree = here.starts_with(&work) && here[work.len() - 1..].contains("/wt/");
    if in_worktree || here.starts_with(&platforms) {
        return "worker, no record";
    }
    if here.starts_with(&work) && here != work && !here.starts_with(&lesson) {
        "lead"
    } else {
        "interactive"
    }
}

/// USD at list price in millionths (the read-out's `cost`): the `+long` rate past `long_over_tokens`,
/// `None` without a price so callers can report unpriced model names instead of hiding them as 0.
/// The lookup is by exact name: a short Claude name (`opus`, `sonnet`, `haiku`) is priced by its alias rows in `evals/prices.tsv`.
fn micros_priced(model: Option<&str>, tok: &[u64; KINDS], rates: &Rates) -> Option<i64> {
    let mut r = model.and_then(|m| rates.get(m))?;
    let prompt = tok[0] + tok[2] + tok[3] + tok[4];
    if r.get("long_over_tokens")
        .is_some_and(|over| prompt as f64 > *over)
        && let Some(long) = model.and_then(|m| rates.get(&format!("{m}+long")))
    {
        r = long;
    }
    let kinds = [
        "input",
        "output",
        "cache_read",
        "cache_write_5m",
        "cache_write_1h",
    ];
    let sum: f64 = kinds
        .iter()
        .zip(tok)
        .map(|(k, n)| *n as f64 * r.get(*k).copied().unwrap_or(0.0))
        .sum();
    Some(sum.round() as i64)
}

/// Extracts reasoning effort from an explicit sidecar field or a model suffix (`-low|-medium|-high`).
fn effort_of(explicit: Option<&str>, model: &str) -> Option<String> {
    if let Some(e) = explicit.filter(|e| !e.is_empty()) {
        return Some(cut(e, 20));
    }
    for suffix in ["low", "medium", "high"] {
        if model
            .strip_suffix(suffix)
            .is_some_and(|base| base.ends_with('-'))
        {
            return Some(suffix.to_owned());
        }
    }
    None
}

/// Strips `-low|-medium|-high` suffix if present, returning the base model name.
fn base_model_of(model: &str) -> Option<&str> {
    for suffix in ["-low", "-medium", "-high"] {
        if let Some(base) = model.strip_suffix(suffix)
            && !base.is_empty()
        {
            return Some(base);
        }
    }
    None
}

/// Prices a model call in micro-USD; when the model has no row in `rates` (or has zero rate for
/// every non-zero token kind in `tok`) and tokens are non-zero, increments `unpriced[model]`, emits
/// a base-model fallback warning if a matching base model exists, and returns 0.
/// A tiny-token call on a validly priced model that merely rounds to 0 micro-USD is NOT flagged.
fn price_or_track(
    model: Option<&str>,
    tok: &[u64; KINDS],
    rates: &Rates,
    unpriced: &mut BTreeMap<String, u64>,
) -> i64 {
    let has_tokens = tok.iter().any(|&n| n > 0);
    match micros_priced(model, tok, rates) {
        Some(usd) => {
            if has_tokens
                && usd == 0
                && let Some(m) = model
                && let Some(base_row) = rates.get(m)
            {
                let prompt = tok[0] + tok[2] + tok[3] + tok[4];
                let r = if base_row
                    .get("long_over_tokens")
                    .is_some_and(|over| prompt as f64 > *over)
                {
                    rates.get(&format!("{m}+long")).unwrap_or(base_row)
                } else {
                    base_row
                };
                let kinds = [
                    "input",
                    "output",
                    "cache_read",
                    "cache_write_5m",
                    "cache_write_1h",
                ];
                let any_positive_rate = kinds
                    .iter()
                    .zip(tok)
                    .any(|(k, &n)| n > 0 && r.get(*k).copied().unwrap_or(0.0) > 0.0);
                if !any_positive_rate {
                    let name = if m.is_empty() { "unknown" } else { m };
                    *unpriced.entry(name.to_owned()).or_default() += 1;
                }
            }
            usd
        }
        None => {
            if has_tokens {
                let name = model.filter(|m| !m.is_empty()).unwrap_or("unknown");
                let count = unpriced.entry(name.to_owned()).or_default();
                if *count == 0
                    && let Some(base) = base_model_of(name)
                    && rates.contains_key(base)
                {
                    let _ = writeln!(
                        std::io::stderr(),
                        "measure: unpriced_exact_model: {name} (base {base} exists in prices.tsv)"
                    );
                }
                *count += 1;
            }
            0
        }
    }
}

struct Pass<'a> {
    o: &'a Options,
    include_academy: bool,
    read: Read,
    stages: Vec<Stage>,
    by_session: BTreeMap<String, Vec<usize>>,
    owner: BTreeMap<String, String>,
    runs: BTreeMap<Key, Run>,
    skipped_route: BTreeSet<Key>,
    unpriced_models: BTreeMap<String, u64>,
}
impl Pass<'_> {
    fn cwd(&self, session: &str, fallback: &str) -> String {
        self.read
            .first_cwd
            .get(session)
            .map_or_else(|| fallback.to_owned(), |(_, c)| c.clone())
    }
    /// The key of the run of a line of `session` at `ts` when its route is recorded (`engineering`,
    /// or `lesson` with `AP_MEASURE_INCLUDE_ACADEMY=1`, R5), its run made when absent; a run of
    /// another route is noted in `skipped_route` and has none.
    fn key_of(&mut self, session: &str, ts: &str, fallback_cwd: &str) -> Option<Key> {
        let cwd = self.cwd(session, fallback_cwd);
        let stage = self.by_session.get(session).map(|ss| {
            let at = ss.partition_point(|i| self.stages[*i].start.as_str() <= ts);
            ss[at.saturating_sub(1)]
        });
        let (key, mut role, route) = match stage {
            Some(i) => {
                let st = &self.stages[i];
                (
                    Key::Record(st.path.clone()),
                    st.role.clone(),
                    route_of(&cwd, self.o, Some(st)),
                )
            }
            None => (
                Key::Session(session.to_owned()),
                role_without_stage(&cwd, self.o).to_owned(),
                route_of(&cwd, self.o, None),
            ),
        };
        let accepted = route == "engineering" || (self.include_academy && route == "lesson");
        if !accepted {
            self.skipped_route.insert(key);
            return None;
        }
        if route == "lesson" {
            role = "lesson".to_owned();
        }
        let account = self.read.account.get(session).cloned().unwrap_or_default();
        self.runs.entry(key.clone()).or_insert_with(|| Run {
            runtime: RUNTIME.to_owned(),
            session: session.to_owned(),
            role,
            cwd,
            account,
            stage_read: stage.is_some(),
            is_native: true,
            ..Run::default()
        });
        Some(key)
    }
    fn run_of(&mut self, session: &str, ts: &str, fallback_cwd: &str) -> Option<&mut Run> {
        let key = self.key_of(session, ts, fallback_cwd)?;
        self.runs.get_mut(&key)
    }
    fn day(&mut self, session: &str, ts: &str) -> Option<&mut Day> {
        let day = ts.get(..10)?.to_owned();
        if day.as_str() < self.o.since.as_str() {
            return None;
        }
        Some(self.run_of(session, ts, "")?.days.entry(day).or_default())
    }
}

/// Whether a stage record still in state `running` has reached the `MAX_TIMEOUT` wait bound
/// (`now >= start + MAX_TIMEOUT`) so an orphaned stage's spend still reaches cost (`specs/ap/measure.md` R5, R6).
fn running_past_bound(st: &Stage, now: u64) -> bool {
    st.state == "running"
        && parse_rfc3339(&st.start)
            .and_then(|start| start.checked_add(MAX_TIMEOUT))
            .is_some_and(|bound| now >= bound)
}

/// Assigns messages, calls and refusals to their runs, plus direct `.run.json` stage summaries for
/// `agy`, `codex`, and any `claude` stage run without a local JSONL transcript (completed, or
/// running at/past `MAX_TIMEOUT`).
fn assemble(
    o: &Options,
    include_academy: bool,
    read: Read,
    stages: Vec<Stage>,
    now: u64,
) -> Pass<'_> {
    let mut by_session: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut order: Vec<usize> = (0..stages.len()).collect();
    order.sort_by(|a, b| stages[*a].start.cmp(&stages[*b].start));
    for i in order {
        if stages[i].runtime == RUNTIME && !stages[i].session.is_empty() {
            by_session
                .entry(stages[i].session.clone())
                .or_default()
                .push(i);
        }
    }
    let mut owner = BTreeMap::new();
    for (mid, m) in &read.messages {
        let start = |s: &String| {
            (
                read.start.get(s).cloned().unwrap_or_else(|| "~".into()),
                s.clone(),
            )
        };
        if let Some(first) = m.sessions.iter().min_by_key(|s| start(s)) {
            owner.insert(mid.clone(), first.clone());
        }
    }
    let mut p = Pass {
        o,
        include_academy,
        read,
        stages,
        by_session,
        owner,
        runs: BTreeMap::new(),
        skipped_route: BTreeSet::new(),
        unpriced_models: BTreeMap::new(),
    };
    let mids: Vec<String> = p
        .read
        .messages
        .iter()
        .filter(|(_, m)| m.ts.get(..10).is_some_and(|d| d >= o.since.as_str()))
        .map(|(mid, _)| mid.clone())
        .collect();
    for mid in mids {
        let Some(session) = p.owner.get(&mid).cloned() else {
            continue;
        };
        let Some(m) = p.read.messages.get(&mid) else {
            continue;
        };
        let (ts, model, tok, cwd) = (m.ts.clone(), m.model.clone(), m.tok, m.cwd.clone());
        let Some(key) = p.key_of(&session, &ts, &cwd) else {
            continue;
        };
        let tok_pricing = opt_to_pricing(&tok);
        let usd = price_or_track(
            model.as_deref(),
            &tok_pricing,
            &o.rates,
            &mut p.unpriced_models,
        );
        let Some(run) = p.runs.get_mut(&key) else {
            continue;
        };
        run.messages.push((ts.clone(), tok));
        if tok.iter().any(Option::is_some) {
            run.has_tokens = true;
        }
        run.is_native = true;
        *run.models
            .entry(model.unwrap_or_else(|| "unknown".into()))
            .or_default() += 1;
        let d = run.days.entry(ts[..10].to_owned()).or_default();
        d.messages += 1;
        d.usd_micros += usd;
    }
    let calls: Vec<(String, String, Counts)> = p
        .read
        .calls
        .values()
        .filter(|c| c.counts != Counts::default())
        .map(|c| {
            let session = c
                .message
                .as_ref()
                .and_then(|m| p.owner.get(m))
                .unwrap_or(&c.session);
            (session.clone(), c.ts.clone(), c.counts)
        })
        .collect();
    for (session, ts, counts) in calls {
        if let Some(d) = p.day(&session, &ts) {
            d.counts.add(counts);
        }
    }
    // Refusals: per run, second, code and field, the larger of a call's count and its carrier's.
    let mut shown: BTreeMap<(Key, String, String, String), [u64; 2]> = BTreeMap::new();
    let blocks: Vec<(String, String, bool, Refusals)> = p
        .read
        .shown
        .values()
        .filter(|b| !b.refusals.is_empty())
        .map(|b| {
            let call = p.read.calls.get(&b.use_id);
            let session = call
                .and_then(|c| c.message.as_ref())
                .and_then(|m| p.owner.get(m))
                .or(call.map(|c| &c.session))
                .unwrap_or(&b.session);
            let carrier = call.is_some_and(|c| c.name == "REPL" || c.name == "Poll");
            (session.clone(), b.ts.clone(), carrier, b.refusals.clone())
        })
        .collect();
    for (session, ts, carrier, found) in blocks {
        let second = ts.get(..19).unwrap_or(&ts).to_owned();
        if ts.get(..10).is_none_or(|d| d < o.since.as_str()) {
            continue;
        }
        let Some(key) = p.key_of(&session, &ts, "") else {
            continue;
        };
        for ((code, field), n) in found {
            shown
                .entry((key.clone(), second.clone(), code, field))
                .or_default()[usize::from(carrier)] += n;
        }
    }
    for ((key, second, _, _), [direct, carried]) in shown {
        if let Some(run) = p.runs.get_mut(&key) {
            run.days
                .entry(second[..10].to_owned())
                .or_default()
                .refusals += direct.max(carried);
        }
    }
    // Direct `.run.json` measurement for `agy`, `codex`, and any `claude` stage run without a
    // local JSONL transcript: completed records, or running records at/past `MAX_TIMEOUT` (R3, R5, R6).
    for st in &p.stages {
        if !RUNTIMES.contains(&st.runtime.as_str())
            || (st.state == "running" && !running_past_bound(st, now))
        {
            continue;
        }
        let key = Key::Record(st.path.clone());
        if p.runs.get(&key).is_some_and(|r| !r.messages.is_empty()) {
            continue;
        }
        let route = route_of(&st.cwd, o, Some(st));
        let accepted = route == "engineering" || (include_academy && route == "lesson");
        if !accepted {
            p.skipped_route.insert(key);
            continue;
        }
        let role = if route == "lesson" {
            "lesson".to_owned()
        } else {
            st.role.clone()
        };
        let ts = if st.end.len() >= 10 {
            st.end.as_str()
        } else if st.start.len() >= 10 {
            st.start.as_str()
        } else {
            continue;
        };
        let Some(day) = ts.get(..10) else {
            continue;
        };
        if day < o.since.as_str() {
            continue;
        }
        let usd = price_or_track(
            Some(&st.model),
            &st.tokens,
            &o.rates,
            &mut p.unpriced_models,
        );
        let msgs = if st.turns > 0 {
            st.turns
        } else if st.has_tokens || usd > 0 {
            1
        } else {
            0
        };
        let started = if st.start.len() >= 19 {
            second(&st.start)
        } else {
            second(ts)
        };
        let mut ended = if st.end.len() >= 19 {
            second(&st.end)
        } else {
            started.clone()
        };
        if ended < started {
            ended = started.clone();
        }
        let session = if !st.session.is_empty() {
            st.session.clone()
        } else {
            format!("stage-{}", &hex32(&st.runtime, "", &st.path)[..16])
        };
        let run = p.runs.entry(key).or_insert_with(|| Run {
            runtime: st.runtime.clone(),
            session: session.clone(),
            role: role.clone(),
            cwd: st.cwd.clone(),
            account: st.account.clone(),
            stage_read: true,
            ..Run::default()
        });
        run.runtime = st.runtime.clone();
        run.session = session;
        run.role = role;
        if run.cwd.is_empty() {
            run.cwd = st.cwd.clone();
        }
        if run.account.is_empty() {
            run.account = st.account.clone();
        }
        run.stage_read = true;
        run.started_at = Some(started.clone());
        run.ended_at = Some(ended);
        run.is_native = false;
        run.has_tokens = st.has_tokens;
        run.nullable_tokens = Some(st.nullable_tokens);
        if st.has_tokens || msgs > 0 {
            let nt = st.nullable_tokens;
            run.messages
                .push((started, [nt[0], nt[1], nt[2], nt[3], None]));
            *run.models.entry(st.model.clone()).or_default() += msgs.max(1);
        }
        let d = run.days.entry(day.to_owned()).or_default();
        d.messages += msgs;
        d.usd_micros += usd;
    }
    p
}

/// The door's record (R7): per run record and day, the `fn` lines that answered exit 0.
fn door_lines(s: &impl System, since: &str) -> BTreeMap<String, BTreeMap<String, u64>> {
    let path = variable(s, "AP_DOOR_LOG").unwrap_or_else(|| DOOR_LOG.into());
    let mut out: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    let Ok(bytes) = std::fs::read(path) else {
        return out;
    };
    for raw in String::from_utf8_lossy(&bytes).lines() {
        let Ok(v) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        let (Some(run), Some(day)) = (
            v["run"].as_str(),
            v["at"].as_str().and_then(|a| a.get(..10)),
        ) else {
            continue;
        };
        if v["verb"] == "fn" && v["exit"] == 0 && day >= since {
            *out.entry(run.to_owned())
                .or_default()
                .entry(day.to_owned())
                .or_default() += 1;
        }
    }
    out
}

fn hex32(runtime: &str, session: &str, record: &str) -> String {
    let d = Sha256::digest(format!("{runtime}:{session}:{record}").as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect::<String>()[..32].to_owned()
}
fn hex16(p: &Value) -> String {
    let d = Sha256::digest(p.to_string().as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect::<String>()[..16].to_owned()
}
/// A `file_path` of the schema: `/` and 1 to 399 printable ASCII characters without a space.
fn file_path(p: &str) -> bool {
    p.len() <= 400
        && p.len() >= 2
        && p.starts_with('/')
        && p.bytes().all(|b| (b'!'..=b'~').contains(&b))
}
pub(super) fn cut(t: &str, max: usize) -> String {
    let mut end = t.len().min(max);
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    t[..end].to_owned()
}
fn second(ts: &str) -> String {
    format!("{}Z", ts.get(..19).unwrap_or(ts))
}
fn day_value(day: &str, d: &Day) -> Value {
    json!({"day": day, "messages": d.messages, "usd_micros": d.usd_micros, "refusals": d.refusals,
        "file_reads": d.counts.file_reads, "file_writes": d.counts.file_writes,
        "store_reads": d.counts.store_reads, "store_writes": d.counts.store_writes})
}
/// The intent of a run the pass makes (R5): the intent whose `directory` is the cwd or its longest parent, else the
/// intent whose `lead_session` is the session.
pub(crate) fn intent_of(intents: &[store::Found], cwd: &str, session: &str) -> Option<String> {
    let by_dir = intents
        .iter()
        .filter_map(|(k, f)| Some((k, f["directory"].as_str()?)))
        .filter(|(_, d)| !d.is_empty() && under(cwd, d))
        .max_by_key(|(k, d)| {
            (
                d.trim_end_matches('/').len(),
                std::cmp::Reverse((*k).clone()),
            )
        });
    if let Some((k, _)) = by_dir {
        return Some(k.clone());
    }
    if session.is_empty() {
        return None;
    }
    intents
        .iter()
        .find(|(_, f)| f["lead_session"] == session)
        .map(|(k, _)| k.clone())
}

#[derive(Default)]
struct Tally {
    recorded: u64,
    extended: u64,
    measured: u64,
    failed: BTreeMap<String, u64>,
}

/// Reads the policy once through the existing policy reader: `measure.domain_clis` and the account directories
/// of the `agy` routes (R3). On an unreadable policy file or a malformed `measure.domain_clis`, logs one line to
/// stderr and returns empty rules with the digest of the empty string so the pass continues (the `agy` accounts
/// of a readable policy are kept).
fn load_policy(s: &impl System) -> (DomainClis, String, Vec<PathBuf>) {
    let empty_digest = || crate::host::digest(b"");
    let root = match crate::policy::policy(s) {
        Ok(Some(v)) => v,
        Ok(None) => return (DomainClis::new(), empty_digest(), vec![]),
        Err(f) => {
            let detail = f.detail.as_str().unwrap_or(f.code);
            let _ = writeln!(std::io::stderr(), "measure: policy_invalid: {detail}");
            return (DomainClis::new(), empty_digest(), vec![]);
        }
    };
    let agy = agy_accounts(&root);
    match policy_domain_clis(&root) {
        Ok(clis) => {
            let digest = match root.get("measure").and_then(|m| m.get("domain_clis")) {
                Some(v) => crate::host::digest(v.to_string().as_bytes()),
                None => empty_digest(),
            };
            (clis, digest, agy)
        }
        Err(f) => {
            let detail = f.detail.as_str().unwrap_or(f.code);
            let _ = writeln!(std::io::stderr(), "measure: policy_invalid: {detail}");
            (DomainClis::new(), empty_digest(), agy)
        }
    }
}

// The transcripts of an `agy` Lead (R3).

/// The account directories of the policy's `agy` routes (`agy` and `agy/<name>` under `accounts`), absolute ones
/// only, each once, by path.
fn agy_accounts(root: &Value) -> Vec<PathBuf> {
    let routes = root.get("accounts").and_then(Value::as_object);
    let mut found = BTreeSet::new();
    for (route, paths) in routes.into_iter().flatten() {
        if route != RUNTIME_AGY && !route.starts_with("agy/") {
            continue;
        }
        for p in paths
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if p.starts_with('/') {
                found.insert(PathBuf::from(p));
            }
        }
    }
    found.into_iter().collect()
}
const RUNTIME_AGY: &str = "agy";
/// The role of a run of an `agy` Lead's conversation (R3): the stored `run.role`, not an apply's claim.
const LEAD: &str = "lead";
/// The role of a run discovered via `invoke_subagent` in an `agy` Lead's transcript.
const SUBAGENT: &str = "subagent";
/// The marker emitted in `GENERIC` tool-response lines when `invoke_subagent` creates a subagent.
const SUBAGENT_MARKER: &str = "Created the following subagent:";
/// The transcript of conversation `<id>` under an `agy` account directory.
fn agy_transcript(account: &Path, conversation: &str) -> PathBuf {
    account
        .join(".gemini/antigravity-cli/brain")
        .join(conversation)
        .join(".system_generated/logs/transcript_full.jsonl")
}
/// Whether a `lead_session` can name a conversation directory: one path component of at most 200 bytes.
fn conversation_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && id != "."
        && id != ".."
        && !id.contains('/')
        && !id.contains('\0')
}
/// The members of a transcript line the pass keeps; serde skips every other member.
/// `content` is inspected only to extract validated `invoke_subagent` conversation ids and never stored.
#[derive(serde::Deserialize)]
struct AgyLine {
    #[serde(default, rename = "type")]
    kind: Option<Value>,
    #[serde(default)]
    content: Option<Value>,
    #[serde(default)]
    exit_code: Option<Value>,
    #[serde(default)]
    model: Option<Value>,
    #[serde(default)]
    created_at: Option<Value>,
    #[serde(default)]
    input_tokens: Option<Value>,
    #[serde(default)]
    cache_read_tokens: Option<Value>,
    #[serde(default)]
    output_tokens: Option<Value>,
    #[serde(default)]
    tool_calls: Option<Vec<Value>>,
}
/// A token count of a transcript line: a whole number or its decimal text; an absent/null member is None.
fn agy_count_opt(v: Option<&Value>) -> Result<Option<u64>, ()> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_u64().map(Some).ok_or(()),
        Some(Value::String(t)) => t.parse::<u64>().map(Some).map_err(|_| ()),
        Some(_) => Err(()),
    }
}
/// One model call of a transcript line (a line with `input_tokens`): its time (UTC, to the second), model and
/// per-field nullable tokens. `Err` for a line that is not such a call as it should be.
/// A call: its time, its model and its nullable tokens.
type AgyCall = (String, String, [Option<u64>; KINDS]);
fn agy_call_from_line(line: &AgyLine) -> Result<Option<AgyCall>, ()> {
    if line.input_tokens.is_none() {
        return Ok(None);
    }
    let input = agy_count_opt(line.input_tokens.as_ref())?.ok_or(())?;
    let read = agy_count_opt(line.cache_read_tokens.as_ref())?;
    let output = agy_count_opt(line.output_tokens.as_ref())?;
    let at = (line.created_at.as_ref())
        .and_then(Value::as_str)
        .and_then(parse_rfc3339)
        .ok_or(())?;
    let model = (line.model.as_ref())
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .unwrap_or("unknown")
        .to_owned();
    Ok(Some((
        utc(at),
        model,
        [Some(input), output, read, None, None],
    )))
}
/// Subagent `conversationId` values returned by `invoke_subagent` in a `GENERIC` tool-response line.
/// Lines with `exit_code` are shell command outputs and are ignored to prevent false positives.
fn agy_subagents_from_line(line: &AgyLine) -> Vec<String> {
    if line.kind.as_ref().and_then(Value::as_str) != Some("GENERIC") || line.exit_code.is_some() {
        return vec![];
    }
    let Some(text) = line.content.as_ref().and_then(Value::as_str) else {
        return vec![];
    };
    let mut out = vec![];
    for (idx, _) in text.match_indices(SUBAGENT_MARKER) {
        let after = text[idx + SUBAGENT_MARKER.len()..].trim_start();
        if !after.starts_with('{') {
            continue;
        }
        if let Some(Ok(Value::Object(obj))) = serde_json::Deserializer::from_str(after)
            .into_iter::<Value>()
            .next()
            && let Some(cid) = obj.get("conversationId").and_then(Value::as_str)
            && conversation_id(cid)
        {
            out.push(cid.to_owned());
        }
    }
    out
}
#[derive(Default)]
struct AgyConvData {
    account: String,
    calls: Vec<AgyCall>,
    days: BTreeMap<String, (Counts, u64)>,
}
#[derive(Default)]
struct AgyRead {
    /// By Lead conversation: the account directory's last component, calls, and per-day tool/refusal counts.
    conversations: BTreeMap<String, AgyConvData>,
    /// By discovered subagent conversation: parent Lead's intent, if any, and its `AgyConvData`.
    subagents: BTreeMap<String, (Option<String>, AgyConvData)>,
    /// By adhoc AGY native session id: role from sidecar and its `AgyConvData`.
    adhoc: BTreeMap<String, (String, AgyConvData)>,
    read: u64,
    missing: u64,
    unreadable: u64,
    unreadable_lines: u64,
}
/// Reads one `agy` conversation transcript from the first account (by path) that holds it when modified
/// at or after `since_epoch`. Returns `(data, discovered_subagent_ids)` when read.
fn read_agy_transcript(
    accounts: &[PathBuf],
    conversation: &str,
    since_epoch: u64,
    since: &str,
    domain_clis: &DomainClis,
    count_missing: bool,
    r: &mut AgyRead,
) -> Option<(AgyConvData, Vec<String>)> {
    for account in accounts {
        let path = agy_transcript(account, conversation);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let mtime = (meta.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        if mtime < since_epoch {
            return None;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            r.unreadable += 1;
            return None;
        };
        r.read += 1;
        let (mut calls, mut subs, mut bad) = (vec![], vec![], 0);
        let mut days: BTreeMap<String, (Counts, u64)> = BTreeMap::new();
        for raw in String::from_utf8_lossy(&bytes).lines() {
            if raw.trim().is_empty() {
                continue;
            }
            let Ok(line) = serde_json::from_str::<AgyLine>(raw) else {
                bad += 1;
                continue;
            };
            let day = line
                .created_at
                .as_ref()
                .and_then(Value::as_str)
                .and_then(parse_rfc3339)
                .map(|t| utc(t)[..10].to_owned());
            match agy_call_from_line(&line) {
                Ok(Some(call)) => calls.push(call),
                Ok(None) => {}
                Err(()) => bad += 1,
            }
            if let Some(ref d) = day
                && d.as_str() >= since
            {
                if let Some(tool_calls) = line.tool_calls.as_ref() {
                    let entry = days.entry(d.clone()).or_default();
                    for tc in tool_calls {
                        let Some(name) = tc.get("name").and_then(Value::as_str) else {
                            continue;
                        };
                        let args = tc.get("args").unwrap_or(&Value::Null);
                        entry.0.add(of_agy_tool(name, args, domain_clis));
                    }
                }
                if line.kind.as_ref().and_then(Value::as_str) == Some("GENERIC")
                    && let Some(text) = line.content.as_ref().and_then(Value::as_str)
                {
                    let n: u64 = refusals(text).values().sum();
                    if n > 0 {
                        days.entry(d.clone()).or_default().1 += n;
                    }
                }
            }
            subs.extend(agy_subagents_from_line(&line));
        }
        if bad > 0 {
            r.unreadable += 1;
            r.unreadable_lines += bad;
        }
        let name = (account.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Some((
            AgyConvData {
                account: name,
                calls,
                days,
            },
            subs,
        ));
    }
    if count_missing {
        r.missing += 1;
    }
    None
}
/// The transcripts of the `agy` Lead conversations and any subagents they spawned via `invoke_subagent`:
/// first each `lead_session` of an intent, then each session of `asked` (the `agy` sessions a request names),
/// none that a stage record names as its `session` or that `barred` holds. Each is read from the first account
/// (by path) that holds its transcript when modified at or after `since_epoch`, and validated
/// `invoke_subagent` `conversationId`s are followed breadth-first (deduplicated; skipping staged, Lead, barred
/// and academy ids). No unreferenced conversation is opened.
#[allow(
    clippy::too_many_arguments,
    reason = "passes policy, window, and counting context without adding a single-use struct"
)]
fn read_agy_leads(
    accounts: &[PathBuf],
    leads: &BTreeMap<String, String>,
    asked: &BTreeSet<String>,
    barred: &BTreeSet<String>,
    adhoc_agy: &BTreeMap<String, String>,
    staged: &BTreeSet<&str>,
    since_epoch: u64,
    since: &str,
    domain_clis: &DomainClis,
    include_academy: bool,
    skipped: &mut u64,
) -> AgyRead {
    let mut r = AgyRead::default();
    if accounts.is_empty() {
        return r;
    }
    let skip = |id: &str| barred.contains(id) || (!include_academy && academy(id, false));
    let mut seen: BTreeSet<String> = leads.keys().cloned().collect();
    let mut pending: VecDeque<(String, Option<String>)> = VecDeque::new();
    let led = leads.iter().map(|(c, i)| (c, Some(i)));
    let unled = asked
        .iter()
        .filter(|c| !leads.contains_key(*c))
        .map(|c| (c, None));
    for group in [led.collect::<Vec<_>>(), unled.collect()] {
        for (conversation, intent) in group {
            // A request's session already reached as a subagent keeps that role.
            if staged.contains(conversation.as_str())
                || !conversation_id(conversation)
                || (intent.is_none() && !seen.insert(conversation.clone()))
            {
                continue;
            }
            if skip(conversation) {
                *skipped += 1;
                continue;
            }
            let Some((data, subs)) = read_agy_transcript(
                accounts,
                conversation,
                since_epoch,
                since,
                domain_clis,
                false,
                &mut r,
            ) else {
                continue;
            };
            r.conversations.insert(conversation.clone(), data);
            for sub in subs {
                if staged.contains(sub.as_str()) || !seen.insert(sub.clone()) {
                    continue;
                }
                if skip(&sub) {
                    *skipped += 1;
                    continue;
                }
                pending.push_back((sub, intent.cloned()));
            }
        }
        while let Some((sub_conv, parent_intent)) = pending.pop_front() {
            let Some((data, nested)) = read_agy_transcript(
                accounts,
                &sub_conv,
                since_epoch,
                since,
                domain_clis,
                true,
                &mut r,
            ) else {
                continue;
            };
            r.subagents.insert(sub_conv, (parent_intent.clone(), data));
            for child in nested {
                if staged.contains(child.as_str()) || !seen.insert(child.clone()) {
                    continue;
                }
                if skip(&child) {
                    *skipped += 1;
                    continue;
                }
                pending.push_back((child, parent_intent.clone()));
            }
        }
    }
    for (conversation, role) in adhoc_agy {
        if staged.contains(conversation.as_str())
            || leads.contains_key(conversation)
            || !conversation_id(conversation)
            || !seen.insert(conversation.clone())
        {
            continue;
        }
        if skip(conversation) {
            *skipped += 1;
            continue;
        }
        let Some((data, _subs)) = read_agy_transcript(
            accounts,
            conversation,
            since_epoch,
            since,
            domain_clis,
            false,
            &mut r,
        ) else {
            continue;
        };
        r.adhoc.insert(conversation.clone(), (role.clone(), data));
    }
    r
}
fn insert_agy_run(
    p: &mut Pass<'_>,
    conversation: String,
    role: &str,
    lead_of: Option<String>,
    data: AgyConvData,
) {
    let key = Key::Session(conversation.clone());
    if p.runs.contains_key(&key) {
        return;
    }
    let mut run = Run {
        runtime: RUNTIME_AGY.to_owned(),
        session: conversation,
        role: role.to_owned(),
        account: data.account,
        lead_of,
        is_native: true,
        has_tokens: !data.calls.is_empty(),
        ..Run::default()
    };
    for (ts, model, tok) in data.calls {
        let day = ts[..10].to_owned();
        if day.as_str() < p.o.since.as_str() {
            continue;
        }
        let tok_pricing = opt_to_pricing(&tok);
        let usd = price_or_track(
            Some(&model),
            &tok_pricing,
            &p.o.rates,
            &mut p.unpriced_models,
        );
        run.messages.push((ts, tok));
        if tok.iter().any(Option::is_some) {
            run.has_tokens = true;
        }
        *run.models.entry(model).or_default() += 1;
        let d = run.days.entry(day).or_default();
        d.messages += 1;
        d.usd_micros += usd;
    }
    for (day, (counts, ref_n)) in data.days {
        if day.as_str() < p.o.since.as_str() {
            continue;
        }
        if counts != Counts::default() || ref_n > 0 {
            let d = run.days.entry(day).or_default();
            d.counts.add(counts);
            d.refusals += ref_n;
        }
    }
    if !run.messages.is_empty() {
        p.runs.insert(key, run);
    }
}
/// The runs of the `agy` Lead conversations (R3, R5) and their discovered `invoke_subagent` conversations:
/// runtime `agy`, role `lead` (or `subagent`), linked to the Lead's intent, one message per call of a day
/// at or after `--since`.
fn add_agy_leads(p: &mut Pass<'_>, agy: AgyRead, leads: &BTreeMap<String, String>) {
    for (conversation, data) in agy.conversations {
        let lead_of = leads.get(&conversation).cloned();
        insert_agy_run(p, conversation, LEAD, lead_of, data);
    }
    for (conversation, (parent_intent, data)) in agy.subagents {
        insert_agy_run(p, conversation, SUBAGENT, parent_intent, data);
    }
    for (conversation, (role, data)) in agy.adhoc {
        insert_agy_run(p, conversation, &role, None, data);
    }
}

// Adhoc sidecar runs and Vertex / Claude batch ledgers (`work@54` zero-schema telemetry).

fn infer_runtime(model: &str) -> &'static str {
    if model.starts_with("gemini-") {
        "agy"
    } else if model.starts_with("claude-") || matches!(model, "opus" | "sonnet" | "haiku") {
        "claude"
    } else if model.starts_with("gpt-") {
        "codex"
    } else {
        "adhoc"
    }
}

/// Extracts per-field nullable numeric token totals from an AGY stream JSONL `event: "result"` line.
/// Missing or null fields remain `None` (never fabricated as `0`).
/// Never stores or returns prompt, response, thinking, or command text.
fn read_usage_from_log(log_path: &str) -> (bool, NullableTokens) {
    if log_path.is_empty() {
        return (false, [None; 4]);
    }
    let Ok(bytes) = std::fs::read(log_path) else {
        return (false, [None; 4]);
    };
    let mut tok: NullableTokens = [None; 4];
    for raw in String::from_utf8_lossy(&bytes).lines() {
        if raw.trim().is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if v.get("event").and_then(Value::as_str) != Some("result") {
            continue;
        }
        let Some(u) = v
            .get("result")
            .and_then(|r| r.get("usage"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        let get = |keys: &[&str]| keys.iter().find_map(|k| u.get(*k).and_then(Value::as_u64));
        if let Some(v) = get(&["input_tokens", "input"]) {
            tok[0] = Some(v);
        }
        if let Some(v) = get(&["output_tokens", "output"]) {
            tok[1] = Some(v);
        }
        if let Some(v) = get(&["cache_read_tokens", "cache_read_input_tokens", "cache_read"]) {
            tok[2] = Some(v);
        }
        if let Some(v) = get(&[
            "cache_creation_input_tokens",
            "cache_creation",
            "cache_write_tokens",
        ]) {
            tok[3] = Some(v);
        }
    }
    (tok.iter().any(Option::is_some), tok)
}

fn parse_nullable_tokens(obj: &serde_json::Map<String, Value>) -> NullableTokens {
    let get = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| obj.get(*k).and_then(Value::as_u64))
    };
    [
        get(&["input", "input_tokens"]),
        get(&["output", "output_tokens"]),
        get(&["cache_read", "cache_read_tokens", "cache_read_input_tokens"]),
        get(&[
            "cache_creation",
            "cache_write",
            "cache_creation_input_tokens",
            "cache_write_tokens",
        ]),
    ]
}

fn nullable_to_pricing(nt: &NullableTokens) -> [u64; KINDS] {
    [
        nt[0].unwrap_or(0),
        nt[1].unwrap_or(0),
        nt[2].unwrap_or(0),
        nt[3].unwrap_or(0),
        0,
    ]
}

struct ExtraRun {
    key: Key,
    runtime: String,
    session: String,
    role: String,
    model: String,
    account: String,
    started_at: String,
    ended_at: String,
    duration_seconds: Option<i64>,
    end_state: Option<String>,
    effort: Option<String>,
    trace_id: Option<String>,
    settled_usd_micros: Option<i64>,
    priced: bool,
    messages: u64,
    tokens: [u64; KINDS],
    nullable_tokens: NullableTokens,
    has_tokens: bool,
    is_batch: bool,
    stage_read: bool,
    has_native_session: bool,
    legacy_record: Option<String>,
}

/// Parses an RFC 3339 timestamp or `YYYY-MM-DD` date string into `(epoch, canonical_utc_second)`.
fn parse_ts_or_day(raw: &str) -> Option<(u64, String)> {
    if let Some(ep) = parse_rfc3339(raw) {
        return Some((ep, utc(ep)));
    }
    if raw.len() == 10 && raw.is_ascii() {
        let ep = day_start(raw)?;
        return Some((ep, utc(ep)));
    }
    None
}

fn read_adhoc_runs(
    dirs: &[String],
    since: &str,
    include_academy: bool,
) -> (Vec<ExtraRun>, u64, u64) {
    let mut files = vec![];
    let mut skipped = 0u64;
    let mut unreadable = 0u64;
    for d in dirs {
        stage_walk(
            Path::new(d),
            0,
            Some(1),
            include_academy,
            &mut files,
            &mut skipped,
        );
    }
    let mut seen = BTreeSet::new();
    files.retain(|p| seen.insert(std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())));
    files.sort();
    let mut out = vec![];
    for f in files {
        let Ok(bytes) = std::fs::read(&f) else {
            unreadable += 1;
            continue;
        };
        let Ok(Value::Object(o)) = serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes))
        else {
            unreadable += 1;
            continue;
        };
        let text = |k: &str| {
            o.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        if text("state").as_deref() == Some("running")
            || text("end_state").as_deref() == Some("running")
            || o.get("dry_run").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let started_parsed = text("started_at")
            .or_else(|| text("start"))
            .and_then(|s| parse_ts_or_day(&s));
        let ended_parsed = text("ended_at")
            .or_else(|| text("end"))
            .and_then(|s| parse_ts_or_day(&s));
        let (start_ep, started_at, end_ep, ended_at) = match (started_parsed, ended_parsed) {
            (Some((se, ss)), Some((ee, es))) => {
                if ee < se {
                    (se, ss.clone(), se, ss)
                } else {
                    (se, ss, ee, es)
                }
            }
            (Some((se, ss)), None) => (se, ss.clone(), se, ss),
            (None, Some((ee, es))) => (ee, es.clone(), ee, es),
            (None, None) => {
                unreadable += 1;
                continue;
            }
        };
        if &ended_at[..10] < since {
            continue;
        }
        let top_duration = o
            .get("duration_seconds")
            .and_then(Value::as_i64)
            .filter(|&d| d >= 0)
            .or_else(|| i64::try_from(end_ep.saturating_sub(start_ep)).ok());
        let top_model = text("model").unwrap_or_else(|| "unknown".to_owned());
        let top_runtime = text("runtime").unwrap_or_else(|| infer_runtime(&top_model).to_owned());
        let role = text("role").unwrap_or_else(|| "adhoc".to_owned());
        let trace_id = text("trace_id");
        let path_str = f.to_string_lossy().into_owned();
        let top_account = text("account")
            .and_then(|a| {
                Path::new(&a)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        let settled_usd_micros = o
            .get("settled_usd_micros")
            .and_then(Value::as_i64)
            .filter(|&v| v >= 0);
        let top_log_path = text("log_path");
        let top_status = text("token_telemetry_status");

        let attempts_arr = o
            .get("attempts")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty());
        if let Some(attempts) = attempts_arr {
            let single_attempt = attempts.len() == 1;
            let top_session = text("session");
            // Track occurrences of `session` across attempts for legacy sidecars lacking
            // `native_session_id` so shared `--session` labels never collide or drop.
            let mut legacy_session_counts: BTreeMap<String, usize> = BTreeMap::new();
            for att_val in attempts {
                if let Some(att) = att_val.as_object()
                    && !att.contains_key("native_session_id")
                    && let Some(s) = att
                        .get("session")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    *legacy_session_counts.entry(s.to_owned()).or_default() += 1;
                }
            }
            let mut legacy_claimed = false;
            for (i, att_val) in attempts.iter().enumerate() {
                let Some(att) = att_val.as_object() else {
                    continue;
                };
                let att_text = |k: &str| {
                    att.get(k)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                };
                let idx = i + 1;
                let attempt_id = att_text("attempt_id").unwrap_or_else(|| {
                    let base_tid = trace_id.clone().unwrap_or_else(|| {
                        format!("adhoc-{}", &hex32(&top_runtime, "", &path_str)[..16])
                    });
                    format!("{base_tid}:attempt-{idx}")
                });
                let model = att_text("model").unwrap_or_else(|| top_model.clone());
                let runtime = att_text("runtime")
                    .or_else(|| {
                        att.get("model")
                            .and_then(Value::as_str)
                            .map(|m| infer_runtime(m).to_owned())
                    })
                    .unwrap_or_else(|| top_runtime.clone());
                let account = att_text("account")
                    .and_then(|a| {
                        Path::new(&a)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| top_account.clone());
                let (session, has_native_session) = if att.contains_key("native_session_id") {
                    match att_text("native_session_id") {
                        Some(nsid) => (nsid, true),
                        None => (attempt_id.clone(), false),
                    }
                } else {
                    match att_text("session") {
                        Some(s)
                            if Some(s.as_str()) != trace_id.as_deref()
                                && s != attempt_id
                                && legacy_session_counts.get(&s).copied().unwrap_or(0) == 1 =>
                        {
                            (s, true)
                        }
                        _ => (attempt_id.clone(), false),
                    }
                };
                let legacy_record = if !legacy_claimed
                    && (single_attempt
                        || Some(session.as_str()) == top_session.as_deref()
                        || idx == attempts.len())
                {
                    legacy_claimed = true;
                    Some(path_str.clone())
                } else {
                    None
                };
                let effort = effort_of(
                    att_text("effort").as_deref().or(text("effort").as_deref()),
                    &model,
                );
                let duration_seconds = att
                    .get("duration_seconds")
                    .and_then(Value::as_i64)
                    .filter(|&d| d >= 0)
                    .or(top_duration);
                let end_state = att_text("end_state").or_else(|| {
                    att.get("exit_code")
                        .and_then(Value::as_i64)
                        .map(|c| if c == 0 { "ok" } else { "failed" }.to_owned())
                });
                let att_status = att_text("token_telemetry_status").or_else(|| top_status.clone());
                let (mut has_tokens, mut nullable_tokens) =
                    if let Some(t) = att.get("tokens").and_then(Value::as_object) {
                        let nt = parse_nullable_tokens(t);
                        (nt.iter().any(Option::is_some), nt)
                    } else {
                        (false, [None; 4])
                    };
                if !has_tokens
                    && single_attempt
                    && att_status.as_deref() != Some("unsupported_by_cli")
                    && let Some(lp) = top_log_path.as_deref()
                {
                    let (lf, lnt) = read_usage_from_log(lp);
                    if lf {
                        has_tokens = true;
                        nullable_tokens = lnt;
                    }
                }
                let tokens = nullable_to_pricing(&nullable_tokens);
                let att_settled = att
                    .get("settled_usd_micros")
                    .and_then(Value::as_i64)
                    .filter(|&v| v >= 0)
                    .or(if single_attempt {
                        settled_usd_micros
                    } else {
                        None
                    });
                out.push(ExtraRun {
                    key: Key::Session(session.clone()),
                    runtime,
                    session,
                    role: role.clone(),
                    model,
                    account,
                    started_at: started_at.clone(),
                    ended_at: ended_at.clone(),
                    duration_seconds,
                    end_state,
                    effort,
                    trace_id: trace_id.clone(),
                    settled_usd_micros: att_settled,
                    priced: true,
                    messages: 1,
                    tokens,
                    nullable_tokens,
                    has_tokens,
                    is_batch: false,
                    stage_read: false,
                    has_native_session,
                    legacy_record,
                });
            }
            continue;
        }

        let explicit_session = text("session");
        let has_native_session = explicit_session
            .as_deref()
            .is_some_and(|s| Some(s) != trace_id.as_deref());
        let session = explicit_session
            .or_else(|| trace_id.clone())
            .unwrap_or_else(|| format!("adhoc-{}", &hex32(&top_runtime, "", &path_str)[..16]));
        let effort = effort_of(text("effort").as_deref(), &top_model);
        let end_state = text("end_state").or_else(|| text("state")).or_else(|| {
            o.get("exit_code")
                .and_then(Value::as_i64)
                .map(|c| if c == 0 { "ok" } else { "failed" }.to_owned())
        });
        let (mut has_tokens, mut nullable_tokens) =
            if let Some(t) = o.get("tokens").and_then(Value::as_object) {
                let nt = parse_nullable_tokens(t);
                (nt.iter().any(Option::is_some), nt)
            } else {
                (false, [None; 4])
            };
        if !has_tokens
            && top_status.as_deref() != Some("unsupported_by_cli")
            && let Some(lp) = top_log_path.as_deref()
        {
            let (lf, lnt) = read_usage_from_log(lp);
            if lf {
                has_tokens = true;
                nullable_tokens = lnt;
            }
        }
        let tokens = nullable_to_pricing(&nullable_tokens);
        out.push(ExtraRun {
            key: Key::Session(session.clone()),
            runtime: top_runtime,
            session,
            role,
            model: top_model,
            account: top_account,
            started_at,
            ended_at,
            duration_seconds: top_duration,
            end_state,
            effort,
            trace_id,
            settled_usd_micros,
            priced: true,
            messages: 1,
            tokens,
            nullable_tokens,
            has_tokens,
            is_batch: false,
            stage_read: false,
            has_native_session,
            legacy_record: Some(path_str),
        });
    }
    (out, skipped, unreadable)
}

fn read_vertex_ledger(path: &Path, since: &str) -> Vec<ExtraRun> {
    let Ok(bytes) = std::fs::read(path) else {
        return vec![];
    };
    let mut starts: BTreeMap<String, (u64, String)> = BTreeMap::new();
    let mut settles: BTreeMap<String, serde_json::Map<String, Value>> = BTreeMap::new();
    for raw in String::from_utf8_lossy(&bytes).lines() {
        let Ok(Value::Object(o)) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        let Some(rid) = o
            .get("rid")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        match o.get("event").and_then(Value::as_str) {
            Some("reserve" | "submitted") => {
                if let Some((ep, ts)) = o
                    .get("at")
                    .and_then(Value::as_str)
                    .and_then(parse_ts_or_day)
                {
                    let e = starts.entry(rid.to_owned()).or_insert((ep, ts.clone()));
                    if ep < e.0 {
                        *e = (ep, ts);
                    }
                }
            }
            Some("settle" | "settled") => {
                settles.insert(rid.to_owned(), o);
            }
            _ => {}
        }
    }
    let mut out = vec![];
    for (rid, o) in settles {
        let Some((end_ep, mut ended_at)) = o
            .get("at")
            .and_then(Value::as_str)
            .and_then(parse_ts_or_day)
        else {
            continue;
        };
        if &ended_at[..10] < since {
            continue;
        }
        let (start_ep, started_at) = starts
            .get(&rid)
            .cloned()
            .unwrap_or_else(|| (end_ep, ended_at.clone()));
        let end_ep = if end_ep < start_ep {
            ended_at = started_at.clone();
            start_ep
        } else {
            end_ep
        };
        let duration_seconds = i64::try_from(end_ep.saturating_sub(start_ep)).ok();
        let base_model = o
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown");
        let location = o
            .get("location")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let model = match location {
            Some(loc) if !base_model.contains('@') => format!("{base_model}@{loc}"),
            _ => base_model.to_owned(),
        };
        let tok_obj = o.get("tokens").and_then(Value::as_object);
        let nullable_tokens: NullableTokens = if let Some(t) = tok_obj {
            parse_nullable_tokens(t)
        } else {
            [None; 4]
        };
        let tokens = nullable_to_pricing(&nullable_tokens);
        let has_tokens = nullable_tokens.iter().any(Option::is_some);
        let settled_usd_micros = o
            .get("usd_micros")
            .and_then(Value::as_i64)
            .filter(|&v| v >= 0);
        let priced = o.get("priced").and_then(Value::as_bool).unwrap_or(true);
        let requests = o
            .get("requests")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1);
        let trace_id = o
            .get("trace_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&rid)
            .to_owned();
        out.push(ExtraRun {
            key: Key::Session(rid.clone()),
            runtime: "batch-vertex".to_owned(),
            session: rid,
            role: BATCH_RUN_ROLE.to_owned(),
            model,
            account: String::new(),
            started_at,
            ended_at,
            duration_seconds,
            end_state: Some("ok".to_owned()),
            effort: None,
            trace_id: Some(trace_id),
            settled_usd_micros,
            priced,
            messages: requests,
            tokens,
            nullable_tokens,
            has_tokens,
            is_batch: true,
            stage_read: false,
            has_native_session: false,
            legacy_record: None,
        });
    }
    out
}

fn read_claude_ledger(path: &Path, since: &str) -> Vec<ExtraRun> {
    let Ok(bytes) = std::fs::read(path) else {
        return vec![];
    };
    let mut meta: BTreeMap<String, serde_json::Map<String, Value>> = BTreeMap::new();
    let mut ended: BTreeMap<String, serde_json::Map<String, Value>> = BTreeMap::new();
    for raw in String::from_utf8_lossy(&bytes).lines() {
        let Ok(Value::Object(o)) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        let Some(bid) = o
            .get("batch_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        match o.get("processing_status").and_then(Value::as_str) {
            Some("ended") => {
                ended.insert(bid.to_owned(), o);
            }
            _ => {
                let entry = meta.entry(bid.to_owned()).or_default();
                for (k, v) in o {
                    if k == "started_at" {
                        let new_ep = v.as_str().and_then(parse_ts_or_day).map(|(e, _)| e);
                        let old_ep = entry
                            .get("started_at")
                            .and_then(Value::as_str)
                            .and_then(parse_ts_or_day)
                            .map(|(e, _)| e);
                        if let Some(ne) = new_ep
                            && old_ep.is_none_or(|oe| ne < oe)
                        {
                            entry.insert(k, v);
                        }
                    } else if !v.is_null() {
                        entry.entry(k).or_insert(v);
                    }
                }
            }
        }
    }
    let mut out = vec![];
    for (bid, o) in ended {
        let Some((end_ep, mut ended_at)) = o
            .get("settled_at")
            .or_else(|| o.get("ended_at"))
            .and_then(Value::as_str)
            .and_then(parse_ts_or_day)
        else {
            continue;
        };
        if &ended_at[..10] < since {
            continue;
        }
        let m = meta.get(&bid);
        let (start_ep, started_at) = m
            .and_then(|mm| mm.get("started_at"))
            .and_then(Value::as_str)
            .and_then(parse_ts_or_day)
            .unwrap_or_else(|| (end_ep, ended_at.clone()));
        let end_ep = if end_ep < start_ep {
            ended_at = started_at.clone();
            start_ep
        } else {
            end_ep
        };
        let duration_seconds = i64::try_from(end_ep.saturating_sub(start_ep)).ok();
        let job = m
            .and_then(|mm| mm.get("job"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("batch");
        let model = o
            .get("model")
            .or_else(|| m.and_then(|mm| mm.get("model")))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("claude-batch-{job}"));
        let requests = m
            .and_then(|mm| mm.get("requests"))
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1);
        let settled_usd_micros = o
            .get("settled_usd")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| (v * 1_000_000.0).round())
            .filter(|v| v.is_finite() && *v >= 0.0 && *v <= i64::MAX as f64)
            .map(|v| v as i64);
        let end_state = o.get("counts").and_then(Value::as_object).map(|c| {
            let get = |k: &str| c.get(k).and_then(Value::as_u64).unwrap_or(0);
            if get("errored") == 0 && get("expired") == 0 && get("canceled") == 0 {
                "ok"
            } else if get("succeeded") == 0 {
                "failed"
            } else {
                "partial"
            }
            .to_owned()
        });
        let trace_id = o
            .get("trace_id")
            .or_else(|| m.and_then(|mm| mm.get("trace_id")))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&bid)
            .to_owned();
        out.push(ExtraRun {
            key: Key::Session(bid.clone()),
            runtime: "batch-claude".to_owned(),
            session: bid,
            role: BATCH_RUN_ROLE.to_owned(),
            model,
            account: String::new(),
            started_at,
            ended_at,
            duration_seconds,
            end_state,
            effort: None,
            trace_id: Some(trace_id),
            settled_usd_micros,
            priced: true,
            messages: requests,
            tokens: [0; KINDS],
            nullable_tokens: [None; 4],
            has_tokens: false,
            is_batch: true,
            stage_read: false,
            has_native_session: false,
            legacy_record: None,
        });
    }
    out
}

fn add_extra_runs(p: &mut Pass<'_>, extras: Vec<ExtraRun>) {
    for er in extras {
        if let Some(existing_run) = p.runs.get_mut(&er.key) {
            if existing_run.legacy_record.is_none()
                && let Some(lr) = er.legacy_record
            {
                existing_run.legacy_record = Some(lr);
            }
            continue;
        }
        let Some(day) = er.ended_at.get(..10).map(str::to_owned) else {
            continue;
        };
        if day.as_str() < p.o.since.as_str() {
            continue;
        }
        let usd = if let Some(settled) = er.settled_usd_micros {
            if !er.priced || (settled == 0 && er.tokens.iter().any(|&n| n > 0)) {
                *p.unpriced_models.entry(er.model.clone()).or_default() += 1;
            }
            settled
        } else {
            price_or_track(
                Some(&er.model),
                &er.tokens,
                &p.o.rates,
                &mut p.unpriced_models,
            )
        };
        let mut run = Run {
            runtime: er.runtime,
            session: er.session,
            role: er.role,
            account: er.account,
            stage_read: er.stage_read,
            started_at: Some(er.started_at.clone()),
            ended_at: Some(er.ended_at),
            effort: er.effort,
            trace_id: er.trace_id,
            settled_usd_micros: er.settled_usd_micros,
            duration_seconds: er.duration_seconds,
            end_state: er.end_state,
            is_batch: er.is_batch,
            nullable_tokens: Some(er.nullable_tokens),
            has_tokens: er.has_tokens,
            is_native: false,
            legacy_record: er.legacy_record,
            ..Run::default()
        };
        if er.has_tokens || er.messages > 0 {
            let nt = er.nullable_tokens;
            run.messages
                .push((er.started_at, [nt[0], nt[1], nt[2], nt[3], None]));
            *run.models.entry(er.model).or_default() += er.messages.max(1);
        }
        let d = run.days.entry(day).or_default();
        d.messages += er.messages;
        d.usd_micros += usd;
        p.runs.insert(er.key, run);
    }
}

/// Close dead `"running"` stage records and their open `run` objects (via R14's close code), and
/// retry closing still-`running` run objects for records previously closed by this rule.
/// Order (`specs/ap/run.md` R25): (a) take up to 50 dead candidates from the first reading;
/// (b) one 10 s pause for all candidates together; (c)–(e) re-read each candidate, build the
/// closed record from the second reading, and re-stat directly before the rename.
/// Never touches a record whose state is not `"running"`; never stops the pass on one failure.
fn close_dead_records(
    s: &mut impl System,
    store: Option<&str>,
    stages: &mut [Stage],
    found: &mut [(String, Value)],
    failed: &mut BTreeMap<String, u64>,
    changed: &mut BTreeSet<String>,
) -> (u64, u64) {
    let mut found_idx: BTreeMap<String, usize> = BTreeMap::new();
    let mut found_by_record: BTreeMap<String, usize> = BTreeMap::new();
    for (i, (k, v)) in found.iter().enumerate() {
        found_idx.insert(k.clone(), i);
        if v["status"] == "running"
            && let Some(rec) = v["record"].as_str().filter(|r| !r.is_empty())
        {
            found_by_record.entry(rec.to_owned()).or_insert(i);
        }
    }
    let mut closed: u64 = 0;
    let mut left: u64 = 0;
    let mut candidates: Vec<(usize, crate::run::DeadCandidate)> = Vec::new();
    let mut retries: Vec<(usize, Value)> = Vec::new();

    // (a) From the first reading, collect up to MAX_DEAD_CLOSES dead `"running"` candidates.
    for (stage_idx, stage) in stages.iter_mut().enumerate() {
        if stage.state == "running" {
            if candidates.len() >= MAX_DEAD_CLOSES {
                left += 1;
                stage.raw = None;
                continue;
            }
            let (Some(rec), Some(first_stamp)) = (stage.raw.take(), stage.first_stamp) else {
                left += 1;
                continue;
            };
            match crate::run::dead_candidate(s, &stage.path, &rec, first_stamp) {
                Some(cand) => candidates.push((stage_idx, cand)),
                None => left += 1,
            }
        } else if let Some(rec) = stage.raw.take()
            && let Some(key) = stage.run_object_key.as_deref()
            && let Some(&idx) = found_idx.get(key)
            && found[idx].1["status"] == "running"
            && found[idx].1["record"].as_str() == Some(stage.path.as_str())
        {
            retries.push((stage_idx, rec));
        }
    }

    // (b) One pause of 10 s for all candidates together.
    if !candidates.is_empty() {
        s.pause(crate::run::SECOND_READING);
    }

    let tried = candidates.len();
    let mut unwritable_dirs: BTreeSet<PathBuf> = BTreeSet::new();

    // (c)–(e) Re-read, build from the second reading, re-stat before rename, and close run object.
    for (stage_idx, cand) in candidates {
        let parent = Path::new(&cand.path).parent().map(Path::to_path_buf);
        if parent.as_ref().is_some_and(|p| unwritable_dirs.contains(p)) {
            left += 1;
            continue;
        }
        let updated = match crate::run::close_dead_candidate(s, &cand) {
            Ok(u) => u,
            Err(crate::run::CloseFileErr::Skipped) => {
                left += 1;
                continue;
            }
            Err(crate::run::CloseFileErr::DirUnwritable) => {
                if parent.is_none_or(|p| unwritable_dirs.insert(p)) {
                    *failed.entry("close_record_unwritable".into()).or_default() += 1;
                }
                left += 1;
                continue;
            }
            Err(crate::run::CloseFileErr::Io) => {
                *failed.entry("close_record".into()).or_default() += 1;
                left += 1;
                continue;
            }
        };
        closed += 1;
        let stage = &mut stages[stage_idx];
        stage.state = "killed".to_owned();
        if let Some(end) = updated["end"].as_str() {
            stage.end = end.to_owned();
        }
        let ro_key = updated
            .get("run_object")
            .and_then(|ro| ro.get("key"))
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
            .map(str::to_owned);
        stage.run_object_key = ro_key.clone();
        let idx = match ro_key.as_deref() {
            Some(key) => found_idx.get(key).copied(),
            None => found_by_record.get(&stage.path).copied(),
        };
        if let Some(idx) = idx
            && found[idx].1["status"] == "running"
            && found[idx].1["record"].as_str() == Some(stage.path.as_str())
        {
            let key = found[idx].0.clone();
            let role = found[idx].1["role"].as_str().unwrap_or_default().to_owned();
            match crate::run::close_run_object(s, store, &key, &role, &stage.path, &updated) {
                Ok(_) => {
                    found[idx].1["status"] = json!("closed");
                    found[idx].1["state"] = json!("killed");
                    changed.insert(key);
                }
                Err(_) => {
                    *failed.entry("close_run".into()).or_default() += 1;
                }
            }
        }
    }

    // Retry closing still-`running` run objects for records previously closed by this rule.
    let mut retried: usize = 0;
    for (stage_idx, rec) in retries {
        if tried + retried >= MAX_DEAD_CLOSES {
            break;
        }
        let stage = &stages[stage_idx];
        let Some(key) = stage.run_object_key.as_deref() else {
            continue;
        };
        let Some(&idx) = found_idx.get(key) else {
            continue;
        };
        if found[idx].1["status"] != "running"
            || found[idx].1["record"].as_str() != Some(stage.path.as_str())
        {
            continue;
        }
        retried += 1;
        let role = found[idx].1["role"].as_str().unwrap_or_default().to_owned();
        match crate::run::close_run_object(s, store, key, &role, &stage.path, &rec) {
            Ok(_) => {
                found[idx].1["status"] = json!("closed");
                found[idx].1["state"] = json!("killed");
                changed.insert(found[idx].0.clone());
            }
            Err(_) => {
                *failed.entry("close_run".into()).or_default() += 1;
            }
        }
    }
    (closed, left)
}

/// The pass (R2 to R8): the answer line and its exit status.
pub(super) fn pass(s: &mut impl System, argv: &[OsString]) -> Result<(Value, u8), Failure> {
    let o = options(s, argv)?;
    let now = s
        .wall()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let since_epoch = day_start(&o.since).unwrap_or(0);
    let st = o.store.as_deref();
    let default_work = s.work_root();
    let default_work = default_work.to_string_lossy();
    let live_host = o.store.is_none()
        && o.default_accounts
        && o.work_root.trim_end_matches('/') == default_work.trim_end_matches('/');
    let adhoc_dirs: Vec<String> = if o.adhoc_explicit {
        o.adhoc_dirs.clone()
    } else if live_host {
        vec![ADHOC_DIR.to_owned()]
    } else {
        vec![]
    };
    let vertex_path = o
        .vertex_ledger
        .clone()
        .or_else(|| live_host.then(|| VERTEX_LEDGER.to_owned()));
    let claude_path = o
        .claude_ledger
        .clone()
        .or_else(|| live_host.then(|| CLAUDE_LEDGER.to_owned()));
    let include_academy = variable(s, "AP_MEASURE_INCLUDE_ACADEMY")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let (mut extras, adhoc_skipped, adhoc_unreadable) =
        read_adhoc_runs(&adhoc_dirs, &o.since, include_academy);
    if let Some(vp) = vertex_path.as_deref() {
        extras.extend(read_vertex_ledger(Path::new(vp), &o.since));
    }
    if let Some(cp) = claude_path.as_deref() {
        extras.extend(read_claude_ledger(Path::new(cp), &o.since));
    }
    // The reads of the store come before any effect: a failed one ends the pass with nothing applied.
    let mut found =
        store::search_bulk_timed(s, st, "run", vec![json!({"in": ["runtime", RUNTIMES]})])?;
    if !extras.is_empty() {
        let extra_found = store::search_bulk_timed(
            s,
            st,
            "run",
            vec![json!({"in": ["runtime", EXTRA_RUNTIMES]})],
        )?;
        found.extend(extra_found);
    }
    let intents = store::search_every_where(s, st, "intent", None, store::PAGE)?.0;
    let (domain_clis, domain_clis_sha256, agy_accounts) = load_policy(s);
    let walked = session_files(&o.accounts, include_academy);
    let mut skipped = walked.skipped + adhoc_skipped;
    let mut stages = read_stages(&o.work_root, &o.stage_dirs, include_academy, &mut skipped);
    let mut close_failed: BTreeMap<String, u64> = BTreeMap::new();
    let mut close_changed: BTreeSet<String> = BTreeSet::new();
    let (records_closed, records_left) = close_dead_records(
        s,
        st,
        &mut stages,
        &mut found,
        &mut close_failed,
        &mut close_changed,
    );
    // The Lead conversations: each `lead_session` of an intent, the first intent by key (R3).
    let mut leads: BTreeMap<String, String> = BTreeMap::new();
    for (k, f) in &intents {
        if let Some(session) = f["lead_session"].as_str().filter(|v| !v.is_empty()) {
            leads.entry(session.to_owned()).or_insert_with(|| k.clone());
        }
    }
    let staged: BTreeSet<&str> = (stages.iter())
        .map(|st| st.session.as_str())
        .filter(|v| !v.is_empty())
        .collect();
    let mut adhoc_agy: BTreeMap<String, String> = BTreeMap::new();
    for er in &extras {
        if er.runtime == RUNTIME_AGY
            && !er.is_batch
            && er.has_native_session
            && conversation_id(&er.session)
            && !leads.contains_key(&er.session)
        {
            adhoc_agy
                .entry(er.session.clone())
                .or_insert_with(|| er.role.clone());
        }
    }
    // The `agy` sessions that requests name, and every session a request's topic bars (R3); a request's words are
    // never looked at.
    let (mut asked, mut barred) = (BTreeSet::new(), BTreeSet::new());
    if !agy_accounts.is_empty() {
        for (_, f) in store::search_every(s, st, "request", store::BULK_PAGE)?.0 {
            let Some(session) = f["session"].as_str().filter(|v| !v.is_empty()) else {
                continue;
            };
            if barred_topic(f["topic"].as_str().unwrap_or_default()) {
                barred.insert(session.to_owned());
            }
            // The work root's own name says nothing of the work, and lessons are started there too.
            if f["runtime"].as_str() == Some(RUNTIME_AGY)
                && f["topic"].as_str() != Some("work")
                && !adhoc_agy.contains_key(session)
            {
                asked.insert(session.to_owned());
            }
        }
    }
    // Also retain previously recorded AGY sessions across the `--since` boundary so multi-day
    // adhoc AGY sessions whose sidecar ended before `--since` still discover newer native turns.
    for (_, f) in &found {
        if f["runtime"].as_str() == Some(RUNTIME_AGY)
            && let Some(sess) = f["session"].as_str().filter(|v| conversation_id(v))
            && !leads.contains_key(sess)
            && !staged.contains(sess)
        {
            let role = f["role"]
                .as_str()
                .filter(|r| !r.is_empty())
                .unwrap_or("adhoc_review");
            adhoc_agy
                .entry(sess.to_owned())
                .or_insert_with(|| role.to_owned());
        }
    }
    let agy = read_agy_leads(
        &agy_accounts,
        &leads,
        &asked,
        &barred,
        &adhoc_agy,
        &staged,
        since_epoch,
        &o.since,
        &domain_clis,
        include_academy,
        &mut skipped,
    );
    let cache_file = cache_path(s, &o);
    let read = read_sessions(
        &walked.files,
        since_epoch,
        &o.since,
        cache_file.as_deref(),
        &domain_clis,
        &domain_clis_sha256,
    );
    let (files, cached) = (read.files, read.cached);
    let unreadable = read.unreadable + agy.unreadable_lines + adhoc_unreadable;
    let (agy_read, agy_missing, agy_unreadable) = (agy.read, agy.missing, agy.unreadable);
    let mut p = assemble(&o, include_academy, read, stages, now);
    p.read = Read::default();
    p.owner.clear();
    add_agy_leads(&mut p, agy, &leads);
    add_extra_runs(&mut p, extras);
    let stage_by_path: BTreeMap<String, usize> = p
        .stages
        .iter()
        .enumerate()
        .map(|(i, st)| (st.path.clone(), i))
        .collect();
    let doors = door_lines(s, &o.since);
    // The store's runs by the key of the pass: `record` first, then the session of a run of state `session`.
    let found_keys: Vec<String> = found.iter().map(|(k, _)| k.clone()).collect();
    let mut by_key: BTreeMap<Key, (String, Value)> = BTreeMap::new();
    let mut by_legacy_session: BTreeMap<String, Key> = BTreeMap::new();
    for (k, f) in found.into_iter().rev() {
        let key = match (
            f["record"].as_str(),
            f["state"] == "session",
            f["session"].as_str(),
        ) {
            (Some(r), _, sess) => {
                let rec_key = Key::Record(r.to_owned());
                if r.ends_with(".run.json")
                    && let Some(s) = sess.filter(|v| !v.is_empty())
                {
                    by_legacy_session
                        .entry(s.to_owned())
                        .or_insert_with(|| rec_key.clone());
                }
                rec_key
            }
            (None, true, Some(session)) => Key::Session(session.to_owned()),
            _ => continue,
        };
        by_key.insert(key, (k, f));
    }
    let actor_session = format!("measure-{now}");
    let actor = Actor {
        agent: "ap-measure",
        session: &actor_session,
        role: "measure",
    };
    let mut t = Tally {
        failed: close_failed,
        ..Tally::default()
    };
    // The runs found that an action changed; every other one is `unchanged`.
    let mut changed: BTreeSet<String> = close_changed;
    let mut keys: BTreeSet<Key> = p.runs.keys().cloned().collect();
    keys.extend(doors.keys().map(|r| Key::Record(r.clone())));
    keys.extend(by_key.keys().cloned());
    let mut matched_legacy: BTreeSet<Key> = BTreeSet::new();
    for key in keys {
        if matched_legacy.contains(&key) {
            continue;
        }
        let mine = p.runs.remove(&key);
        if mine.is_none() && p.skipped_route.contains(&key) {
            continue;
        }
        let existing = by_key
            .get(&key)
            .or_else(|| {
                let lr = mine.as_ref()?.legacy_record.as_deref()?;
                let lkey = Key::Record(lr.to_owned());
                if by_key.contains_key(&lkey) {
                    matched_legacy.insert(lkey.clone());
                    by_key.get(&lkey)
                } else {
                    None
                }
            })
            .or_else(|| {
                let Key::Session(sess) = &key else {
                    return None;
                };
                let lkey = by_legacy_session.get(sess)?;
                if by_key.contains_key(lkey) {
                    matched_legacy.insert(lkey.clone());
                    by_key.get(lkey)
                } else {
                    None
                }
            });
        let record = match &key {
            Key::Record(r) => r.clone(),
            Key::Session(_) => String::new(),
        };
        let session = mine
            .as_ref()
            .map(|r| r.session.clone())
            .or_else(|| existing.and_then(|(_, f)| f["session"].as_str().map(str::to_owned)))
            .unwrap_or_default();
        let runtime = mine
            .as_ref()
            .map(|r| r.runtime.as_str())
            .or_else(|| existing.and_then(|(_, f)| f["runtime"].as_str()))
            .filter(|r| !r.is_empty())
            .unwrap_or(RUNTIME);
        let base = hex32(runtime, &session, &record);
        let mut days: BTreeMap<String, Day> =
            mine.as_ref().map(|r| r.days.clone()).unwrap_or_default();
        for (day, n) in doors.get(&record).into_iter().flatten() {
            days.entry(day.clone()).or_default().counts.store_reads += n;
        }
        let holds = mine.as_ref().is_some_and(|r| !r.messages.is_empty()) || !days.is_empty();
        let stage = match &key {
            Key::Record(r) => stage_by_path.get(r).map(|&i| &p.stages[i]),
            Key::Session(_) => None,
        };
        let mut extended = false;
        let target: Value = match existing {
            Some((k, f)) => {
                let started = f["started_at"].as_str().unwrap_or_default();
                let fresh = f["measured_at"].is_null()
                    && started.get(..10).is_some_and(|d| d >= o.since.as_str())
                    && stage_by_path.contains_key(&record);
                if !holds && !fresh {
                    continue;
                }
                // A session's run that grew, or an unmeasured/partial run backfilled by an authoritative
                // native transcript (even when `native.ended_at <= existing.ended_at`).
                if let Some(run) = mine.as_ref().filter(|_| f["state"] == "session") {
                    let ended = f["ended_at"].as_str().unwrap_or_default().to_owned();
                    let later: Vec<&(String, [Option<u64>; KINDS])> = run
                        .messages
                        .iter()
                        .filter(|(ts, _)| second(ts) > ended)
                        .collect();
                    let stored_opt = |name: &str| f.get(name).and_then(Value::as_u64);
                    let stored_tok: NullableTokens = [
                        stored_opt("input_tokens"),
                        stored_opt("output_tokens"),
                        stored_opt("cache_read_tokens"),
                        stored_opt("cache_write_tokens"),
                    ];
                    let sum_msgs = |msgs: &[&(String, [Option<u64>; KINDS])]| -> NullableTokens {
                        let mut acc: NullableTokens = [None; 4];
                        for (_, tok) in msgs {
                            acc[0] = merge_opt_sum(acc[0], tok[0]);
                            acc[1] = merge_opt_sum(acc[1], tok[1]);
                            acc[2] = merge_opt_sum(acc[2], tok[2]);
                            let cw = merge_opt_sum(tok[3], tok[4]);
                            acc[3] = merge_opt_sum(acc[3], cw);
                        }
                        acc
                    };
                    let all_refs: Vec<&(String, [Option<u64>; KINDS])> =
                        run.messages.iter().collect();
                    let arriving_tok: NullableTokens = if let Some(nt) = run.nullable_tokens {
                        nt
                    } else if run.has_tokens {
                        sum_msgs(&all_refs)
                    } else {
                        [None; 4]
                    };
                    let has_later = !later.is_empty();
                    let covers_session = started.get(..10).is_some_and(|d| d >= o.since.as_str());
                    let fills_missing = stored_tok
                        .iter()
                        .zip(arriving_tok.iter())
                        .any(|(st, arr)| matches!((st, arr), (None, Some(_))));
                    let native_exceeds_stored = stored_tok
                        .iter()
                        .zip(arriving_tok.iter())
                        .any(|(st, arr)| matches!((st, arr), (Some(s), Some(a)) if a > s));
                    let native_backfill = run.is_native
                        && run.has_tokens
                        && covers_session
                        && (fills_missing || native_exceeds_stored || has_later);
                    let sidecar_backfill = run.has_tokens
                        && fills_missing
                        && (!run.is_native || (!covers_session && !has_later));
                    let ext_payload: Option<Value> = if native_backfill {
                        let native_ended = run
                            .ended_at
                            .as_deref()
                            .map(second)
                            .into_iter()
                            .chain(run.messages.iter().map(|(ts, _)| second(ts)))
                            .max()
                            .unwrap_or_default();
                        let new_ended = if native_ended > ended {
                            native_ended
                        } else {
                            ended.clone()
                        };
                        let mut x = json!({"run": id("run", k), "ended_at": new_ended});
                        for (name, (st, arr)) in [
                            ("input_tokens", (stored_tok[0], arriving_tok[0])),
                            ("output_tokens", (stored_tok[1], arriving_tok[1])),
                            ("cache_read_tokens", (stored_tok[2], arriving_tok[2])),
                            ("cache_write_tokens", (stored_tok[3], arriving_tok[3])),
                        ] {
                            if let Some(v) = merge_opt_max(st, arr) {
                                x[name] = json!(v);
                            }
                        }
                        Some(x)
                    } else if has_later && run.is_native {
                        let last = later
                            .iter()
                            .map(|(ts, _)| second(ts))
                            .max()
                            .unwrap_or_default();
                        let later_tok = sum_msgs(&later);
                        let mut x = json!({"run": id("run", k), "ended_at": last});
                        for (name, (st, lt)) in [
                            ("input_tokens", (stored_tok[0], later_tok[0])),
                            ("output_tokens", (stored_tok[1], later_tok[1])),
                            ("cache_read_tokens", (stored_tok[2], later_tok[2])),
                            ("cache_write_tokens", (stored_tok[3], later_tok[3])),
                        ] {
                            if let Some(v) = merge_opt_sum(st, lt) {
                                x[name] = json!(v);
                            }
                        }
                        Some(x)
                    } else if sidecar_backfill {
                        let run_ended = run.ended_at.as_deref().map(second).unwrap_or_default();
                        let new_ended = if run_ended > ended {
                            run_ended
                        } else {
                            ended.clone()
                        };
                        let mut x = json!({"run": id("run", k), "ended_at": new_ended});
                        for (name, (st, arr)) in [
                            ("input_tokens", (stored_tok[0], arriving_tok[0])),
                            ("output_tokens", (stored_tok[1], arriving_tok[1])),
                            ("cache_read_tokens", (stored_tok[2], arriving_tok[2])),
                            ("cache_write_tokens", (stored_tok[3], arriving_tok[3])),
                        ] {
                            if st.is_none()
                                && let Some(v) = arr
                            {
                                x[name] = json!(v);
                            }
                        }
                        Some(x)
                    } else {
                        None
                    };
                    if let Some(mut x) = ext_payload {
                        let ext_model = run
                            .models
                            .iter()
                            .filter(|(m, _)| m.as_str() != SYNTHETIC)
                            .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
                            .map(|(m, _)| m.as_str())
                            .or_else(|| f["model"].as_str())
                            .unwrap_or_default();
                        if let Some(eff) = effort_of(run.effort.as_deref(), ext_model) {
                            x["effort"] = json!(eff);
                        }
                        if let Some(settled) = run.settled_usd_micros {
                            x["settled_usd_micros"] = json!(settled);
                        }
                        let rid = format!("measure-{base}-x-{}", hex16(&x));
                        match store::unit_action(s, st, &actor, "extend_session", rid, x) {
                            Ok(a) if a.outcome == "applied" => {
                                t.extended += 1;
                                extended = true;
                                changed.insert(k.clone());
                            }
                            Ok(_) => {}
                            Err(_) => *t.failed.entry("extend_session".into()).or_default() += 1,
                        }
                    }
                }
                id("run", k)
            }
            None => {
                // A running stage record with no run in the store is held back until it ends or
                // reaches `MAX_TIMEOUT` after its start (R5, R6).
                if let Some(st) = stage
                    && st.state == "running"
                    && !running_past_bound(st, now)
                {
                    continue;
                }
                let Some(run) = mine.as_ref().filter(|r| !r.messages.is_empty()) else {
                    continue;
                };
                // The model of most messages but `<synthetic>`, the lines a code-mode script produces (R5); then the
                // smallest name; `<synthetic>` only for a run with no other model.
                let most = |real: bool| {
                    run.models
                        .iter()
                        .filter(|(m, _)| !real || m.as_str() != SYNTHETIC)
                        .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
                        .map(|(m, _)| m.clone())
                };
                let model = most(true)
                    .or_else(|| most(false))
                    .unwrap_or_else(|| "unknown".to_owned());
                let first = run.started_at.clone().unwrap_or_else(|| {
                    run.messages
                        .iter()
                        .map(|(ts, _)| second(ts))
                        .min()
                        .unwrap_or_default()
                });
                let last = run.ended_at.clone().unwrap_or_else(|| {
                    run.messages
                        .iter()
                        .map(|(ts, _)| second(ts))
                        .max()
                        .unwrap_or_default()
                });
                let mut x = json!({"session": cut(&run.session, 200), "role": cut(&run.role, 40),
                    "runtime": cut(runtime, 40), "model": cut(&model, 80), "started_at": first, "ended_at": last,
                    "host": id("host", "local")});
                // Emit each *_tokens param IFF Some(v); never fabricate 0 for unmeasured fields.
                let tok_fields: NullableTokens = if let Some(nt) = run.nullable_tokens {
                    nt
                } else if run.has_tokens {
                    let mut acc: NullableTokens = [None; 4];
                    for (_, tok) in &run.messages {
                        acc[0] = merge_opt_sum(acc[0], tok[0]);
                        acc[1] = merge_opt_sum(acc[1], tok[1]);
                        acc[2] = merge_opt_sum(acc[2], tok[2]);
                        let cw = merge_opt_sum(tok[3], tok[4]);
                        acc[3] = merge_opt_sum(acc[3], cw);
                    }
                    acc
                } else {
                    [None; 4]
                };
                for (name, val) in [
                    ("input_tokens", tok_fields[0]),
                    ("output_tokens", tok_fields[1]),
                    ("cache_read_tokens", tok_fields[2]),
                    ("cache_write_tokens", tok_fields[3]),
                ] {
                    if let Some(v) = val {
                        x[name] = json!(v);
                    }
                }
                if !run.account.is_empty() {
                    x["account"] = json!(cut(&run.account, 200));
                    x["uses"] = id("account", &run.account);
                }
                if file_path(&record) && run.stage_read {
                    x["record"] = json!(record);
                }
                if let Some(st) = stage
                    && run.stage_read
                    && st.state != "running"
                {
                    if !st.state.is_empty() {
                        x["end_state"] = json!(cut(&st.state, 40));
                    }
                    if let (Some(start), Some(end)) =
                        (parse_rfc3339(&st.start), parse_rfc3339(&st.end))
                        && let Ok(secs) = i64::try_from(end.saturating_sub(start))
                    {
                        x["duration_seconds"] = json!(secs);
                    }
                } else if !stage.is_some_and(|st| run.stage_read && st.state == "running") {
                    if let Some(es) = run.end_state.as_deref().filter(|s| !s.is_empty()) {
                        x["end_state"] = json!(cut(es, 40));
                    }
                    let dur = run.duration_seconds.or_else(|| {
                        let start = parse_rfc3339(&first)?;
                        let end = parse_rfc3339(&last)?;
                        i64::try_from(end.saturating_sub(start)).ok()
                    });
                    if let Some(secs) = dur {
                        x["duration_seconds"] = json!(secs);
                    }
                }
                if let Some(eff) = effort_of(run.effort.as_deref(), &model) {
                    x["effort"] = json!(eff);
                }
                if let Some(settled) = run.settled_usd_micros {
                    x["settled_usd_micros"] = json!(settled);
                }
                if let Some(tid) = run.trace_id.as_deref().filter(|s| !s.is_empty()) {
                    x["trace_id"] = json!(cut(tid, 128));
                }
                if let Some(i) =
                    (run.lead_of.clone()).or_else(|| intent_of(&intents, &run.cwd, &run.session))
                {
                    x["intent"] = id("intent", &i);
                }
                let rid = if run.is_batch {
                    format!("measure-batch-{base}")
                } else {
                    format!("measure-{base}")
                };
                match store::unit_action(s, st, &actor, "record_session", rid, x) {
                    Ok(a) => match a.made("run") {
                        Some(made) => {
                            t.recorded += u64::from(a.outcome == "applied");
                            made.clone()
                        }
                        None => {
                            *t.failed.entry("record_session".into()).or_default() += 1;
                            continue;
                        }
                    },
                    Err(_) => {
                        *t.failed.entry("record_session".into()).or_default() += 1;
                        continue;
                    }
                }
            }
        };
        // Protect existing measured spend/days from being overwritten by a non-native sidecar
        // when the native transcript is absent (preserving multi-day native entries even if totals match).
        if let Some((_, f)) = existing
            && let Some(run) = mine.as_ref()
            && !run.is_native
            && !run.stage_read
        {
            let existing_has_tokens = [
                "input_tokens",
                "output_tokens",
                "cache_read_tokens",
                "cache_write_tokens",
            ]
            .iter()
            .any(|name| f.get(*name).and_then(Value::as_u64).is_some());
            let existing_has_measured_days = f["days"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|d| d["day"].as_str().is_some_and(|d| d >= o.since.as_str()))
                .any(|d| {
                    d["usd_micros"].as_i64().unwrap_or(0) > 0
                        || d["messages"].as_u64().unwrap_or(0) > 0
                });
            if !extended && (existing_has_tokens || existing_has_measured_days) {
                continue;
            }
        }
        // The days: the stored entries before `--since`'s day kept, those from it on the pass's.
        let mut entries: Vec<Value> = existing
            .and_then(|(_, f)| f["days"].as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter(|d| d["day"].as_str().is_some_and(|d| d < o.since.as_str()))
            .collect();
        entries.extend(days.iter().map(|(day, d)| day_value(day, d)));
        entries.sort_by(|a, b| a["day"].as_str().cmp(&b["day"].as_str()));
        let refusals: u64 = entries
            .iter()
            .map(|d| d["refusals"].as_u64().unwrap_or(0))
            .sum();
        let x = json!({"run": target, "days": entries, "refusals": refusals});
        let rid = format!("measure-{base}-{}", hex16(&x));
        match store::unit_action(s, st, &actor, "measure_run", rid, x) {
            Ok(a) if a.outcome == "applied" => {
                t.measured += 1;
                if let Some((k, _)) = existing {
                    changed.insert(k.clone());
                }
            }
            Ok(_) => {}
            Err(_) => *t.failed.entry("measure_run".into()).or_default() += 1,
        }
    }
    if !p.unpriced_models.is_empty() {
        let _ = writeln!(
            std::io::stderr(),
            "measure: unpriced_models: {}",
            serde_json::to_string(&p.unpriced_models).unwrap_or_default()
        );
    }
    let unchanged = found_keys.iter().filter(|k| !changed.contains(*k)).count();
    let line = json!({"at": utc(now), "since": o.since,
        "files": {"read": files, "cached": cached, "skipped_academy": skipped, "unreadable_lines": unreadable,
            "agy_read": agy_read, "agy_missing": agy_missing, "agy_unreadable": agy_unreadable},
        "skipped_route": p.skipped_route.len(),
        "unpriced_models": p.unpriced_models,
        "runs": {"recorded": t.recorded, "extended": t.extended, "measured": t.measured, "unchanged": unchanged},
        "records": {"closed": records_closed, "left": records_left},
        "failed": t.failed});
    let status = if t.failed.is_empty() { 0 } else { 3 };
    Ok((line, status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn tmp_dir(tag: &str) -> PathBuf {
        let pid = std::process::id();
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ap-measure-cache-{tag}-{pid}-{ns}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn set_mtime(path: &Path, secs: u64) {
        let stamp = format!("@{secs}");
        let st = std::process::Command::new("touch")
            .args(["-d", &stamp])
            .arg(path)
            .status()
            .unwrap();
        assert!(st.success(), "touch failed on {}", path.display());
    }

    #[test]
    fn read_sessions_streams_and_moves_cache_without_format_change() {
        let dir = tmp_dir("stream-move");
        let cache = dir.join("sessions-cache.json");
        let f1 = dir.join("a.jsonl");
        let f2 = dir.join("b.jsonl");
        let f3 = dir.join("c.jsonl");
        let since_epoch = day_start("2026-12-20").unwrap();
        let recent_ts = since_epoch + 3_600;
        let old_ts = since_epoch - 3_600;
        let assistant = |sid: &str, mid: &str, ts: &str| {
            json!({
                "type": "assistant",
                "sessionId": sid,
                "timestamp": ts,
                "cwd": "/root/workspace/work/task",
                "message": {
                    "id": mid,
                    "model": "claude-opus-5-5",
                    "usage": {"input_tokens": 100, "output_tokens": 10},
                    "content": [{"type": "tool_use", "id": format!("u-{mid}"), "name": "Read", "input": {}}]
                }
            })
            .to_string()
        };
        let mut f1_bytes = assistant("s1", "m1", "2026-12-20T01:00:00Z").into_bytes();
        f1_bytes.push(b'\n');
        f1_bytes.extend_from_slice(b"\xff\xfe invalid utf8\n");
        std::fs::write(&f1, &f1_bytes).unwrap();
        set_mtime(&f1, recent_ts);

        std::fs::write(
            &f2,
            format!("{}\n", assistant("s2", "m2", "2026-12-19T01:00:00Z")),
        )
        .unwrap();
        set_mtime(&f2, old_ts);

        std::fs::write(
            &f3,
            format!("{}\n", assistant("s3", "m3", "2026-12-20T02:00:00Z")),
        )
        .unwrap();
        set_mtime(&f3, recent_ts);

        let clis = DomainClis::new();
        let files = vec![
            (f1.clone(), "acc-a".to_owned()),
            (f2.clone(), "acc-a".to_owned()),
            (f3.clone(), "acc-a".to_owned()),
        ];

        // Cold pass writes version-3 cache and counts the invalid UTF-8 line.
        let r1 = read_sessions(&files, since_epoch, "2026-12-20", Some(&cache), &clis, "d0");
        assert_eq!(r1.files, 3);
        assert_eq!(r1.cached, 0);
        assert_eq!(r1.unreadable, 1);
        assert_eq!(r1.messages.len(), 2);
        assert!(r1.messages.contains_key("m1"));
        assert!(r1.messages.contains_key("m3"));
        assert!(r1.start.contains_key("s2"));
        let saved: Value = serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        assert_eq!(saved["version"], CACHE_VERSION);
        assert_eq!(saved["files"].as_object().unwrap().len(), 3);

        // Warm pass hits all 3 entries and produces identical aggregates.
        let r2 = read_sessions(&files, since_epoch, "2026-12-20", Some(&cache), &clis, "d0");
        assert_eq!(r2.files, 3);
        assert_eq!(r2.cached, 3);
        assert_eq!(r2.unreadable, 1);
        assert_eq!(r2.messages.len(), 2);
        assert_eq!(r2.calls.len(), r1.calls.len());
        assert_eq!(r2.start, r1.start);

        // Removing f3 from input drops its stale entry and rewrites the cache.
        let remaining = vec![
            (f1.clone(), "acc-a".to_owned()),
            (f2.clone(), "acc-a".to_owned()),
        ];
        let r3 = read_sessions(
            &remaining,
            since_epoch,
            "2026-12-20",
            Some(&cache),
            &clis,
            "d0",
        );
        assert_eq!(r3.files, 2);
        assert_eq!(r3.cached, 2);
        assert_eq!(r3.messages.len(), 1);
        assert!(r3.messages.contains_key("m1"));
        let pruned: Value = serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        assert_eq!(pruned["files"].as_object().unwrap().len(), 2);

        // Cache-less mode matches cached output directly without creating a file.
        let r4 = read_sessions(&remaining, since_epoch, "2026-12-20", None, &clis, "d0");
        assert_eq!(r4.files, 2);
        assert_eq!(r4.cached, 0);
        assert_eq!(r4.unreadable, 1);
        assert_eq!(r4.messages.len(), 1);
        assert_eq!(r4.start, r3.start);

        // Updating a file's mtime replaces the stale entry without keeping duplicate keys.
        std::fs::write(
            &f1,
            format!("{}\n", assistant("s1", "m1b", "2026-12-20T03:00:00Z")),
        )
        .unwrap();
        set_mtime(&f1, recent_ts + 10);
        let r5 = read_sessions(
            &remaining,
            since_epoch,
            "2026-12-20",
            Some(&cache),
            &clis,
            "d0",
        );
        assert_eq!(r5.cached, 1);
        assert_eq!(r5.unreadable, 0);
        assert!(r5.messages.contains_key("m1b"));
        assert!(!r5.messages.contains_key("m1"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_sessions_merges_in_files_order() {
        let dir = tmp_dir("merge-order");
        let cache = dir.join("sessions-cache.json");
        let f_z = dir.join("z.jsonl");
        let f_a = dir.join("a.jsonl");
        let since_epoch = day_start("2026-12-20").unwrap();
        let recent_ts = since_epoch + 3_600;
        let record = |mid: &str, tool_name: &str, ts: &str, result_ts: &str| {
            let a = json!({
                "type": "assistant",
                "sessionId": "s1",
                "timestamp": ts,
                "cwd": "/root/workspace/work/task",
                "message": {
                    "id": mid,
                    "model": "claude-opus-5-5",
                    "usage": {"input_tokens": 100, "output_tokens": 10},
                    "content": [{
                        "type": "tool_use",
                        "id": "u-shared",
                        "name": tool_name,
                        "input": {}
                    }]
                }
            });
            let u = json!({
                "type": "user",
                "sessionId": "s1",
                "timestamp": result_ts,
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "u-shared",
                        "content": ""
                    }]
                }
            });
            format!("{a}\n{u}\n")
        };
        std::fs::write(
            &f_z,
            record(
                "m-z",
                "Read",
                "2026-12-20T02:00:00Z",
                "2026-12-20T02:00:01Z",
            ),
        )
        .unwrap();
        set_mtime(&f_z, recent_ts);
        std::fs::write(
            &f_a,
            record(
                "m-a",
                "Write",
                "2026-12-20T01:00:00Z",
                "2026-12-20T01:00:01Z",
            ),
        )
        .unwrap();
        set_mtime(&f_a, recent_ts);

        let clis = DomainClis::new();
        // `z.jsonl` sorts after `a.jsonl` by path name but appears first in `files`.
        let files = vec![
            (f_z.clone(), "acc-z".to_owned()),
            (f_a.clone(), "acc-a".to_owned()),
        ];

        let check_first = |r: &Read| {
            assert_eq!(r.files, 2);
            assert_eq!(r.account.get("s1").map(String::as_str), Some("acc-z"));
            let call = &r.calls["u-shared"];
            assert_eq!(call.name, "Read");
            assert_eq!(call.ts, "2026-12-20T02:00:00Z");
            assert_eq!(call.message.as_deref(), Some("m-z"));
            assert_eq!(call.session, "s1");
            assert_eq!(r.shown["u-shared"].ts, "2026-12-20T02:00:01Z");
        };

        let r_none = read_sessions(&files, since_epoch, "2026-12-20", None, &clis, "d0");
        assert_eq!(r_none.cached, 0);
        check_first(&r_none);

        let r_cold = read_sessions(&files, since_epoch, "2026-12-20", Some(&cache), &clis, "d0");
        assert_eq!(r_cold.cached, 0);
        check_first(&r_cold);
        assert_eq!(r_cold.account, r_none.account);
        assert_eq!(r_cold.start, r_none.start);
        assert_eq!(r_cold.first_cwd, r_none.first_cwd);
        assert_eq!(r_cold.unreadable, r_none.unreadable);
        assert_eq!(r_cold.messages.len(), r_none.messages.len());
        assert_eq!(r_cold.calls.len(), r_none.calls.len());
        assert_eq!(r_cold.shown.len(), r_none.shown.len());

        let r_warm = read_sessions(&files, since_epoch, "2026-12-20", Some(&cache), &clis, "d0");
        assert_eq!(r_warm.cached, 2);
        check_first(&r_warm);
        assert_eq!(r_warm.account, r_none.account);
        assert_eq!(r_warm.start, r_none.start);
        assert_eq!(r_warm.first_cwd, r_none.first_cwd);
        assert_eq!(r_warm.unreadable, r_none.unreadable);
        assert_eq!(r_warm.messages.len(), r_none.messages.len());
        assert_eq!(r_warm.calls.len(), r_none.calls.len());
        assert_eq!(r_warm.shown.len(), r_none.shown.len());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_changed_between_stat_and_read_is_kept_without_close_candidate() {
        let stamp_open = crate::run::FileStamp {
            mtime_sec: 1_700_000_000,
            mtime_nsec: 100,
            size: 120,
            ino: 42,
        };
        let bytes = br#"{"runtime":"codex","model":"gpt-5","session":"s-race","role":"implementer","state":"running","start":"2026-11-20T10:00:00Z","tokens":{"input":11,"output":7}}"#;
        let path = Path::new("/tmp/race.md.run.json");

        let unstable = stage_from_bytes(path, true, stamp_open, false, bytes)
            .expect("stage read with mismatched stamp must be kept");
        assert_eq!(unstable.session, "s-race");
        assert_eq!(unstable.runtime, "codex");
        assert_eq!(unstable.state, "running");
        assert_eq!(unstable.tokens, [11, 7, 0, 0, 0]);
        assert!(unstable.raw.is_none());
        assert!(unstable.first_stamp.is_none());

        let stable = stage_from_bytes(path, true, stamp_open, true, bytes)
            .expect("stage read with matching stamp must be kept");
        assert!(stable.raw.is_some());
        assert_eq!(stable.first_stamp, Some(stamp_open));
    }
}
