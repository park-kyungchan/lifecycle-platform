//! `ap unit review`: a unit's page (kind `page`) or an intent's plan (kind `plan`) reviewed by a fresh
//! session as one stage of `ap run`, the review recorded with `start_unit_review` and
//! `close_unit_review` (`specs/ap/unit-review.md`).
use super::object::{self, clone_of};
use super::render::{self, Role};
use crate::host::{Failure, Host, System, digest, error, fail};
use crate::status::quota::{self, SelectedRoute, select_judged_route_with_snapshot};
use crate::store::work::{self, Id, actions, objects, properties, values};
use crate::store::{self, Actor, Found, at, bad, only, shaped, sized};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
};

const PLAN_REVIEWER: &str = include_str!("frames/plan-reviewer.md");
const REPAIR_LOOK: &str = include_str!("frames/repair-look.md");
/// The frame of a plan look after a repair look, which replaces `repair-look.md` for it (R14, R24).
const PLAN_REPAIR: &str = include_str!("frames/plan-repair.md");
/// The kinds of `plan-reviewer.md`: an earlier one of them reported open keeps a plan repair look `repair`.
const PLAN_KINDS: [&str; 4] = [
    "unreached_criterion",
    "dependency",
    "conflict",
    "unguarded_effect",
];
/// The kinds a new finding of a plan repair look is blocking with (R24).
const ALWAYS_BLOCKING: [&str; 4] = ["credential", "private_data", "irreversible", "criteria"];
const EARLIER: &str =
    "## Earlier reports (claims of earlier reviewers; check them, do not trust them)";
const CYCLE: &str = "These units depend on each other in a cycle:";
const MEMBERS: &str = "request_id agent session unit intent task reviewer resume earlier timeout_seconds again user_request wave";
const REVIEWER: [&str; 8] = [
    "runtime",
    "model",
    "effort",
    "account",
    "next_accounts",
    "permission_mode",
    "compact_window",
    "compact_percent",
];
const DIRECTORY: &str = "/var/lib/agent-platform/reviews";
const TIMEOUT: u64 = 7200;
/// Hard review convergence cap: at most 3 closed `accept`/`repair` reviews per unit unless
/// `again` is given with a changed `plan_digest` or a routed `user_request` (R34).
pub const MAX_REVIEW_ROUNDS: usize = 3;
/// The states `systemctl is-active` answers while something of a unit may live.
const ALIVE: [&str; 5] = [
    "active",
    "activating",
    "deactivating",
    "reloading",
    "refreshing",
];

/// A refusal (R1): `after` the last action this call applied, `reviews` the list as last read.
#[derive(Debug)]
pub struct Refusal {
    pub code: String,
    pub field: String,
    pub detail: Value,
    pub after: Option<&'static str>,
    pub unit: Option<String>,
    pub intent: Option<String>,
    pub reviews: Value,
}
/// What a call did so far: what it applied, the list it read, the prompt file it wrote.
#[derive(Default)]
struct Trace {
    after: Option<&'static str>,
    reviews: Value,
    prompt: Option<PathBuf>,
    /// The start was sent and gave no answer: it may have been applied, the prompt stays.
    sent: bool,
}
/// The subject of one call and where its files are.
struct Look<'a> {
    store: Option<&'a str>,
    rid: &'a str,
    actor: Actor<'a>,
    page: bool,
    key: &'a str,
    dir: PathBuf,
}
impl Look<'_> {
    fn review_kind(&self) -> values::ReviewKind {
        if self.page {
            values::ReviewKind::Page
        } else {
            values::ReviewKind::Plan
        }
    }
    fn kind(&self) -> &'static str {
        self.review_kind().as_str()
    }
    fn member(&self) -> &'static str {
        if self.page { "unit" } else { "intent" }
    }
    /// A review of this subject and kind.
    fn of(&self, v: &Value) -> bool {
        v["kind"] == self.kind() && v[self.member()]["native_key"] == self.key
    }
    fn work(&self, k: &str) -> PathBuf {
        self.dir.join("work").join(k)
    }
    /// The scratch directory of the look of review `k` under `limits` (R13).
    fn scratch(&self, k: &str) -> PathBuf {
        self.dir.join("scratch").join(k)
    }
    fn out(&self, k: &str) -> String {
        self.dir
            .join(format!("{k}.md"))
            .to_string_lossy()
            .into_owned()
    }
}
/// How a review closes (R14, R19).
struct Ending {
    verdict: &'static str,
    /// The verdict of the report's first line, when the close read another one (R14).
    stated: Option<&'static str>,
    cause: Option<String>,
    report: Option<String>,
    sha: Option<String>,
    session: String,
    account: Option<String>,
}

/// A key the verb takes (R2): 1 to 80 ASCII letters, digits and `-`.
pub(super) fn key_ok(k: &str) -> bool {
    (1..=80).contains(&k.len()) && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}
fn key<'a>(v: &'a Value, field: &str) -> Result<&'a str, Failure> {
    v.as_str().filter(|k| key_ok(k)).ok_or_else(|| bad(field))
}
/// The arguments after `review`: none, or `--store <absolute path>` (R1).
pub fn arguments(argv: &[OsString]) -> Result<Option<String>, Failure> {
    let usage = || error("usage", "args");
    match argv {
        [] => Ok(None),
        [flag, path] if flag == "--store" => {
            let path = path.to_str().filter(|p| p.starts_with('/'));
            Ok(Some(path.ok_or_else(usage)?.to_owned()))
        }
        _ => Err(usage()),
    }
}
pub fn cli(argv: &[OsString]) -> ExitCode {
    let refused = |f: Failure| {
        Box::new(Refusal {
            code: f.code.into(),
            field: f.field,
            detail: f.detail,
            after: None,
            unit: None,
            intent: None,
            reviews: Value::Null,
        })
    };
    let result = match arguments(argv) {
        Ok(store) => object::request()
            .map_err(refused)
            .and_then(|r| execute(&mut Host, store.as_deref(), &r)),
        // The key forms, read beside the request form (R32).
        Err(_) => key_form(&mut Host, argv),
    };
    let (written, status) = match result {
        Ok((v, status)) => (writeln!(std::io::stdout(), "{v}"), status),
        Err(e) => {
            let v = json!({"error": {"code": e.code, "field": e.field, "detail": e.detail,
                "after": e.after, "unit": e.unit, "intent": e.intent, "reviews": e.reviews}});
            (writeln!(std::io::stderr(), "{v}"), 2)
        }
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}
/// `ap unit review <key>` and `ap unit review --intent <intent>`, each with `--store`, `--session` and
/// `--agent` in any order (R32): a new look of the request the words stand for, whose `resume` or
/// `earlier` the call chooses itself from the list of reviews; no standard input is read.
pub fn key_form(s: &mut impl System, argv: &[OsString]) -> Result<(Value, u8), Box<Refusal>> {
    let refused = |f: Failure| {
        Box::new(Refusal {
            code: f.code.into(),
            field: f.field,
            detail: f.detail,
            after: None,
            unit: None,
            intent: None,
            reviews: Value::Null,
        })
    };
    let form = super::key_arguments(argv, &["intent", "again", "user-request"]).map_err(refused)?;
    let (member, subject) = match (&form.key, form.named.get("intent")) {
        (Some(key), None) => ("unit", key),
        (None, Some(intent)) => ("intent", intent),
        _ => return Err(refused(error("usage", "args"))),
    };
    let mut r = form.request(s).map_err(refused)?;
    r[member] = json!(subject);
    // `--again <reason>` stands for the member `again` (R33), for both subjects.
    if let Some(again) = form.named.get("again") {
        r["again"] = json!(again);
    }
    // `--user-request <key>` stands for the member `user_request` (R34).
    if let Some(user_request) = form.named.get("user-request") {
        r["user_request"] = json!(user_request);
    }
    look(s, form.store.as_deref(), &r, "lead", History::Latest)
}
/// One call: the answer and its exit (0 `accept` or `repair`, 3 `abandoned`), or the refusal.
pub fn execute(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
) -> Result<(Value, u8), Box<Refusal>> {
    execute_as(s, store, r, "lead")
}
/// One call whose applies claim `claim`: `lead` for `ap unit review`, `dispatch` for the look of `ap unit write`.
pub fn execute_as(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
    claim: &str,
) -> Result<(Value, u8), Box<Refusal>> {
    look(s, store, r, claim, History::Request)
}
pub(super) fn for_writer(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
    prior_repair: Option<&str>,
) -> Result<(Value, u8), Box<Refusal>> {
    let history = prior_repair.map_or(History::Request, History::AfterRepair);
    look(s, store, r, "dispatch", history)
}

enum History<'a> {
    Request,
    Latest,
    AfterRepair(&'a str),
}

fn look(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
    claim: &str,
    history: History<'_>,
) -> Result<(Value, u8), Box<Refusal>> {
    let mut trace = Trace::default();
    let result = call(s, store, r, (claim, history), &mut trace);
    result.map_err(|f| {
        // A call refused before its start removes the prompt it wrote (R5).
        if let (None, false, Some(p)) = (trace.after, trace.sent, &trace.prompt) {
            let _ = std::fs::remove_file(p);
        }
        let named = |k: &str| r[k].as_str().map(str::to_owned);
        Box::new(Refusal {
            code: store::code(&f),
            field: f.field,
            detail: f.detail,
            after: trace.after,
            unit: named("unit"),
            intent: named("intent"),
            reviews: trace.reviews,
        })
    })
}
fn call(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
    (claim, history): (&str, History<'_>),
    trace: &mut Trace,
) -> Result<(Value, u8), Failure> {
    if !r.is_object() {
        return Err(bad("stdin"));
    }
    let ending = ["abandon", "finish"]
        .into_iter()
        .find(|k| r.get(*k).is_some());
    only(
        r,
        match ending {
            Some("abandon") => "request_id agent session unit intent abandon discard",
            Some(_) => "request_id agent session unit intent finish",
            None => MEMBERS,
        },
        "",
    )?;
    let rid = shaped(r, "request_id", 44, "._-")?;
    let actor = Actor {
        agent: shaped(r, "agent", 64, "._:-")?,
        session: shaped(r, "session", 64, "._:-")?,
        role: claim,
    };
    let (page, subject) = match (r.get("unit"), r.get("intent")) {
        (Some(u), None) => (true, key(u, "unit")?),
        (None, Some(i)) => (false, key(i, "intent")?),
        _ => return Err(bad("intent")),
    };
    // A wave scopes a look at a plan only (R26).
    if page && r.get("wave").is_some() {
        return Err(bad("wave"));
    }
    let mut new = None;
    if let Some(which) = ending {
        key(&r[which], which)?;
        if !r.get("discard").is_none_or(Value::is_boolean) {
            return Err(bad("discard"));
        }
    } else {
        new = Some(New {
            history,
            ..request(r)?
        });
    }
    if object::lead_in_environment(s) {
        return Err(error("role_in_environment", "ONT_ROLE"));
    }
    let reviews = policy(s)?;
    let dir = reviews.get("directory").and_then(Value::as_str);
    let look = Look {
        store,
        rid,
        actor,
        page,
        key: subject,
        dir: PathBuf::from(dir.unwrap_or(DIRECTORY)),
    };
    match (ending, new) {
        (Some(which), _) => {
            let k = r[which].as_str().unwrap_or_default();
            ended(s, &look, which, k, r["discard"] == true, trace)
        }
        (None, Some(new)) => look_at(s, &look, new, &reviews, trace),
        (None, None) => Err(bad("stdin")),
    }
}
/// The members of a new look, checked before any call (R2 to R4, R8, R9, R33).
struct New<'a> {
    task: Option<&'a str>,
    reviewer: Map<String, Value>,
    resume: Option<&'a str>,
    earlier: Vec<&'a str>,
    timeout: u64,
    history: History<'a>,
    /// Why the caller looks again at a digest that has a closed review (R33): one line of 1 to 600 bytes.
    again: Option<&'a str>,
    /// A routed user request key that lets a look past the cap (R34).
    user_request: Option<&'a str>,
    /// The wave of the intent whose design record, or its section, a look at a plan reads (R26).
    wave: Option<&'a str>,
}
fn request(r: &Value) -> Result<New<'_>, Failure> {
    let task = r.get("task").map(|t| sized(t, "task", 512)).transpose()?;
    let reviewer = match r.get("reviewer") {
        None => Map::new(),
        Some(v) => {
            only(v, &REVIEWER.join(" "), "reviewer.")?;
            v.as_object().cloned().unwrap_or_default()
        }
    };
    if let Some(runtime) = reviewer.get("runtime")
        && !matches!(runtime.as_str(), Some("claude" | "agy" | "codex"))
    {
        return Err(bad("reviewer.runtime"));
    }
    let resume = r.get("resume").map(|v| key(v, "resume")).transpose()?;
    let earlier = match r.get("earlier") {
        None => vec![],
        Some(v) => {
            let list = v.as_array().filter(|l| (1..=5).contains(&l.len()));
            let list = list.ok_or_else(|| bad("earlier"))?;
            list.iter()
                .map(|k| key(k, "earlier"))
                .collect::<Result<_, _>>()?
        }
    };
    if resume.is_some() && !earlier.is_empty() {
        return Err(bad("earlier"));
    }
    if resume.is_some() && reviewer.contains_key("next_accounts") {
        return Err(bad("reviewer.next_accounts"));
    }
    let again = r.get("again").map(|v| sized(v, "again", 600)).transpose()?;
    if again.is_some_and(|a| a.contains(['\n', '\r'])) {
        return Err(bad("again"));
    }
    let user_request = r
        .get("user_request")
        .map(|v| key(v, "user_request"))
        .transpose()?;
    let wave = r.get("wave").map(|v| key(v, "wave")).transpose()?;
    let timeout = match r.get("timeout_seconds") {
        None => TIMEOUT,
        Some(v) => v
            .as_u64()
            .filter(|t| (1..=86_400).contains(t))
            .ok_or_else(|| bad("timeout_seconds"))?,
    };
    Ok(New {
        task,
        reviewer,
        resume,
        earlier,
        timeout,
        history: History::Request,
        again,
        user_request,
        wave,
    })
}
/// The accounts of the first key present among `<runtime>/reviewer`, `<runtime>/<model>` and
/// `<runtime>` of the policy's `accounts` (`specs/ap/policy.md` R6), or None when no key is.
fn mapped(policy: &Value, runtime: &str, model: &str) -> Result<Option<Vec<String>>, Failure> {
    let accounts = &policy["accounts"];
    let keys = [
        format!("{runtime}/reviewer"),
        format!("{runtime}/{model}"),
        runtime.to_owned(),
    ];
    let Some(key) = keys.iter().find(|k| accounts.get(k.as_str()).is_some()) else {
        return Ok(None);
    };
    let list = accounts[key.as_str()]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let paths: Vec<String> = list
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if paths.is_empty() || paths.len() > 5 || paths.len() != list.len() {
        return Err(invalid(&format!("accounts.{key}"), "is not 1 to 5 paths"));
    }
    Ok(Some(paths))
}

/// The runtimes a page look must not run on, with `routing.cross_family` (`specs/ap/policy.md` R22): the policy's
/// writer tiers and every writer stage of the page as it ran (`<writer.directory>/<unit>/<n>.amend.json.run.json`,
/// a quota route may have moved it). None for a plan look or without the member.
fn writer_runtimes(policy: &Value, look: &Look) -> Vec<String> {
    let mut list: Vec<String> = vec![];
    if !look.page || !crate::unit::routing::cross_family(policy) {
        return list;
    }
    let mut add = |r: Option<&str>| {
        if let Some(r) = r
            && !list.iter().any(|x| x == r)
        {
            list.push(r.to_owned());
        }
    };
    let w = &policy["writer"];
    add(Some(w["runtime"].as_str().unwrap_or("claude")));
    add(w.pointer("/small/runtime").and_then(Value::as_str));
    add(w.pointer("/large/runtime").and_then(Value::as_str));
    let dir = w["directory"]
        .as_str()
        .unwrap_or("/var/lib/agent-platform/pages");
    let home = Path::new(dir).join(look.key);
    for e in std::fs::read_dir(&home).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name
            .strip_suffix(".amend.json.run.json")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
        {
            let rec = json_file(&e.path().to_string_lossy());
            add(rec.as_ref().and_then(|r| r["runtime"].as_str()));
        }
    }
    list
}
/// The last writer stage of `look`'s unit whose run record
/// (`<writer.directory>/<unit>/<n>.amend.json.run.json`, sorted numerically by `<n>`) holds a
/// nonempty `run_object.key`, and its model family (R35); `None` for a plan look or when no such
/// record exists.
fn writer_author(
    policy: &Value,
    look: &Look,
) -> Option<(Id<objects::Run>, Option<values::ModelFamily>)> {
    if !look.page {
        return None;
    }
    let dir = policy["writer"]["directory"]
        .as_str()
        .unwrap_or("/var/lib/agent-platform/pages");
    let home = Path::new(dir).join(look.key);
    let mut records: Vec<(u64, Value)> = vec![];
    for e in std::fs::read_dir(&home).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(n) = name.strip_suffix(".amend.json.run.json").and_then(|n| {
            (!n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
                .then(|| n.parse::<u64>().ok())?
        }) else {
            continue;
        };
        if let Some(rec) = json_file(&e.path().to_string_lossy()) {
            records.push((n, rec));
        }
    }
    records.sort_by_key(|(n, _)| *n);
    records.into_iter().rev().find_map(|(_, rec)| {
        let key = rec["run_object"]["key"]
            .as_str()
            .filter(|k| !k.is_empty())?;
        let family = rec["model"]
            .as_str()
            .and_then(crate::review::family_of)
            .and_then(values::ModelFamily::parse);
        Some((Id::new(key), family))
    })
}

/// Reflect a changed quota route in the stage. A move to AGY or Codex needs its permission mode; a move to Claude
/// runs in `auto` (`--dangerously-skip-permissions` is refused as root).
fn apply_route(
    stage: &mut Map<String, Value>,
    requested: &SelectedRoute,
    selected: &SelectedRoute,
) {
    if selected == requested || selected.accounts.is_empty() {
        return;
    }
    stage.insert("runtime".into(), json!(selected.runtime));
    stage.insert("model".into(), json!(selected.model));
    stage.insert("effort".into(), json!(selected.effort));
    stage.insert("account".into(), json!(selected.accounts[0]));
    if selected.runtime != requested.runtime {
        let mode = if selected.runtime == "claude" {
            "auto"
        } else {
            "bypassPermissions"
        };
        stage.insert("permission_mode".into(), json!(mode));
    }
    if selected.runtime == "claude" && selected.accounts.len() > 1 {
        stage.insert("next_accounts".into(), json!(&selected.accounts[1..]));
    } else {
        stage.remove("next_accounts");
    }
}
fn invalid(member: &str, why: &str) -> Failure {
    fail("policy_invalid", "policy", json!(format!("{member} {why}")))
}
/// The member `reviews` of the host's policy file, each member checked (R4, R5); empty without a
/// file or without the member.
pub(crate) fn policy(s: &impl System) -> Result<Map<String, Value>, Failure> {
    let Some(file) = s.policy_file() else {
        return Ok(Map::new());
    };
    let Some(path) = file.to_str() else {
        let missing =
            std::fs::metadata(&file).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        return match missing {
            true => Ok(Map::new()),
            false => Err(invalid("file", "path is not valid UTF-8")),
        };
    };
    let bytes = match s.read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(_) => return Err(invalid("file", "is unreadable")),
    };
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| invalid("file", "is not JSON"))?;
    let v = v.as_object();
    let v = v.ok_or_else(|| invalid("file", "is not one JSON object"))?;
    let reviews = match v.get("reviews") {
        None => return Ok(Map::new()),
        Some(r) => r
            .as_object()
            .ok_or_else(|| invalid("reviews", "is not an object"))?,
    };
    for (k, v) in reviews {
        let word = v.as_str().filter(|w| !w.is_empty());
        let ok = match k.as_str() {
            "runtime" | "model" | "effort" | "permission_mode" | "task" => word.is_some(),
            "account" => word.is_some_and(|p| Path::new(p).is_absolute() && !p.contains('\0')),
            "compact_window" => v
                .as_u64()
                .is_some_and(|n| (100_000..=1_000_000).contains(&n)),
            "compact_percent" => v.as_u64().is_some_and(|n| (1..=100).contains(&n)),
            // The accounts a Claude look moves to when the first is cut (R4): 1 to 4 paths.
            "next_accounts" => v.as_array().is_some_and(|l| {
                (1..=4).contains(&l.len())
                    && l.iter().all(|p| {
                        p.as_str()
                            .is_some_and(|p| Path::new(p).is_absolute() && !p.contains('\0'))
                    })
            }),
            "models" => v.as_array().is_some_and(|l| {
                (1..=64).contains(&l.len())
                    && l.iter().all(|m| m.as_str().is_some_and(|m| !m.is_empty()))
            }),
            "directory" => word.is_some_and(|d| {
                d.starts_with('/')
                    && (2..=400).contains(&d.len())
                    && d.bytes().all(|c| (b'!'..=b'~').contains(&c))
            }),
            _ => {
                return Err(invalid(
                    &format!("reviews.{k}"),
                    "is not a member of reviews",
                ));
            }
        };
        if !ok {
            return Err(invalid(&format!("reviews.{k}"), "has the wrong form"));
        }
    }
    Ok(reviews.clone())
}
/// The reviews of this subject and kind by `started_at` (R20).
fn reviews(s: &mut impl System, look: &Look) -> Result<Vec<Found>, Failure> {
    let mut list = vec![];
    if look.page {
        let args = json!({"unit": look.key});
        let keys = at(
            store::view_keys(s, look.store, "reviews_of_unit", args),
            "reviews",
        )?;
        for k in keys {
            if let Some(v) = at(
                store::get_of::<objects::Review>(s, look.store, &k),
                "reviews",
            )? {
                list.push((k, v));
            }
        }
    } else {
        let kind = properties::Review::Kind.name();
        let all = vec![json!({"eq": [kind, values::ReviewKind::Plan.as_str()]})];
        list = at(
            store::search_of::<objects::Review>(s, look.store, all),
            "reviews",
        )?;
    }
    list.retain(|(_, v)| look.of(v));
    let order = |(k, v): &Found| {
        let started = v["started_at"].as_str().map(str::to_owned);
        (started, v["round"].as_u64(), k.clone())
    };
    list.sort_by_key(order);
    Ok(list)
}
fn listing(list: &[Found]) -> Value {
    let one = |(k, v): &Found| {
        json!({"review": k, "head": v["head"], "round": v["round"], "status": v["status"],
            "verdict": v["verdict"]})
    };
    list.iter().map(one).collect()
}
/// The working directory `<directory>/work/<k>` that `cwd` is, compared as path components, for `k`
/// the key of a review of the list (R8).
fn work_of(look: &Look, cwd: &str, list: &[Found]) -> Option<PathBuf> {
    let keys = list.iter().map(|(k, _)| k).filter(|k| key_ok(k));
    keys.map(|k| look.work(k))
        .find(|p| p.components().eq(Path::new(cwd).components()))
}
/// What the key form gives as `resume` and `earlier` (R32): the newest closed review of this subject
/// and kind when a resume of it passes every check of R8 and the admission of `ap run`, its session
/// has looked fewer than three times, and no review of the subject runs; else the newest five closed
/// reviews with a report, in the list's order; else nothing.
fn chosen_history(
    s: &mut impl System,
    look: &Look,
    list: &[Found],
    reviews: &Map<String, Value>,
) -> (Option<String>, Vec<String>) {
    let text_of = |v: &Value, k: &str| v[k].as_str().filter(|t| !t.is_empty()).map(str::to_owned);
    let running = list.iter().any(|(_, v)| v["status"] == "running");
    let newest = list.iter().rev().find(|(_, v)| v["status"] == "closed");
    if let Some((k, v)) = newest.filter(|_| !running)
        && key_ok(k)
        && let (Some(session), Some(report)) = (text_of(v, "session"), text_of(v, "report"))
    {
        let record = format!("{report}.run.json");
        let looks = list
            .iter()
            .filter(|(_, x)| x["session"] == session.as_str())
            .count();
        // The runtime of the look as R8 settles it: the record's, else the policy's, else Claude.
        let rec = json_file(&record);
        let runtime = rec
            .as_ref()
            .and_then(|r| r.get("runtime"))
            .and_then(Value::as_str);
        let runtime = runtime
            .or(reviews.get("runtime").and_then(Value::as_str))
            .unwrap_or("claude")
            .to_owned();
        let cwd = rec.as_ref().and_then(|r| r["cwd"].as_str());
        if looks < 3
            && cwd.is_some_and(|cwd| work_of(look, cwd, list).is_some())
            && crate::run::resume_admitted(s, &record, &runtime)
        {
            return (Some(k.clone()), vec![]);
        }
    }
    let reported: Vec<String> = list
        .iter()
        .filter(|(k, v)| v["status"] == "closed" && text_of(v, "report").is_some() && key_ok(k))
        .map(|(k, _)| k.clone())
        .collect();
    let newest_five = reported[reported.len().saturating_sub(5)..].to_vec();
    (None, newest_five)
}
/// Removes what is at `p` as written: a directory with everything in it, a link as a link (R22).
fn remove_tree(p: &Path) {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => {
            if std::fs::remove_dir_all(p).is_err() {
                object::writable(p);
                let _ = std::fs::remove_dir_all(p);
            }
        }
        Ok(_) => {
            let _ = std::fs::remove_file(p);
        }
        Err(_) => {}
    }
}
fn io(what: &str) -> Failure {
    fail("io_error", "directory", json!(what))
}
/// A JSON object read from `path`, when there is one.
fn json_file(path: &str) -> Option<Value> {
    let v: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    v.is_object().then_some(v)
}

fn inherit_route(stage: &mut Map<String, Value>, record: &Value) {
    for k in ["runtime", "model", "effort", "account"] {
        if let Some(v) = record.get(k).filter(|v| v.is_string()) {
            stage.insert(k.to_owned(), v.clone());
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "a look's route: the host, the store, the policy, its defaults, the request, a resume, filters, and optional snapshot"
)]
fn reviewer_stage(
    s: &mut impl System,
    store: Option<&str>,
    policy: &Value,
    reviews: &Map<String, Value>,
    reviewer: &Map<String, Value>,
    resumed_rec: Option<&Value>,
    allowed_models: Option<&[Value]>,
    avoid: &quota::Avoid<'_>,
    existing_snapshot: Option<&Value>,
) -> Result<Map<String, Value>, Failure> {
    // The look's runtime is settled before any default is read (R4, R8): the resumed record's, else
    // the request's, else the policy's, else Claude. A default bound to a runtime (the model, the
    // effort, the account, the permission mode, the compaction window and percent and the next
    // accounts) is inherited only from `reviews` of that same runtime.
    let reviews_runtime = reviews.get("runtime").and_then(Value::as_str);
    let runtime = match resumed_rec {
        Some(rec) => rec.get("runtime").and_then(Value::as_str),
        None => reviewer.get("runtime").and_then(Value::as_str),
    };
    let runtime = runtime.or(reviews_runtime).unwrap_or("claude").to_owned();
    if !matches!(runtime.as_str(), "claude" | "agy" | "codex") {
        return Err(bad("reviewer.runtime"));
    }
    let same = runtime == reviews_runtime.unwrap_or("claude");
    let mut stage = Map::new();
    for k in REVIEWER {
        let inherited = reviews.get(k).filter(|_| k == "runtime" || same);
        // A resume never moves to other accounts (R8).
        let inherited = inherited.filter(|_| k != "next_accounts" || resumed_rec.is_none());
        if let Some(v) = reviewer.get(k).or(inherited) {
            stage.insert(k.to_owned(), v.clone());
        }
    }
    if let Some(rec) = resumed_rec {
        inherit_route(&mut stage, rec);
    }
    stage.insert("runtime".into(), json!(runtime));
    let model_of = |stage: &Map<String, Value>| {
        stage
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let mut filled: Option<Vec<String>> = None;
    if runtime == "agy" {
        // An `agy` look has one account and runs without approval (`specs/ap/run.md` R47).
        stage
            .entry("permission_mode")
            .or_insert_with(|| json!("bypassPermissions"));
        if !stage.contains_key("account")
            && let Some(model) = model_of(&stage)
            && let Some(paths) = mapped(policy, "agy", &model)?
        {
            stage.insert("account".into(), json!(paths[0]));
            filled = Some(paths);
        }
    }
    for k in ["model", "effort", "account", "permission_mode"] {
        if !stage.contains_key(k) {
            return Err(bad("reviewer"));
        }
    }
    let word = |k: &str| {
        stage[k]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| bad(&format!("reviewer.{k}")))
    };
    let (model, effort) = (word("model")?, word("effort")?);
    // A Claude look on a mapped list of accounts (`policy.md` R6) that starts with its account moves
    // on to the rest when the first is cut, unless the request or `reviews` names them (R4); a
    // resume does not (R8).
    let named = reviewer.contains_key("next_accounts") || reviews.contains_key("next_accounts");
    if runtime == "claude"
        && resumed_rec.is_none()
        && !named
        && let Ok(Some(paths)) = mapped(policy, "claude", &model)
        && paths.len() > 1
        && stage.get("account").and_then(Value::as_str) == Some(paths[0].as_str())
    {
        stage.insert("next_accounts".into(), json!(&paths[1..]));
    }
    let strict_cross_family = crate::unit::routing::cross_family(policy)
        && (avoid.family.is_some() || !avoid.runtimes.is_empty());
    if resumed_rec.is_none() && (policy.get("quota_routing").is_some() || strict_cross_family) {
        let mut static_accounts = Vec::new();
        if let Some(a) = stage.get("account").and_then(Value::as_str) {
            static_accounts.push(a.to_owned());
        }
        if let Some(next) = stage.get("next_accounts").and_then(Value::as_array) {
            for a in next.iter().filter_map(Value::as_str) {
                static_accounts.push(a.to_owned());
            }
        }
        if let Some(paths) = filled
            && static_accounts.len() == 1
        {
            static_accounts = paths;
        }
        let requested = SelectedRoute {
            runtime,
            model,
            effort,
            accounts: static_accounts,
        };
        let selected = select_judged_route_with_snapshot(
            s,
            policy,
            store,
            "reviewer",
            &requested,
            None,
            false,
            allowed_models,
            avoid,
            existing_snapshot,
        )?
        .route;
        apply_route(&mut stage, &requested, &selected);
    }
    Ok(stage)
}

/// What let a page look past `MAX_REVIEW_ROUNDS` (R34).
enum Past {
    Request(String),
    PlanDigest { old: Option<String>, new: String },
}
impl Past {
    fn line(&self) -> String {
        match self {
            Past::Request(key) => format!("Past the cap: user request {key}"),
            Past::PlanDigest { old, new } => {
                format!(
                    "Past the cap: plan digest {} -> {new}",
                    old.as_deref().unwrap_or("none")
                )
            }
        }
    }
}

/// Judge a `user_request` key for R34: `None` means it qualifies; `Some(reason)` names why not.
fn request_reason(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    unit_intent: Option<&str>,
    after: &str,
) -> Result<Option<&'static str>, Failure> {
    let Some(req) = store::get_of::<objects::Request>(s, store, key)? else {
        return Ok(Some("unknown"));
    };
    if req["status"] != "current" {
        return Ok(Some("not_current"));
    }
    if req["words_verified"] != true {
        return Ok(Some("words_not_verified"));
    }
    let routed = unit_intent.is_some_and(|intent| {
        (req["route"] == "intent" && req["intent"]["native_key"] == intent)
            || (req["route"] == "subject"
                && req["subject"]["object_type"] == "intent"
                && req["subject"]["native_key"] == intent)
    });
    if !routed {
        return Ok(Some("not_routed_to_the_intent"));
    }
    let recorded_at = req["recorded_at"].as_str().unwrap_or_default();
    if after.is_empty() || recorded_at <= after {
        return Ok(Some("not_after_the_last_look"));
    }
    Ok(None)
}

/// The `plan_digest` the unit held at `started_at`, reconstructed from applied `amend_unit` and
/// `add_unit` rows submitted at or before `started_at`.
///
/// `ont log` returns rows newest-first (no `sequence` field), so equal `submitted_at` values are
/// broken by original row order (smaller index is newer). Per `engine/specs/ont/action.md` R64–R65
/// and R73, an omitted or `null` `plan_digest` on `amend_unit` skips the field and preserves the
/// prior value; `Ok(None)` means unknown (no such row, or the store withheld log rows).
fn digest_at(
    s: &mut impl System,
    store: Option<&str>,
    unit_key: &str,
    started_at: &str,
) -> Result<Option<Option<String>>, Failure> {
    for action in ["amend_unit", "add_unit"] {
        let logged = store::logged(s, store, action)?;
        if logged.withheld != 0 {
            return Ok(None);
        }
        let mut candidates: Vec<(&str, usize, &Value)> = logged
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row["parameters"]["unit"]["native_key"] == unit_key)
            .filter_map(|(idx, row)| {
                let at = row["submitted_at"].as_str()?;
                (at <= started_at).then_some((at, idx, row))
            })
            .collect();
        // Newest first: descending `submitted_at`, then ascending original index (newest-first).
        candidates.sort_by(|a, b| b.0.cmp(a.0).then_with(|| a.1.cmp(&b.1)));
        if action == "amend_unit" {
            // An omitted or `null` `plan_digest` on `amend_unit` preserves the previous value, so
            // return the newest row that actually supplied a non-empty string value.
            for (_, _, row) in candidates {
                if let Some(d) = row["parameters"]
                    .get("plan_digest")
                    .and_then(Value::as_str)
                    .filter(|d| !d.is_empty())
                {
                    return Ok(Some(Some(d.to_owned())));
                }
            }
        } else if let Some((_, _, row)) = candidates.first() {
            let digest = row["parameters"]
                .get("plan_digest")
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
                .map(str::to_owned);
            return Ok(Some(digest));
        }
    }
    Ok(None)
}

/// Enforce the 3-round page review cap (R34).
fn page_cap(
    s: &mut impl System,
    look: &Look,
    subject: &Value,
    list: &[(String, Value)],
    again: Option<&str>,
    user_request: Option<&str>,
) -> Result<Option<Past>, Failure> {
    let closed_looks: Vec<&(String, Value)> = list
        .iter()
        .filter(|(_, v)| {
            v["status"] == "closed" && (v["verdict"] == "accept" || v["verdict"] == "repair")
        })
        .collect();
    let closed = closed_looks.len();
    if closed < MAX_REVIEW_ROUNDS {
        return Ok(None);
    }
    if again.is_none() {
        return Err(fail(
            "review_round_cap",
            look.member(),
            json!({"closed": closed, "limit": MAX_REVIEW_ROUNDS, "missing": ["again"]}),
        ));
    }
    let last = &closed_looks[closed - 1].1;
    let started_at = last["started_at"].as_str().unwrap_or_default();
    let after = last["closed_at"]
        .as_str()
        .filter(|t| !t.is_empty())
        .unwrap_or(started_at);
    let mut rejected = None;
    if let Some(req_key) = user_request {
        let unit_intent = subject["intent"]["native_key"].as_str();
        match request_reason(s, look.store, req_key, unit_intent, after)? {
            None => return Ok(Some(Past::Request(req_key.to_owned()))),
            Some(why) => rejected = Some(why),
        }
    }
    let now_digest = subject["plan_digest"]
        .as_str()
        .filter(|d| !d.is_empty())
        .map(str::to_owned);
    if let Some(old) = digest_at(s, look.store, look.key, started_at)?
        && old != now_digest
    {
        return Ok(Some(Past::PlanDigest {
            old,
            new: now_digest.unwrap_or_else(|| "none".to_owned()),
        }));
    }
    let mut detail = json!({
        "closed": closed,
        "limit": MAX_REVIEW_ROUNDS,
        "missing": ["plan_digest", "user_request"],
    });
    if let Some(why) = rejected {
        detail["user_request"] = json!(why);
    }
    Err(fail("review_round_cap", look.member(), detail))
}

/// A new look (R5 to R14, R20, R21, R23).
fn look_at(
    s: &mut impl System,
    look: &Look,
    new: New,
    reviews: &Map<String, Value>,
    trace: &mut Trace,
) -> Result<(Value, u8), Failure> {
    let _ = new.task;
    let read = match look.page {
        true => store::head_of::<objects::Unit>(s, look.store, look.key),
        false => store::head_of::<objects::Intent>(s, look.store, look.key),
    };
    let read = at(read, look.member());
    let unknown = if look.page {
        "unknown_unit"
    } else {
        "unknown_intent"
    };
    let (revision, subject) = read?.ok_or_else(|| error(unknown, look.member()))?;
    let list = reviews_of(s, look, trace)?;
    // A page's digest that a closed review already judged is not looked at again unless the caller
    // names why: refused before the fetch, the checks on the base, the prompt and the session (R33).
    if look.page && new.again.is_none() {
        let head = render::page_digest(look.key, &subject);
        let judged = list.iter().rev().find(|(_, v)| {
            v["status"] == "closed"
                && (v["verdict"] == "accept" || v["verdict"] == "repair")
                && v["head"] == head.as_str()
        });
        if let Some((k, v)) = judged {
            return Err(fail(
                "already_reviewed",
                "unit",
                json!({"review": k, "verdict": v["verdict"], "report": v["report"],
                    "closed_at": v["closed_at"]}),
            ));
        }
    }
    // The cap of a plan look (R34): after REPAIR_CAP looks with the verdict `repair` (closed or revoked: a revoked
    // look keeps its verdict and still counts) since the
    // intent's newest accepting look (or since its first look), a new one needs `again` naming a request of
    // the user said after the newest of them or a delegated `approval_with_reason` decision; a changed digest
    // alone does not pass it.
    let mut delegated_cap = None;
    if !look.page {
        let closed_at = |v: &Value| v["closed_at"].as_str().unwrap_or_default().to_owned();
        let closed = |v: &Value| v["status"] == "closed";
        let accepted = (list.iter())
            .filter(|(_, v)| closed(v) && v["verdict"] == "accept")
            .map(|(_, v)| closed_at(v))
            .max();
        let repairs: Vec<String> = (list.iter())
            .filter(|(_, v)| v["verdict"] == "repair")
            .map(|(_, v)| closed_at(v))
            .filter(|at| accepted.as_ref().is_none_or(|a| at > a))
            .collect();
        if repairs.len() >= crate::review::REPAIR_CAP {
            let newest = repairs.iter().max().cloned().unwrap_or_default();
            let mut detail = json!({"repairs": repairs.len(), "limit": crate::review::REPAIR_CAP,
                "newest": newest});
            let Some(again) = new.again else {
                return Err(fail("review_round_cap", look.member(), detail));
            };
            let subject = format!("intent:{}", look.key);
            match crate::review::check_again(
                s,
                look.store,
                again,
                Some(look.key),
                &newest,
                &subject,
                repairs.len(),
            )? {
                crate::review::AgainCheck::Request => {}
                crate::review::AgainCheck::Delegated(cap) => delegated_cap = Some(cap),
                crate::review::AgainCheck::Refused(why) => {
                    detail["again"] = json!(why);
                    return Err(fail("review_round_cap", "again", detail));
                }
            }
        }
    }
    // Hard 3-round review convergence cap of a page look (R34): at most MAX_REVIEW_ROUNDS closed
    // accept/repair reviews per unit unless `again` is given with a changed `plan_digest` or a
    // routed `user_request`.
    let past_cap = if look.page {
        page_cap(s, look, &subject, &list, new.again, new.user_request)?
    } else {
        None
    };
    let policy = crate::work::policy(s)?.unwrap_or_default();
    quota::config(&policy)?;
    let allowed_models = reviews
        .get("models")
        .and_then(Value::as_array)
        .map(Vec::as_slice);
    let found = |k: &str| list.iter().find(|(key, _)| key == k).map(|(_, v)| v);
    let text_of = |v: &Value, k: &str| v[k].as_str().filter(|t| !t.is_empty()).map(str::to_owned);
    // With `cross_family` true a page look avoids its writers' runtimes and family (fail-closed,
    // `specs/ap/policy.md` R22); a page look records no admission.
    let cross = crate::unit::routing::cross_family(&policy);
    let runtimes = writer_runtimes(&policy, look);
    let writer_info = writer_author(&policy, look);
    let avoid_family: Option<&'static str> = if look.page && cross {
        match &writer_info {
            Some((_, Some(family))) => Some(family.as_str()),
            Some((_, None)) => {
                return Err(fail(
                    "cross_family_unavailable",
                    "verifier",
                    json!({"reason": "author_family_unknown"}),
                ));
            }
            None => {
                if policy.get("writer").is_none() {
                    Some("anthropic")
                } else if let Some(fam) = policy["writer"]["model"]
                    .as_str()
                    .and_then(crate::review::family_of)
                {
                    Some(fam)
                } else {
                    return Err(fail(
                        "cross_family_unavailable",
                        "verifier",
                        json!({"reason": "author_family_unknown"}),
                    ));
                }
            }
        }
    } else {
        None
    };
    let avoid = quota::Avoid {
        runtimes: &runtimes,
        family: avoid_family,
    };
    let mut fresh_stage = None;
    let chosen;
    let (resume, mut earlier_keys) = match new.history {
        History::Latest => {
            chosen = chosen_history(s, look, &list, reviews);
            (
                chosen.0.as_deref(),
                chosen.1.iter().map(String::as_str).collect(),
            )
        }
        History::AfterRepair(key) => {
            // Choose the next route before deciding whether to inherit the previous session.
            let stage = reviewer_stage(
                s,
                look.store,
                &policy,
                reviews,
                &new.reviewer,
                None,
                allowed_models,
                &avoid,
                None,
            )?;
            let can_resume = stage["runtime"] != "codex"
                && found(key)
                    .and_then(|v| text_of(v, "report"))
                    .and_then(|report| json_file(&format!("{report}.run.json")))
                    .is_some_and(|rec| {
                        rec["runtime"] == stage["runtime"]
                            && rec["model"] == stage["model"]
                            && rec["account"] == stage["account"]
                    });
            fresh_stage = Some(stage);
            if can_resume {
                (Some(key), vec![])
            } else {
                (None, vec![key])
            }
        }
        History::Request => (new.resume, new.earlier),
    };
    // A plan repair look: the newest repair look since the newest accepting one is the look resumed or one
    // of the earlier reports (R14).
    let converge_on = newest_repair(&list)
        .filter(|_| !look.page)
        .filter(|k| resume == Some(*k) || earlier_keys.contains(k))
        .map(str::to_owned);
    let converge = converge_on.is_some();
    let mut resumed = None;
    let mut resumed_rec = None;
    if let Some(k) = resume {
        let no = |why: &str| fail("resume_not_possible", "resume", json!(why));
        let v = found(k).ok_or_else(|| no("no review of this subject and kind has this key"))?;
        if v["status"] != "closed" {
            return Err(no("the review is not closed"));
        }
        let session = text_of(v, "session").ok_or_else(|| no("the review names no session"))?;
        let report = text_of(v, "report").ok_or_else(|| no("the review has no report"))?;
        let record = format!("{report}.run.json");
        let rec = json_file(&record).ok_or_else(|| no("no run record beside the report"))?;
        let looks = list
            .iter()
            .filter(|(_, x)| x["session"] == session.as_str())
            .count();
        if looks >= 3 {
            return Err(fail(
                "resume_limit",
                "resume",
                json!({"session_looks": looks}),
            ));
        }
        let cwd = rec["cwd"].as_str().unwrap_or_default().to_owned();
        let wd = work_of(look, &cwd, &list);
        let wd = wd.ok_or_else(|| {
            no("the record's cwd is not a working directory of a review of this subject")
        })?;
        if let Some((running, _)) = list.iter().find(|(_, x)| x["status"] == "running") {
            return Err(no(&format!(
                "the review {running} of this subject is running"
            )));
        }
        resumed_rec = Some(rec);
        resumed = Some((record, cwd, wd));
    }
    let mut resume_snapshot: Option<Value> = None;
    if let Some(rec) = &resumed_rec
        && look.page
        && cross
    {
        // On resume under cross_family==true, verify family != author_family (both known),
        // runtime not avoided, model allowed, model in a reviewer-applicable tier, AND resumed
        // account measured >= min_remaining_percent; otherwise drop resume and re-select a healthy
        // measured cross-family candidate or fail closed.
        let reviews_runtime = reviews.get("runtime").and_then(Value::as_str);
        let r_runtime = rec
            .get("runtime")
            .and_then(Value::as_str)
            .or(reviews_runtime)
            .unwrap_or("claude");
        let r_model = rec.get("model").and_then(Value::as_str);
        let r_account = rec.get("account").and_then(Value::as_str);
        let r_family = r_model.and_then(crate::review::family_of);
        let family_ok = match (r_family, avoid.family) {
            (Some(rf), Some(af)) => rf != af,
            _ => false,
        };
        let pure_agy_google = quota::config(&policy)?
            .as_ref()
            .is_some_and(|cfg| quota::agy_authors_pure_google(&policy, cfg));
        let runtime_ok = !avoid.runtimes.iter().any(|r| r == r_runtime)
            || (pure_agy_google
                && r_runtime == "agy"
                && !avoid.runtimes.is_empty()
                && avoid.runtimes.iter().all(|r| r == "agy")
                && avoid.family == Some("google")
                && family_ok);
        let cross_ok = matches!(r_runtime, "claude" | "agy" | "codex")
            && runtime_ok
            && r_model
                .is_some_and(|m| allowed_models.is_none_or(|models| models.iter().any(|a| a == m)))
            && family_ok;
        let quota_ok = if cross_ok
            && let (Some(m), Some(acct)) = (r_model, r_account)
            && let Some(cfg) = quota::config(&policy)?
            && quota::tier_for(&cfg, "reviewer", r_runtime, m).is_some()
        {
            let snap = quota::report_with_store(s, &policy, look.store);
            let ok = quota::route_measured_healthy(&cfg, &snap, r_runtime, m, acct);
            resume_snapshot = Some(snap);
            ok
        } else {
            false
        };
        if !(cross_ok && quota_ok) {
            resumed = None;
            resumed_rec = None;
            fresh_stage = None;
            if let Some(k) = resume
                && !earlier_keys.contains(&k)
            {
                earlier_keys.push(k);
            }
        }
    }
    let stage = match fresh_stage {
        Some(mut stage) => {
            if let Some(rec) = &resumed_rec {
                // Keep the selected runtime's options. The session stays on the recorded route.
                stage.remove("next_accounts");
                inherit_route(&mut stage, rec);
            }
            stage
        }
        None => reviewer_stage(
            s,
            look.store,
            &policy,
            reviews,
            &new.reviewer,
            resumed_rec.as_ref(),
            allowed_models,
            &avoid,
            resume_snapshot.as_ref(),
        )?,
    };
    let runtime = stage
        .get("runtime")
        .map_or(Some("claude"), Value::as_str)
        .map(str::to_owned);
    let model = stage["model"].as_str().unwrap_or_default().to_owned();
    let effort = stage["effort"].as_str().unwrap_or_default().to_owned();
    let family = crate::review::family_of(&model).and_then(values::ModelFamily::parse);
    let (author_run, author_family) =
        writer_author(&policy, look).map_or((None, None), |(run, fam)| (Some(run), fam));
    if allowed_models.is_some_and(|models| !models.iter().any(|m| m == model.as_str())) {
        return Err(error("reviewer_model_not_allowed", "reviewer.model"));
    }
    let mut earlier = String::new();
    // The paths the stage reads outside its working directory (R13): a plan's clones, then the
    // earlier reports.
    let mut reports = vec![];
    for k in &earlier_keys {
        let report = found(k)
            .filter(|v| v["status"] == "closed")
            .and_then(|v| text_of(v, "report"));
        let report = report.ok_or_else(|| fail("earlier_not_possible", "earlier", json!(k)))?;
        earlier.push_str(&format!("- {k}: {report}\n"));
        reports.push(report);
    }
    // The text and its digest, from the one read of the subject (R6, R7).
    let repository = text_of(&subject, "repository").filter(|_| look.page);
    let mut read_only = vec![];
    let mut blocks = vec![];
    // The design record the intent names, or the one of the wave the request names, read once before the text is
    // built (R26).
    let design = match (new.wave, text_of(&subject, "design")) {
        _ if look.page => None,
        (Some(wave), _) => Some(wave_design(s, look, wave)?),
        (None, Some(path)) => {
            let record = object::design_record_in(s, &path);
            let record = record.map_err(|why| fail("design_unreadable", "intent", json!(why)))?;
            Some(Design {
                path,
                wave: None,
                record,
            })
        }
        (None, None) => None,
    };
    // The repository whose copy is the working directory, its `origin` put back (R12, R36): a page's, or
    // the one repository of a fresh plan look's plan.
    let mut origin = repository.clone();
    let (mut text, head, copy) = if look.page {
        let clone = repository.as_deref().map(|r| clone_of(s, r)).transpose()?;
        if let Some(clone) = &clone {
            object::fetch(s, clone)?;
        }
        let (text, commit) =
            render::page_text(s, look.store, look.key, &subject, Some(Role::Reviewer))?;
        (
            text,
            render::page_digest(look.key, &subject),
            clone.zip(commit),
        )
    } else {
        let fresh = resumed.is_none();
        let planned = plan(s, look.store, look.key, &subject, design.as_ref(), fresh)?;
        (read_only, blocks) = (planned.clones, planned.blocks);
        let head = digest(planned.part.as_bytes());
        let (part, rest) = (planned.part, planned.rest);
        let copy = planned.own.map(|(repo, clone, commit)| {
            origin = Some(repo);
            (clone, commit)
        });
        (format!("{part}\n{rest}\n{PLAN_REVIEWER}"), head, copy)
    };
    // The checks `ap unit ready` runs on the base, at the commit the text names (R23).
    if look.page {
        object::complete(&subject)?;
        object::write_set_judged(s, &subject)?;
        // The Lead's look at a draft unit runs first the checks of `ready` that read only the page, the
        // store and the policy (R28); the look of `ap unit write` does not (R31).
        if look.actor.role == "lead" && subject["state"] == "draft" {
            let rid = format!("{}-ready", look.rid);
            let unit = (look.key, &subject, revision.clone());
            object::program_first(s, look.store, (&look.actor, rid), unit)?;
        }
        let at = copy
            .as_ref()
            .map(|(clone, commit)| (clone.as_str(), commit.as_str()));
        if let Some((clone, commit)) = at {
            object::citations_judged(s, look.store, &subject, clone, commit)?;
        }
        object::checks_on_base(s, &subject, at.map(|a| a.0), at.map(|a| a.1))?;
    }
    if let Some((_, _, wd)) = &resumed {
        remove_tree(wd);
    }
    // A plan look after a repair look, given that look by `resume` or `earlier`, converges on its blocking
    // findings (R14, R24): its frame replaces `repair-look.md`.
    if let Some(repaired) = converge_on {
        text.push_str(&format!(
            "\n{PLAN_REPAIR}\nThe earlier repair look: review `{repaired}`.\n"
        ));
    } else if resumed.is_some() {
        text.push('\n');
        text.push_str(REPAIR_LOOK);
    }
    if !earlier.is_empty() {
        text.push_str(&format!("\n{EARLIER}\n\n{earlier}"));
    }
    // Why the caller looks again, after the frames and the earlier reports (R33, R34).
    if let Some(again) = new.again {
        text.push_str(&format!("\n## Again\n\n{again}\n"));
        if let Some(past) = &past_cap {
            text.push_str(&format!("{}\n", past.line()));
        }
    }
    // The pages of a page's dependencies: the stage reads no store (R6).
    if look.page {
        text.push_str(&dependencies(s, look.store, &subject)?);
    }
    text.push_str(&format!("\nDigest: {head}\n"));
    read_only.extend(reports);
    let round = list.len() + 1;
    let mut dirs = std::fs::DirBuilder::new();
    dirs.recursive(true).mode(0o700);
    for sub in ["prompts", "work", "scratch"] {
        dirs.create(look.dir.join(sub))
            .map_err(|_| io("the reviews directory cannot be made"))?;
    }
    let name = format!("{}-{}-{}-{round}.md", look.kind(), look.key, &head[..16]);
    let prompt = look.dir.join("prompts").join(name);
    match std::fs::remove_file(&prompt) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(io("the prompt cannot be replaced"));
        }
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    let file = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&prompt);
    trace.prompt = file.is_ok().then(|| prompt.clone());
    file.and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|_| io("the prompt cannot be written"))?;
    let prompt = prompt.to_string_lossy().into_owned();
    // ONE validate of the start names the review's key before anything is written (R10, R11).
    let action = actions::StartUnitReview {
        author_family,
        author_run,
        // The commit the look judged the page at: the clone's `origin/main` after the fetch of R6, the
        // one the text names and the checks of R23 ran at; none for a plan or a unit without one.
        base: copy
            .as_ref()
            .filter(|_| look.page)
            .map(|(_, commit)| values::CommitOrDigest(commit.clone())),
        effort,
        family,
        head: values::CommitOrDigest(head.clone()),
        intent: (!look.page).then(|| Id::new(look.key)),
        kind: look.review_kind(),
        model,
        prompt: values::FilePath(prompt.clone()),
        prompt_sha256: values::Sha256Hex(digest(text.as_bytes())),
        pull_request: None,
        repository: repository.clone(),
        round: Some(store::integer(
            round,
            <actions::StartUnitReview as work::Action>::NAME,
        )?),
        runtime,
        // A page look records no admission (`specs/ap/unit-run.md` R19 is a unit's verifier look).
        same_family_admitted: None,
        unit: look.page.then(|| Id::new(look.key)),
    };
    let rid = format!("{}-start", look.rid);
    let expected = match look.page {
        true => vec![(Id::<objects::Unit>::new(look.key).to_value(), revision)],
        false => vec![],
    };
    let call = work::Call {
        expected,
        ..look.actor.call(rid)
    };
    let refused = |s: &mut _, f| started_refusal(s, look, &head, f);
    let v = match store::validate_action(s, look.store, &call, &action) {
        Ok(v) => v,
        Err(f) => return Err(refused(s, f)),
    };
    if v["result"]["valid"] != true {
        let criteria = v["result"]["criteria"].as_array().into_iter().flatten();
        let failed: Vec<&Value> = criteria
            .filter(|c| c["passed"] == false)
            .map(|c| &c["code"])
            .collect();
        let detail = json!({"status": "refused", "code": "submission_criteria", "failed": failed});
        return Err(refused(s, fail(store::REFUSED, "start", detail)));
    }
    let made = |edits: &Value| -> Option<String> {
        let edits = edits.as_array()?.iter();
        let mut made =
            edits.filter(|e| e["change"] == "initial" && e["id"]["object_type"] == "review");
        made.next()?["id"]["native_key"]
            .as_str()
            .filter(|k| key_ok(k))
            .map(str::to_owned)
    };
    let review =
        made(&v["result"]["edits"]).ok_or_else(|| error("store_answer_unreadable", "start"))?;
    let out = look.out(&review);
    // The key of this client, agent and request id names a review already: the request id was used.
    if found(&review).is_some() || Path::new(&out).symlink_metadata().is_ok() {
        return Err(fail(
            "request_id_reused",
            "start",
            json!({"review": review}),
        ));
    }
    let (cwd, wd) = match &resumed {
        Some((_, cwd, wd)) => (cwd.clone(), wd.clone()),
        None => (
            look.work(&review).to_string_lossy().into_owned(),
            look.work(&review),
        ),
    };
    let mut req = Value::Object(stage);
    req["role"] = json!("reviewer");
    (req["cwd"], req["prompt"], req["out"]) = (json!(cwd), json!(prompt), json!(out));
    req["timeout_seconds"] = json!(new.timeout);
    // The report's second line names the digest; the close of R14 judges it exactly (R13).
    req["expect"] = json!({"first_line": "Verdict: *", "second_line": format!("*{head}*")});
    req[look.member()] = json!(look.key);
    if let Some(store) = look.store {
        req["store"] = json!(store);
    }
    if let Some((record, ..)) = &resumed {
        req["resume"] = json!({"record": record});
    } else if copy.is_some() && super::pc::free(s, &req, &read_only) {
        req["host"] = json!("pc");
        req["ont_role"] = json!("verifier");
    }
    // The reviewer writes only its launch home and scratch directory. The working directory, a
    // plan's clones and earlier reports are read-only (R13, `specs/ap/run-limits.md` R14).
    let scratch = look.scratch(&review);
    req["limits"] = json!({"scratch": scratch.to_string_lossy()});
    if !read_only.is_empty() {
        req["limits"]["read_only"] = json!(read_only);
    }
    crate::run::admit_stage(s, &req).map_err(|f| match REVIEWER.contains(&f.field.as_str()) {
        true => fail(f.code, &format!("reviewer.{}", f.field), f.detail),
        false => f,
    })?;
    if let Some(cap) = &delegated_cap {
        let q_action = actions::AskQuestion {
            question: Id::new(cap.question_key()),
            intent: Some(Id::new(cap.intent.clone())),
            wave: None,
            unit: None,
            from: values::NonemptyText("ap-unit-review".to_owned()),
            to: values::QuestionTarget::User,
            class: values::QuestionClass::Decision,
            text: values::NonemptyText(cap.text()),
            default_answer: Some("confirm".to_owned()),
            command: None,
            readback: Some(cap.readback()),
            undo: Some(cap.undo()),
            due_at: None,
        };
        let q_call = look.actor.call(format!("{}-q-cap", look.rid));
        match store::apply_action(s, look.store, &q_call, &q_action) {
            Ok(applied) => {
                let _ = applied.outcome == "applied";
            }
            Err(f) if crate::review::is_question_exists(&f) => {}
            Err(f) => return Err(refused(s, f)),
        }
    }
    trace.sent = true;
    let applied = match store::apply_action(s, look.store, &call, &action) {
        Ok(a) => a,
        Err(f) => {
            trace.sent = f.code != store::REFUSED;
            return Err(refused(s, f));
        }
    };
    trace.sent = false;
    if applied.outcome != "applied" {
        return Err(fail("request_id_reused", "start", json!(applied.outcome)));
    }
    trace.after = Some("start");
    let key = applied
        .made("review")
        .and_then(|i| i["native_key"].as_str());
    if key != Some(review.as_str()) {
        return Err(error("store_answer_unreadable", "start"));
    }
    // The working directory, the stage, the directory removed whatever the end (R12, R13).
    let made = match &copy {
        Some((clone, commit)) => {
            let dir = wd.to_string_lossy().into_owned();
            let copied = object::copy(s, clone, &dir, commit).and_then(|()| {
                let repo = origin.as_deref().unwrap_or_default();
                let url = format!("https://github.com/{}.git", object::current_name(repo));
                let words = crate::host::args(&["-C", &dir, "remote", "add", "origin", &url]);
                s.call("git", &words, &Value::Null, 60_000)
                    .ok()
                    .filter(|r| r.success)
                    .map(|_| ())
                    .ok_or_else(|| fail("git_failed", "clone", json!("remote")))
            });
            let mode = std::fs::Permissions::from_mode(0o700);
            copied.map(|_| std::fs::set_permissions(&wd, mode).unwrap_or_default())
        }
        None => dirs
            .recursive(false)
            .create(&wd)
            .map_err(|_| io("the working directory cannot be made")),
    };
    let rec = match made {
        Ok(()) => crate::run::execute(s, &req).ok().map(|(rec, _)| rec),
        Err(_) => None,
    };
    remove_tree(&wd);
    let mut ending = judge(rec.as_ref(), &out, &head, look.actor.session, converge);
    close(s, look, &review, &mut ending, "close", trace)?;
    let mut a = answer(
        s,
        look,
        (&review, &head, json!(round)),
        &ending,
        rec.as_ref(),
        trace,
    )?;
    if !look.page && ending.verdict == "accept" {
        // The intent's mark is of its own record: a look scoped to a wave marks no design (R25, R26).
        let record = design
            .as_ref()
            .filter(|d| d.wave.is_none())
            .map(|d| digest(d.record.as_bytes()));
        a.0["marks"] = marks(s, look, &review, &blocks, record);
    }
    Ok(a)
}
/// The design record a look at a plan reads (R26): its path, the wave and the heading of its section when the
/// request names a wave, and the bytes read.
struct Design {
    path: String,
    wave: Option<(String, String)>,
    record: String,
}
/// The design record of the wave `key` of the intent looked at (R26): one `ont get` of the wave, which must exist
/// and serve the intent (else `unknown_wave`); its `design_path` read as `specs/ap/unit.md` R53 reads it, and of it
/// the section under `design_heading`, at most 60,000 bytes; else `design_unreadable` (field `wave`).
fn wave_design(s: &mut impl System, look: &Look, key: &str) -> Result<Design, Failure> {
    let unknown = || fail("unknown_wave", "wave", json!(key));
    let wave = at(store::get_of::<objects::Wave>(s, look.store, key), "wave")?;
    let wave = wave.filter(|w| w["intent"]["native_key"] == look.key);
    let wave = wave.ok_or_else(unknown)?;
    let named = |m: &str| {
        wave[m]
            .as_str()
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
    };
    let unreadable = |why: &str| fail("design_unreadable", "wave", json!(why));
    let path = named("design_path").ok_or_else(|| unreadable("absent"))?;
    let heading = named("design_heading").ok_or_else(|| unreadable("no_section"))?;
    let (text, capped) = object::design_prefix_in(s, &path).map_err(unreadable)?;
    let range = object::design_section(&text, &heading);
    let range = range.ok_or_else(|| unreadable("no_section"))?;
    // A section that runs to the end of a record cut at its bound may go on after the cut.
    let cut = capped && range.end == text.len();
    if cut || range.len() as u64 > object::DESIGN_BYTES {
        return Err(unreadable("too_large"));
    }
    let record = text.get(range).unwrap_or_default().to_owned();
    Ok(Design {
        path,
        wave: Some((key.to_owned(), heading)),
        record,
    })
}
/// The marks of an accepted plan (R25): `mark_plan_reviewed` of every unit of the plan part with the digest of
/// the block the text held, then `mark_design_reviewed` with the digest of the design record read. A mark
/// refused or failed is named and changes neither the verdict nor the exit.
fn marks(
    s: &mut impl System,
    look: &Look,
    review: &str,
    blocks: &[(String, String)],
    design: Option<String>,
) -> Value {
    let (mut applied, mut failed) = (0, vec![]);
    for (n, (unit, block)) in blocks.iter().enumerate() {
        let action = actions::MarkPlanReviewed {
            digest: values::Sha256Hex(block.clone()),
            review: Id::new(review),
            unit: Id::new(unit),
        };
        let call = look.actor.call(format!("{}-m{}", look.rid, n + 1));
        match store::apply_action(s, look.store, &call, &action) {
            Ok(_) => applied += 1,
            Err(_) => failed.push(unit.clone()),
        }
    }
    if let Some(digest) = design {
        let action = actions::MarkDesignReviewed {
            digest: values::Sha256Hex(digest),
            intent: Id::new(look.key),
            review: Id::new(review),
        };
        let call = look.actor.call(format!("{}-md", look.rid));
        match store::apply_action(s, look.store, &call, &action) {
            Ok(_) => applied += 1,
            Err(_) => failed.push("design".into()),
        }
    }
    json!({"applied": applied, "failed": failed})
}
/// The list read for `round` and the answer, kept for a refusal.
fn reviews_of(s: &mut impl System, look: &Look, trace: &mut Trace) -> Result<Vec<Found>, Failure> {
    let list = reviews(s, look)?;
    trace.reviews = listing(&list);
    Ok(list)
}
/// A refusal of the validate or the apply of the start, as the store gave it (R10, R11).
fn started_refusal(s: &mut impl System, look: &Look, head: &str, mut f: Failure) -> Failure {
    f.field = "start".into();
    if f.code == store::REFUSED
        && f.detail["code"] == "revision_conflict"
        && f.detail["id"]["object_type"] == "review"
    {
        return fail("request_id_reused", "start", f.detail);
    }
    if store::code(&f) == "duplicate_running_review" {
        let all = vec![
            json!({"eq": [properties::Review::Kind.name(), look.kind()]}),
            json!({"eq": [properties::Review::Status.name(), "running"]}),
        ];
        let found = store::search_of::<objects::Review>(s, look.store, all).unwrap_or_default();
        let running = found
            .into_iter()
            .find(|(_, v)| look.of(v) && v["head"] == head);
        f.detail["running"] = json!(running.map(|(k, _)| k));
        f.detail["next"] = json!("close the running review with abandon or finish");
    }
    f
}
/// How the stage's report closes the review (R14): only a report the stage wrote, of the form, naming
/// `head`, closes `accept` or `repair`.
fn judge(rec: Option<&Value>, out: &str, head: &str, caller: &str, converge: bool) -> Ending {
    let session = rec
        .and_then(|r| r["session"].as_str())
        .filter(|t| !t.is_empty() && t.len() <= 200);
    let session = session.unwrap_or(caller).to_owned();
    let account = rec.and_then(|r| {
        Path::new(r["account"].as_str()?)
            .file_name()?
            .to_str()
            .map(str::to_owned)
    });
    let account = account.filter(|a| a.len() <= 40);
    let abandoned = |cause: &str| Ending {
        verdict: "abandoned",
        stated: None,
        cause: Some(cause.to_owned()),
        report: None,
        sha: None,
        session: session.clone(),
        account: account.clone(),
    };
    let Some(rec) = rec else {
        return abandoned("stage_refused");
    };
    let state = rec["state"].as_str().unwrap_or("failed");
    if state != "ok" {
        return abandoned(state);
    }
    // Read once: what is judged is what is recorded.
    let bytes = crate::unit::regular(out, "report_changed", "report").ok();
    let sha = bytes.as_deref().map(digest);
    let named = rec["answer"]["path"] == out && rec["answer"]["sha256"].as_str() == sha.as_deref();
    let (Some(bytes), true) = (bytes, named) else {
        return abandoned("report_changed");
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.split('\n').map(|l| l.trim_end_matches('\r'));
    let verdict = match lines.next() {
        Some("Verdict: accept") => "accept",
        Some("Verdict: repair") => "repair",
        _ => return abandoned("report_form"),
    };
    let hex = |w: &&str| w.len() == 64 && w.bytes().all(|b| b.is_ascii_hexdigit());
    let line = lines.next().unwrap_or_default();
    let mut runs = line.split(|c: char| !c.is_ascii_alphanumeric()).filter(hex);
    if runs.next() != Some(head) || runs.next().is_some() {
        return abandoned("report_form");
    }
    // A plan repair look closes by its lines, not by its first line (R14).
    let read = match converge {
        true if text.split('\n').any(holds_repair) => "repair",
        true => "accept",
        false => verdict,
    };
    Ending {
        verdict: read,
        stated: (read != verdict).then_some(verdict),
        cause: None,
        report: Some(out.to_owned()),
        sha,
        session,
        account,
    }
}
/// A line of a plan repair look's report that keeps it `repair` (R14): `earlier <kind>: open` of a plan kind,
/// or `blocking <kind>:` of an always-blocking kind, after the list marks `evals/readout.py` skips.
fn holds_repair(line: &str) -> bool {
    let mut l = line.trim_end_matches('\r');
    loop {
        let t = l.trim_start_matches([' ', '\t', '-', '*']);
        let d = t.trim_start_matches(|c: char| c.is_ascii_digit());
        let t = match d.strip_prefix('.') {
            Some(rest) if d.len() < t.len() => rest,
            _ => t,
        };
        if t.len() == l.len() {
            break;
        }
        l = t;
    }
    PLAN_KINDS
        .iter()
        .any(|k| l.starts_with(&format!("earlier {k}: open")))
        || (ALWAYS_BLOCKING.iter()).any(|k| l.starts_with(&format!("blocking {k}:")))
}
/// The newest closed plan look with the verdict `repair` since the newest closed accepting one (or since the
/// first look): the earlier repair look of a plan repair look (R14).
fn newest_repair(list: &[Found]) -> Option<&str> {
    let closed_at = |v: &Value| v["closed_at"].as_str().unwrap_or_default().to_owned();
    let closed = |v: &Value| v["status"] == "closed";
    let accepted = (list.iter())
        .filter(|(_, v)| closed(v) && v["verdict"] == "accept")
        .map(|(_, v)| closed_at(v))
        .max();
    (list.iter())
        .filter(|(_, v)| closed(v) && v["verdict"] == "repair")
        .filter(|(_, v)| accepted.as_ref().is_none_or(|a| closed_at(v) > *a))
        .max_by_key(|(_, v)| closed_at(v))
        .map(|(k, _)| k.as_str())
}
/// `close_unit_review` with request id `<request_id>-<suffix>`; a session the store refuses as a
/// writer closes `abandoned` with the caller's session (R14, R19).
fn close(
    s: &mut impl System,
    look: &Look,
    review: &str,
    e: &mut Ending,
    suffix: &'static str,
    trace: &mut Trace,
) -> Result<(), Failure> {
    let params = |e: &Ending| actions::CloseUnitReview {
        account: e.account.clone(),
        report: e.report.clone().map(values::FilePath),
        report_sha256: e.sha.clone().map(values::Sha256Hex),
        review: Id::new(review),
        session: Some(e.session.clone()),
        unit: look.page.then(|| Id::new(look.key)),
        verdict: values::ReviewVerdict(e.verdict.to_owned()),
    };
    let rid = format!("{}-{suffix}", look.rid);
    let call = look.actor.call(rid);
    let first = store::apply_action(s, look.store, &call, &params(e));
    let caller = look.actor.session;
    let writer = |f: &Failure| store::code(f) == "writer_cannot_review";
    match first {
        Ok(_) => {}
        Err(f) if writer(&f) && e.session != caller => {
            e.verdict = "abandoned";
            (e.report, e.sha, e.session) = (None, None, caller.to_owned());
            if suffix == "close" {
                e.cause = Some("writer_cannot_review".into());
            }
            // A refused request id is not used: the same id carries the caller's session.
            let again = store::apply_action(s, look.store, &call, &params(e));
            again.map_err(|f| match writer(&f) {
                true => another(review, f),
                false => named(f, suffix),
            })?;
        }
        Err(f) if writer(&f) => return Err(another(review, f)),
        Err(f) => return Err(named(f, suffix)),
    }
    trace.after = Some(suffix);
    Ok(())
}
/// A failure of the store named by its step, as `store::at` names it.
fn named(mut f: Failure, step: &str) -> Failure {
    if f.code == store::REFUSED || f.code.starts_with("store_answer") {
        f.field = step.into();
    }
    f
}
fn another(review: &str, f: Failure) -> Failure {
    let next =
        format!("this session wrote to the unit: another session must abandon the review {review}");
    fail(
        "writer_cannot_review",
        "session",
        json!({"store": f.detail, "next": next}),
    )
}
/// The answer (R20, R21): exit 0 for `accept` and `repair`, 3 for `abandoned`.
fn answer(
    s: &mut impl System,
    look: &Look,
    (review, head, round): (&str, &str, Value),
    e: &Ending,
    rec: Option<&Value>,
    trace: &mut Trace,
) -> Result<(Value, u8), Failure> {
    let list = reviews_of(s, look, trace)?;
    let mut a = json!({"review": review, "kind": look.kind(), look.member(): look.key, "digest": head,
        "round": round, "verdict": e.verdict, "report": e.report, "session": e.session,
        "reviews": listing(&list)});
    if let Some(cause) = &e.cause {
        a["cause"] = json!(cause);
    }
    // The verdict the close read for a plan repair look, when its first line said another (R14).
    if let Some(stated) = e
        .stated
        .filter(|t| e.verdict != "abandoned" && *t != e.verdict)
    {
        a["verdict_read"] = json!({"stated": stated, "read": e.verdict});
    }
    if let Some(host) = rec.and_then(|r| r.get("host")).filter(|v| !v.is_null()) {
        a["host"] = host.clone();
        a["host_reason"] = rec
            .and_then(|r| r.get("host_reason"))
            .cloned()
            .unwrap_or(Value::Null);
    }
    if look.page {
        // The page read again after the stage has another digest than the one reviewed (R21).
        let unit = at(
            store::get_of::<objects::Unit>(s, look.store, look.key),
            "unit",
        )?;
        let during = unit.is_some_and(|u| render::page_digest(look.key, &u) != head);
        a["page_amended_during_review"] = json!(during);
    }
    Ok((a, if e.verdict == "abandoned" { 3 } else { 0 }))
}
/// The name `ap run` gives a stage's unit: `ap-run-<36 of 0-9a-f->.scope` (R16).
pub(super) fn stage_unit(name: &str) -> bool {
    let id = name
        .strip_prefix("ap-run-")
        .and_then(|r| r.strip_suffix(".scope"));
    let digit = |c: u8| c.is_ascii_digit() || (b'a'..=b'f').contains(&c) || c == b'-';
    id.is_some_and(|id| id.len() == 36 && id.bytes().all(digit))
}
/// Whether `systemctl is-active` answers a state in which nothing of the unit lives, after a stop
/// when `stop`.
pub(super) fn unit_ended(s: &mut impl System, unit: &str, stop: bool) -> bool {
    let words = |w: &[&str]| w.iter().map(|w| (*w).to_owned()).collect::<Vec<String>>();
    if stop {
        let _ = s.call("systemctl", &words(&["stop", unit]), &Value::Null, 60_000);
    }
    let reply = s.call(
        "systemctl",
        &words(&["is-active", unit]),
        &Value::Null,
        10_000,
    );
    let state = reply.map(|r| String::from_utf8_lossy(&r.stdout).trim().to_owned());
    state.is_ok_and(|st| !st.is_empty() && !ALIVE.contains(&st.as_str()))
}
/// The record of a cut call's stage, as it is read now.
enum Record {
    None,
    Other,
    Json(Value),
}
/// `abandon` or `finish` of a review a cut call left `running` (R15 to R20).
fn ended(
    s: &mut impl System,
    look: &Look,
    which: &'static str,
    key: &str,
    discard: bool,
    trace: &mut Trace,
) -> Result<(Value, u8), Failure> {
    let v = at(store::get_of::<objects::Review>(s, look.store, key), which)?;
    let v = v.filter(|v| v["status"] == "running" && look.of(v));
    let v = v.ok_or_else(|| error("review_not_running", which))?;
    let out = look.out(key);
    let record_path = format!("{out}.run.json");
    let record = match std::fs::read(&record_path) {
        Err(_) => Record::None,
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(v) if v.is_object() => Record::Json(v),
            _ => Record::Other,
        },
    };
    let rec = match &record {
        Record::Json(v) => Some(v),
        _ => None,
    };
    let why = match (&record, std::fs::symlink_metadata(&out).is_ok()) {
        (_, false) => Some("no report"),
        (Record::None, _) => Some("no run record"),
        (Record::Other, _) => Some("the run record is not JSON"),
        (Record::Json(r), _) if r["state"] != "ok" => Some("the run record's state is not ok"),
        _ => None,
    };
    match (which, why) {
        ("finish", Some(why)) => return Err(fail("finish_not_possible", "finish", json!(why))),
        ("abandon", None) if !discard => return Err(fail("report_exists", "abandon", json!(out))),
        _ => {}
    }
    let mut not_stopped = Value::Null;
    if let Some(name) = rec.and_then(|r| r["unit"].as_str()) {
        match stage_unit(name) {
            true if !unit_ended(s, name, which == "abandon") => {
                return Err(fail("run_still_active", which, json!(name)));
            }
            true => {}
            false => not_stopped = json!(name),
        }
    }
    let list = reviews_of(s, look, trace)?;
    let run_closed = close_run(s, look, rec, &record_path, &out);
    if run_closed == "applied" {
        trace.after = Some(<actions::CloseRun as work::Action>::NAME);
    }
    // The one working directory of that stage, before the close (R18).
    let wd = match rec {
        Some(r) => work_of(look, r["cwd"].as_str().unwrap_or_default(), &list),
        None => Some(look.work(key)),
    };
    if let Some(wd) = wd {
        remove_tree(&wd);
    }
    // The scratch directory a killed `ap run` left, by the review's own key (R18).
    remove_tree(&look.scratch(key));
    let head = v["head"].as_str().unwrap_or_default();
    let mut ending = match which {
        "finish" => judge(rec, &out, head, look.actor.session, plan_repair(look, &v)),
        _ => {
            let mut e = judge(None, &out, head, look.actor.session, false);
            let session = rec
                .and_then(|r| r["session"].as_str())
                .filter(|t| !t.is_empty() && t.len() <= 200);
            e.session = session.unwrap_or(look.actor.session).to_owned();
            e.cause = Some("abandon".into());
            e
        }
    };
    let suffix = if which == "finish" {
        "close"
    } else {
        "abandon"
    };
    close(s, look, key, &mut ending, suffix, trace)?;
    let (mut a, status) = answer(
        s,
        look,
        (key, head, v["round"].clone()),
        &ending,
        rec,
        trace,
    )?;
    (a["run_closed"], a["unit_not_stopped"]) = (run_closed, not_stopped);
    Ok((a, status))
}
/// Whether the review `v` of a plan was a plan repair look: its prompt, as its digest was recorded, holds the
/// frame `plan-repair.md` (R14, R19).
fn plan_repair(look: &Look, v: &Value) -> bool {
    let prompt = v["prompt"].as_str().and_then(|p| std::fs::read(p).ok());
    let recorded = prompt.filter(|b| v["prompt_sha256"].as_str() == Some(digest(b).as_str()));
    !look.page && recorded.is_some_and(|b| String::from_utf8_lossy(&b).contains(PLAN_REPAIR))
}
/// `close_run` of the stage's own run, with the stage's own request id, when the store's run names this
/// record (R17): its outcome, the code of its refusal or failure, or null when it was not applied.
fn close_run(
    s: &mut impl System,
    look: &Look,
    rec: Option<&Value>,
    record: &str,
    out: &str,
) -> Value {
    let Some(rec) = rec else {
        return Value::Null;
    };
    let Some(run) = rec["run_object"]["key"].as_str() else {
        return Value::Null;
    };
    match store::get_of::<objects::Run>(s, look.store, run) {
        Ok(Some(r)) if r["record"] == record => {}
        _ => return Value::Null,
    }
    let state = match rec["state"].as_str() {
        None | Some("running") => "killed",
        Some(state) => state,
    };
    let session = rec["session"]
        .as_str()
        .filter(|t| !t.is_empty() && t.len() <= 200);
    let action = actions::CloseRun {
        cache_read_tokens: None,
        cache_write_tokens: None,
        duration_seconds: crate::run::duration_seconds(rec, Some(s.wall())),
        input_tokens: None,
        limit: None,
        output_tokens: None,
        record: None,
        run: Id::new(run),
        served_by: None,
        session: session.map(str::to_owned),
        settled_usd_micros: None,
        state: state.to_owned(),
        stream: None,
    };
    let rid = format!("run-{}-close", &digest(out.as_bytes())[..32]);
    match store::close_run_action(s, look.store, rid, &action) {
        Ok(a) => json!(a.outcome),
        Err(f) => json!(store::code_of(&f)),
    }
}
/// A nonempty string property.
fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v[k].as_str().filter(|t| !t.is_empty())
}
fn ended_line(t: &str) -> String {
    match t.ends_with('\n') {
        true => t.to_owned(),
        false => format!("{t}\n"),
    }
}
/// The section of a page look's dependencies, with the bytes of the writer's
/// (`specs/ap/unit-write.md` R5): each key of `depends_on` in its order with its state and its page
/// part, or `(not in the store)`; nothing for a unit without dependencies (R6).
fn dependencies(s: &mut impl System, store: Option<&str>, u: &Value) -> Result<String, Failure> {
    let deps: Vec<&str> = u["depends_on"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["native_key"].as_str().or(d.as_str()))
        .collect();
    if deps.is_empty() {
        return Ok(String::new());
    }
    let mut out = "\n## Pages of the dependencies\n".to_owned();
    for d in deps {
        match at(store::get_of::<objects::Unit>(s, store, d), "depends_on")? {
            Some(dep) => {
                let state = dep["state"].as_str().unwrap_or_default();
                out.push_str(&format!("\n### {d}: {state}\n\n"));
                out.push_str(&render::page_part(d, &dep, false));
            }
            None => out.push_str(&format!("\n### {d}\n\n(not in the store)\n")),
        }
    }
    Ok(out)
}
/// What the text of a plan review is built from (R7, R25, R26).
struct Planned {
    /// The plan part, whose digest is the review's head.
    part: String,
    /// `## Repositories` and `## States now`.
    rest: String,
    /// The clones `## Repositories` names, in its order (R13); none when the look works in a copy of the one
    /// clone (R36).
    clones: Vec<String>,
    /// For a fresh look at a plan of exactly one repository: that repository, its clone and the commit of its
    /// `origin/main` after the fetch, of which the working directory is a copy (R12, R36).
    own: Option<(String, String, String)>,
    /// Each unit of the plan part in its order, with the digest of its block (R25).
    blocks: Vec<(String, String)>,
}
/// The plan part and the rest of the intent `key` read as `intent` (R7), with the section `## Design record`
/// when the intent names one, its path and the bytes read (R26). A `fresh` look (no `resume`) at a plan of exactly one
/// repository works in a copy of its clone (R36).
fn plan(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    intent: &Value,
    design: Option<&Design>,
    fresh: bool,
) -> Result<Planned, Failure> {
    let eq = |k: &str, v: Value| json!({"eq": [k, v]});
    let by = |o: &Found| {
        (
            o.1["added_at"].as_str().unwrap_or_default().to_owned(),
            o.0.clone(),
        )
    };
    let subject = Id::<objects::Intent>::new(key).to_value();
    let all = vec![eq(properties::Criterion::Intent.name(), subject)];
    let mut criteria = at(
        store::search_of::<objects::Criterion>(s, store, all),
        "criteria",
    )?;
    criteria.sort_by_key(by);
    // Both lanes: a unit of the lane `small` may name the intent too.
    let lanes = [values::UnitLane::Small, values::UnitLane::Objective].map(|l| l.as_str());
    let all = vec![json!({"in": [properties::Unit::Lane.name(), lanes]})];
    let mut units = at(store::search_of::<objects::Unit>(s, store, all), "units")?;
    units.retain(|(_, u)| u["intent"]["native_key"] == key && u["state"] != "dropped");
    let deps = |u: &Value| -> Vec<String> {
        let d = u["depends_on"].as_array().into_iter().flatten();
        d.filter_map(|d| d["native_key"].as_str().map(str::to_owned))
            .collect()
    };
    // Each unit after those of the plan it depends on, else by key; the rest after the cycle line.
    let mut left: BTreeMap<String, (Vec<String>, Value)> =
        units.into_iter().map(|(k, u)| (k, (deps(&u), u))).collect();
    let mut placed: Vec<(String, Value)> = vec![];
    while let Some(k) = left
        .iter()
        .find(|(_, (d, _))| d.iter().all(|d| !left.contains_key(d)))
        .map(|(k, _)| k.clone())
    {
        let (_, u) = left.remove(&k).unwrap_or_default();
        placed.push((k, u));
    }
    let cycle = placed.len();
    placed.extend(left.into_iter().map(|(k, (_, u))| (k, u)));
    let mut part = format!("# Plan of intent {key}\n\n## The intent\n\n");
    for (label, k) in [
        ("Outcome", "outcome"),
        ("First user", "first_user"),
        ("Not included", "not_included"),
        ("Constraints", "constraints"),
    ] {
        if let Some(t) = text(intent, k) {
            part.push_str(&format!("{label}: {}", ended_line(t)));
        }
    }
    if !criteria.is_empty() {
        part.push_str("\nCriteria:\n");
    }
    for (_, c) in &criteria {
        let (statement, check) = (text(c, "statement"), text(c, "check"));
        let line = format!(
            "- {} — {}",
            statement.unwrap_or_default(),
            check.unwrap_or_default()
        );
        part.push_str(&ended_line(&line));
    }
    if let Some(Design { path, wave, record }) = design {
        part.push_str(&format!("\n## Design record\n\nPath: {path}\n"));
        if let Some((key, heading)) = wave {
            part.push_str(&format!("Wave: {key}\nSection: {heading}\n"));
        }
        part.push_str("-----\n");
        part.push_str(record);
        if !record.ends_with('\n') {
            part.push('\n');
        }
        part.push_str("-----\n");
    }
    part.push_str("\n## Units\n");
    if placed.is_empty() {
        part.push_str("\nNo unit yet.\n");
    }
    let mut blocks = vec![];
    for (i, (k, u)) in placed.iter().enumerate() {
        if i == cycle {
            part.push_str(&format!("\n{CYCLE}\n"));
        }
        // The unit's block, then the lines the block leaves out. Its mark carries the unit's `plan_digest` as
        // this one read gave it, else the digest of the block's structure as read (R25).
        let block = render::plan_block(k, u);
        let mark = match u["plan_digest"].as_str() {
            Some(stored) => stored.to_owned(),
            None => render::plan_digest(k, u),
        };
        blocks.push((k.clone(), mark));
        part.push('\n');
        part.push_str(&block);
        let tier = |n: &str| {
            let t = &u[n];
            let w = ["runtime", "model", "effort"].map(|m| t[m].as_str().unwrap_or_default());
            if t.is_object() {
                w.join(" ")
            } else {
                String::new()
            }
        };
        let estimate = u["estimate_lines"].as_u64().map(|n| format!("{n} lines"));
        for (label, value) in [
            ("Estimate", estimate.unwrap_or_default()),
            ("Implementer", tier("implementer")),
            ("Verifier", tier("verifier")),
        ] {
            if !value.is_empty() {
                part.push_str(&ended_line(&format!("{label}: {value}")));
            }
        }
    }
    let repositories: BTreeSet<&str> = placed
        .iter()
        .filter_map(|(_, u)| text(u, "repository"))
        .collect();
    let mut rest = "## Repositories\n\n".to_owned();
    if repositories.is_empty() {
        rest.push_str("No unit of the plan has a repository.\n");
    }
    let mut clones = vec![];
    let mut own = None;
    let one = fresh && repositories.len() == 1;
    for r in repositories {
        let clone = clone_of(s, r)?;
        let commit = object::fetch(s, &clone)?;
        if one {
            rest.push_str(&format!(
                "- {r}: the working directory (cwd), origin/main at {commit}\n"
            ));
            own = Some((r.to_owned(), clone, commit));
        } else {
            rest.push_str(&format!("- {r}: clone {clone}, origin/main at {commit}\n"));
            clones.push(clone);
        }
    }
    rest.push_str("\n## States now\n\n");
    for (k, u) in &placed {
        rest.push_str(&format!(
            "- unit {k}: {}\n",
            u["state"].as_str().unwrap_or_default()
        ));
    }
    for (k, c) in &criteria {
        rest.push_str(&format!(
            "- criterion {k}: {}\n",
            c["state"].as_str().unwrap_or_default()
        ));
    }
    Ok(Planned {
        part,
        rest,
        clones,
        own,
        blocks,
    })
}

#[cfg(test)]
mod tests {
    // spec: specs/ap/policy.md#R22
    #[test]
    fn a_page_look_avoids_every_writer_runtime_as_it_ran() {
        let dir = std::env::temp_dir().join(format!("ap-writer-runtimes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("u1")).unwrap();
        std::fs::write(
            dir.join("u1/1.amend.json.run.json"),
            r#"{"runtime":"codex"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("u1/x.amend.json.run.json"),
            r#"{"runtime":"other"}"#,
        )
        .unwrap();
        let mut policy = serde_json::json!({"routing": {"cross_family": true},
            "writer": {"runtime": "agy", "large": {"runtime": "agy"}, "directory": dir.to_string_lossy()}});
        let look = |page| super::Look {
            store: None,
            rid: "r",
            actor: crate::store::Actor {
                agent: "a",
                session: "s",
                role: "lead",
            },
            page,
            key: "u1",
            dir: dir.clone(),
        };
        assert_eq!(
            super::writer_runtimes(&policy, &look(true)),
            ["agy", "codex"]
        );
        // A plan look, or no cross_family: nothing avoided.
        assert!(super::writer_runtimes(&policy, &look(false)).is_empty());
        policy["routing"]["cross_family"] = serde_json::json!(false);
        assert!(super::writer_runtimes(&policy, &look(true)).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
    use super::*;

    // spec: specs/ap/unit-review.md#R4
    // spec: specs/ap/policy.md#R22
    #[test]
    fn quota_fallback_and_same_runtime_routes_preserve_permission_mode() {
        for runtime in ["agy", "codex"] {
            let requested = SelectedRoute {
                runtime: runtime.into(),
                model: "model-high".into(),
                effort: "high".into(),
                accounts: vec!["/account-1".into()],
            };
            let mut stage = Map::from_iter([
                ("account".into(), json!("/account-1")),
                ("permission_mode".into(), json!("auto")),
            ]);
            let original = stage.clone();
            apply_route(&mut stage, &requested, &requested);
            assert_eq!(stage, original);

            let selected = SelectedRoute {
                accounts: vec!["/account-2".into()],
                ..requested.clone()
            };
            apply_route(&mut stage, &requested, &selected);
            assert_eq!(stage["account"], "/account-2");
            assert_eq!(stage["permission_mode"], "auto");

            let claude = SelectedRoute {
                runtime: "claude".into(),
                ..requested
            };
            apply_route(&mut stage, &claude, &selected);
            assert_eq!(stage["permission_mode"], "bypassPermissions");
        }
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn reviewer_stage_expands_unpinned_agy_accounts_for_quota_fallback() {
        struct Probe;
        impl System for Probe {
            fn call(
                &mut self,
                program: &str,
                argv: &[String],
                _: &Value,
                _: u64,
            ) -> crate::host::Answer {
                assert_eq!(program, "env");
                let home = argv
                    .iter()
                    .find_map(|arg| arg.strip_prefix("HOME="))
                    .unwrap();
                let tag = std::fs::read_to_string(
                    Path::new(home).join(".gemini").join(crate::run::AGY_TOKEN),
                )
                .unwrap();
                let pct = if tag == "a" { 0.0 } else { 0.66 };
                let out = json!({"command": {"data": {"groups": [{"name": "Gemini Models", "buckets": [
                    {"window": "weekly", "remaining_fraction": pct, "disabled": false}
                ]}]}}});
                Ok(crate::host::Reply {
                    success: true,
                    exit: Some(0),
                    bytes: vec![],
                    stdout: out.to_string().into_bytes(),
                })
            }
        }

        let dir =
            std::env::temp_dir().join(format!("ap-reviewer-stage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (name, tag) in [("a", "a"), ("b", "b")] {
            let token = dir.join(name).join(".gemini").join(crate::run::AGY_TOKEN);
            std::fs::create_dir_all(token.parent().unwrap()).unwrap();
            std::fs::write(&token, tag).unwrap();
        }
        let a = dir.join("a").to_string_lossy().into_owned();
        let b = dir.join("b").to_string_lossy().into_owned();
        let policy = json!({
            "models": {"allowed": ["gemini-4-neon-high", "gpt-6.2-sol"], "never": []},
            "accounts": {"agy": [&a, &b], "codex": ["/codex-a", "/codex-b"]},
            "quota_routing": {
                "min_remaining_percent": 15,
                "tiers": {"large": [
                    {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"},
                    {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "high"}
                ]}
            }
        });
        let reviews = Map::new();
        let avoid_runtimes = ["agy".to_owned()];
        let avoid = quota::Avoid {
            runtimes: &avoid_runtimes,
            family: Some("google"),
        };

        let unpinned = Map::from_iter([
            ("runtime".into(), json!("agy")),
            ("model".into(), json!("gemini-4-neon-high")),
            ("effort".into(), json!("high")),
        ]);
        let stage = reviewer_stage(
            &mut Probe, None, &policy, &reviews, &unpinned, None, None, &avoid, None,
        )
        .unwrap();
        assert_eq!(stage["account"], b);
        assert_eq!(stage["permission_mode"], "bypassPermissions");
        assert!(!stage.contains_key("next_accounts"));

        let pinned = Map::from_iter([
            ("runtime".into(), json!("agy")),
            ("model".into(), json!("gemini-4-neon-high")),
            ("effort".into(), json!("high")),
            ("account".into(), json!(a)),
        ]);
        let stage = reviewer_stage(
            &mut Probe, None, &policy, &reviews, &pinned, None, None, &avoid, None,
        )
        .unwrap();
        assert_eq!(stage["account"], a);
        assert!(!stage.contains_key("next_accounts"));

        let codex = Map::from_iter([
            ("runtime".into(), json!("codex")),
            ("model".into(), json!("gpt-6.2-sol")),
            ("effort".into(), json!("high")),
            ("account".into(), json!("/codex-a")),
            ("permission_mode".into(), json!("bypassPermissions")),
        ]);
        let avoid_codex = quota::Avoid {
            runtimes: &["agy".to_owned(), "codex".to_owned()],
            family: None,
        };
        let stage = reviewer_stage(
            &mut Probe,
            None,
            &policy,
            &reviews,
            &codex,
            None,
            None,
            &avoid_codex,
            None,
        )
        .unwrap();
        assert_eq!(stage["account"], "/codex-a");
        assert!(!stage.contains_key("next_accounts"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
