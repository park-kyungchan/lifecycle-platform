//! The gate: waits on a pull request's head until its required checks are done, and the automatic
//! review too when the request names its reviewer, and prints one answer of what GitHub reported.
//! No reviewer is waited for unless named: the review of a unit is its own `verifier` stage. It decides nothing a person decides: it
//! resolves no thread, posts no status, merges nothing and calls no store. Its only writes are the
//! ready mark of a draft and the one toggle of draft and ready that asks for a review of the head.
use crate::host::{Answer, Failure, System, args, error, fail, require, text};
use serde_json::{Value, json};
use std::{ffi::OsString, io::Read, io::Write, process::ExitCode, time::Duration};

const LEAD_REVIEW: &str = "lead-review";
const MARKER: &str = "codex-review-state:v1";
const POLL: Duration = Duration::from_secs(30);
const MEMBERS: [&str; 6] = [
    "repository",
    "pull_request",
    "head",
    "autoreview",
    "check_minutes",
    "autoreview_minutes",
];
const VIEW: &str = "query($owner:String!,$name:String!,$n:Int!,$after:String){repository(owner:$owner,name:$name){pullRequest(number:$n){state isDraft headRefOid
commits(last:1){nodes{commit{oid statusCheckRollup{contexts(first:100,after:$after){pageInfo{hasNextPage endCursor} nodes{__typename
... on CheckRun{name status conclusion startedAt isRequired(pullRequestNumber:$n) checkSuite{workflowRun{url}}}
... on StatusContext{context state targetUrl isRequired(pullRequestNumber:$n)}}}}}}}
comments(last:100){nodes{author{__typename login} body}}}}}";
const THREADS: &str = "query($owner:String!,$name:String!,$n:Int!,$after:String){repository(owner:$owner,name:$name){pullRequest(number:$n){
reviewThreads(first:100,after:$after){pageInfo{hasNextPage endCursor} nodes{id isResolved path line
first:comments(first:1){totalCount nodes{author{__typename login} originalCommit{oid}}} last:comments(last:1){nodes{author{__typename login}}}}}}}}";

struct Request {
    repository: String,
    number: u64,
    head: Option<String>,
    login: Option<String>,
    check: Duration,
    review: Duration,
}
/// One reading of the pull request.
struct View {
    state: String,
    draft: bool,
    head: String,
    /// Every entry of a required check on the head (`{name, state, run}`), and the status
    /// `lead-review` with `judged: false`.
    checks: Vec<Value>,
    /// The `code_review` member of the last marker in a comment of the reviewer's login.
    marker: Value,
}

fn minutes(r: &Value, key: &str, default: u64) -> Result<Duration, Failure> {
    let m = match r.get(key) {
        None => default,
        Some(v) => v
            .as_u64()
            .filter(|m| (1..=1440).contains(m))
            .ok_or_else(|| error("invalid_input", key))?,
    };
    Ok(Duration::from_secs(m * 60))
}
fn request(r: &Value) -> Result<Request, Failure> {
    let o = r
        .as_object()
        .ok_or_else(|| error("invalid_input", "stdin"))?;
    if let Some(k) = o.keys().find(|k| !MEMBERS.contains(&k.as_str())) {
        return Err(error("invalid_input", k));
    }
    let repository = text(r, "repository")?;
    let part = |p: &str| {
        !p.is_empty()
            && !p.starts_with(['-', '@', '.'])
            && p.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    };
    let parts: Vec<&str> = repository.split('/').collect();
    require!(parts.len() == 2 && parts.iter().all(|p| part(p)) => "invalid_input", "repository");
    let number = r["pull_request"].as_u64().filter(|n| *n > 0);
    let number = number.ok_or_else(|| error("invalid_input", "pull_request"))?;
    let head = match r.get("head") {
        None => None,
        Some(_) => Some(text(r, "head")?.to_owned()),
    };
    let hex = |h: &String| {
        h.len() == 40
            && h.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    };
    require!(head.as_ref().is_none_or(hex) => "invalid_input", "head");
    let login = match r.get("autoreview") {
        None | Some(Value::Bool(false)) => None,
        Some(Value::String(l)) if !l.is_empty() && l.len() <= 100 => Some(l.clone()),
        Some(_) => return Err(error("invalid_input", "autoreview")),
    };
    Ok(Request {
        repository: repository.to_owned(),
        number,
        head,
        login,
        check: minutes(r, "check_minutes", 90)?,
        review: minutes(r, "autoreview_minutes", 40)?,
    })
}
/// The stage-token prefix required by `units.github.stage_tokens` (`specs/ap/unit-run.md` R41).
const STAGE_TOKEN_PREFIX: &str = "github_pat_";

/// Reads the host policy file as JSON (`Value::Null` when absent, unreadable, or non-JSON).
fn policy_of(s: &impl System) -> Value {
    let file = s
        .policy_file()
        .and_then(|p| s.read(&p.to_string_lossy()).ok());
    file.and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Calls `gh` for `repository` using `policy["units"]["github"]["stage_tokens"]` when mapped.
///
/// When `repository` is mapped in `units.github.stage_tokens` (`unit::object::member_of`), reads
/// the token file via `s.read`, validates strict `github_pat_` + 1..=255 ASCII alphanumeric/`_`
/// (after optional trailing `\r\n`/`\n` trim), fails closed with `stage_token_unreadable`
/// (`detail: {"reason": "read"|"form"}`) if unreadable or malformed (never falling back to
/// `$HOME/.config/gh`), and invokes `s.call_env("gh", args, input, ms, &[("GH_TOKEN", &token)])`.
/// When `repository` is unmapped in `stage_tokens`, delegates via `s.call_env("gh", ..., &[])`
/// (which inherits any ambient `GH_TOKEN` on `Host` and delegates to `call` on default fakes).
/// Valid JSON `stdout` is returned intact without truncation or redaction.
pub(crate) fn call_gh(
    s: &mut impl System,
    policy: &Value,
    repository: Option<&str>,
    args: &[String],
    input: &Value,
    ms: u64,
) -> Answer {
    let mapped = repository.and_then(|repo| {
        policy
            .pointer("/units/github/stage_tokens")
            .and_then(Value::as_object)
            .and_then(|m| crate::unit::object::member_of(m, repo))
            .map(|(_, v)| v)
    });
    let Some(entry) = mapped else {
        return s.call_env("gh", args, input, ms, &[]);
    };
    let unreadable = |reason: &str| {
        Err(fail(
            "stage_token_unreadable",
            "stage_token",
            json!({"reason": reason}),
        ))
    };
    let Some(path) = entry.as_str().filter(|p| !p.is_empty()) else {
        return unreadable("read");
    };
    let Ok(bytes) = s.read(path) else {
        return unreadable("read");
    };
    let text = match bytes.strip_suffix(b"\n") {
        Some(t) => t.strip_suffix(b"\r").unwrap_or(t),
        None => &bytes[..],
    };
    let rest = text.strip_prefix(STAGE_TOKEN_PREFIX.as_bytes());
    let ok = rest.is_some_and(|r| {
        (1..=255).contains(&r.len()) && r.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
    });
    if !ok {
        return unreadable("form");
    }
    let token = String::from_utf8_lossy(text).into_owned();
    s.call_env("gh", args, input, ms, &[("GH_TOKEN", &token)])
}

/// Calls `gh` using the host's `gh` login config directory without depending on `$HOME` and
/// without injecting `GH_TOKEN` from `units.github.stage_tokens`.
///
/// Reserved for `Actions: write` rerun endpoints (`gh run rerun` / `rerun-failed-jobs`) because
/// fine-grained `stage_tokens` have `Actions: read-only` (`github/README.md`). Resolves
/// `GH_CONFIG_DIR` from a non-empty `GH_CONFIG_DIR` in `s.environment()`, else
/// `s.home().join(".config/gh")` (from `/etc/passwd`, independent of `$HOME`), else
/// `"/root/.config/gh"`.
pub(crate) fn call_gh_host_login(
    s: &mut impl System,
    args: &[String],
    input: &Value,
    ms: u64,
) -> Answer {
    let gh_config_dir = s
        .environment()
        .into_iter()
        .rev()
        .find(|(k, _)| k == "GH_CONFIG_DIR")
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            s.home()
                .map(|h| h.join(".config/gh").to_string_lossy().into_owned())
                .unwrap_or_else(|| "/root/.config/gh".to_owned())
        });
    s.call_env("gh", args, input, ms, &[("GH_CONFIG_DIR", &gh_config_dir)])
}

/// A failed reading: `Fatal(cause)` when waiting cannot make it pass, `Transient` when it can,
/// and `Token(failure)` when `stage_tokens` failed closed.
enum Unread {
    Transient,
    Fatal(&'static str),
    Token(Failure),
}
/// One GraphQL read of the pull request.
fn graphql(
    s: &mut impl System,
    policy: &Value,
    q: &Request,
    query: &str,
    after: Option<&str>,
) -> Result<Value, Unread> {
    let (owner, name) = q.repository.split_once('/').ok_or(Unread::Transient)?;
    // `-f`: the owner and the name stay strings (a repository named `123` or `true`).
    let (owner, name, n) = (
        format!("owner={owner}"),
        format!("name={name}"),
        format!("n={}", q.number),
    );
    let mut a = args(&["api", "graphql", "-f", &owner, "-f", &name, "-F", &n]);
    if let Some(c) = after {
        a.extend(args(&["-f", &format!("after={c}")]));
    }
    a.extend(args(&["-f", &format!("query={query}")]));
    let reply = match call_gh(s, policy, Some(&q.repository), &a, &Value::Null, 60_000) {
        Ok(reply) => reply,
        Err(f) if f.code == "stage_token_unreadable" => return Err(Unread::Token(f)),
        Err(_) => {
            let started = s
                .call("gh", &args(&["--version"]), &Value::Null, 10_000)
                .is_ok();
            return Err(if started {
                Unread::Transient
            } else {
                Unread::Fatal("gh_not_started")
            });
        }
    };
    let v: Value = serde_json::from_slice(&reply.stdout).unwrap_or(Value::Null);
    let errors = v["errors"].as_array().into_iter().flatten();
    if errors.into_iter().any(|e| e["type"] == "NOT_FOUND") {
        return Err(Unread::Fatal("not_found"));
    }
    // `gh` exits 4 with this text when it has no login.
    if !reply.success && String::from_utf8_lossy(&reply.bytes).contains("gh auth login") {
        return Err(Unread::Fatal("no_login"));
    }
    match v.pointer("/data/repository/pullRequest") {
        Some(pr) if reply.success && pr.is_object() => Ok(pr.clone()),
        _ => Err(Unread::Transient),
    }
}
/// A login as the REST API spells it: a bot's carries `[bot]`, so a user cannot pass for one.
fn login(author: &Value) -> Value {
    match (author["__typename"].as_str(), author["login"].as_str()) {
        (Some("Bot"), Some(l)) => json!(format!("{l}[bot]")),
        (_, Some(l)) => json!(l),
        _ => Value::Null,
    }
}
/// The entries of a required check as judged here (`specs/ap/merge.md` R7): of the check runs of
/// one name on the head, the runs that concluded `SKIPPED` are set aside first (a skipped run is no
/// evidence either way: a draft's `pull_request` run is skipped beside the dispatched run), and of
/// the rest only the newest decides. A name whose runs are all `SKIPPED` is returned as one `PENDING`
/// entry, which every reader waits for. Only check runs are grouped (a status context is kept as it is). A
/// pending run without `startedAt` (queued) is newer than every started one; when a completed run
/// of a name has no `startedAt` the runs of that name cannot be ordered and every entry is judged,
/// as before; runs tied at the newest start are all judged. Order of first appearance is kept and
/// the members `started` and `check_run` are removed.
pub(crate) fn latest_per_name(entries: Vec<Value>) -> Vec<Value> {
    let run = |e: &Value| e["check_run"] == true;
    let name = |e: &Value| e["name"].as_str().unwrap_or_default().to_owned();
    let started = |e: &Value| e["started"].as_str().map(str::to_owned);
    let skipped = |e: &Value| e["state"] == "SKIPPED";
    let mut keep = vec![true; entries.len()];
    let mut waiting = vec![false; entries.len()];
    for (i, e) in entries.iter().enumerate() {
        if !run(e) {
            continue;
        }
        let named: Vec<&Value> = entries
            .iter()
            .filter(|o| run(o) && name(o) == name(e))
            .collect();
        let same: Vec<&Value> = named.iter().copied().filter(|o| !skipped(o)).collect();
        if same.is_empty() {
            // Only SKIPPED runs: one entry of the name remains, as a pending one, so that every
            // reader waits for it (the gate and the train alike) and none passes or fails it.
            let first = entries.iter().position(|o| run(o) && name(o) == name(e));
            keep[i] = first == Some(i);
            waiting[i] = keep[i];
            continue;
        }
        if skipped(e) {
            keep[i] = false;
            continue;
        }
        let unordered = same
            .iter()
            .any(|o| started(o).is_none() && o["state"] != "PENDING");
        if same.len() < 2 || unordered {
            continue;
        }
        keep[i] = if same.iter().any(|o| started(o).is_none()) {
            started(e).is_none()
        } else {
            started(e) == same.iter().filter_map(|o| started(o)).max()
        };
    }
    entries
        .into_iter()
        .zip(keep.into_iter().zip(waiting))
        .filter(|(_, (k, _))| *k)
        .map(|(mut e, (_, w))| {
            if let Some(o) = e.as_object_mut() {
                o.remove("started");
                o.remove("check_run");
                if w {
                    o.insert("state".to_owned(), json!("PENDING"));
                }
            }
            e
        })
        .collect()
}
fn view(s: &mut impl System, policy: &Value, q: &Request) -> Result<View, Unread> {
    let pr = graphql(s, policy, q, VIEW, None)?;
    let head = pr["headRefOid"]
        .as_str()
        .ok_or(Unread::Transient)?
        .to_owned();
    let mut commit = pr["commits"]["nodes"][0]["commit"].clone();
    let mut checks = vec![];
    // A rollup of another commit is no reading of the head: its checks wait. Every page of the
    // entries is read; a reading that could not be completed is no reading.
    let mut pages = 0;
    while commit["oid"] == head.as_str() {
        let contexts = &commit["statusCheckRollup"]["contexts"];
        let nodes = contexts["nodes"].as_array();
        // The status `lead-review` is the output of the accept, not a check before the review: it
        // is listed with `judged: false` and not judged. A check run of that name is judged.
        for c in nodes.into_iter().flatten() {
            let status = c["__typename"] == "StatusContext" && c["context"] == LEAD_REVIEW;
            if c["isRequired"] != true && !status {
                continue;
            }
            let state = match (c["status"].as_str(), c["state"].as_str()) {
                (Some("COMPLETED"), _) => c["conclusion"].clone(),
                (Some(_), _) | (None, Some("PENDING" | "EXPECTED")) => json!("PENDING"),
                (None, _) => c["state"].clone(),
            };
            let name = c.get("name").unwrap_or(&c["context"]);
            let run = c["checkSuite"]["workflowRun"]["url"].clone();
            let run = if run.is_null() {
                c["targetUrl"].clone()
            } else {
                run
            };
            let mut entry = json!({"name": name, "state": state, "run": run});
            if c["__typename"] == "CheckRun" {
                entry["check_run"] = json!(true);
                if let Some(started) = c["startedAt"].as_str() {
                    entry["started"] = json!(started);
                }
            }
            if status {
                entry["judged"] = json!(false);
            }
            checks.push(entry);
        }
        if contexts["pageInfo"]["hasNextPage"] != true {
            break;
        }
        // More entries and no cursor to read them with: no reading.
        let cursor = contexts["pageInfo"]["endCursor"]
            .as_str()
            .ok_or(Unread::Transient)?;
        pages += 1;
        if pages == 50 {
            return Err(Unread::Transient);
        }
        commit =
            graphql(s, policy, q, VIEW, Some(cursor))?["commits"]["nodes"][0]["commit"].clone();
        if commit["oid"] != head.as_str() {
            return Err(Unread::Transient);
        }
    }
    let checks = latest_per_name(checks);
    let mut marker = Value::Null;
    for c in pr["comments"]["nodes"].as_array().into_iter().flatten() {
        let body = c["body"].as_str().unwrap_or("");
        if q.login.as_deref().is_none_or(|l| login(&c["author"]) != l) {
            continue;
        }
        // Of the marker's occurrences in one comment, the last one that parses counts.
        for (at, _) in body.match_indices(MARKER) {
            let rest = body[at + MARKER.len()..].trim_start();
            let parsed = serde_json::Deserializer::from_str(rest)
                .into_iter::<Value>()
                .next();
            if let Some(Ok(v)) = parsed {
                marker = v["code_review"].clone();
            }
        }
    }
    Ok(View {
        state: pr["state"].as_str().ok_or(Unread::Transient)?.to_owned(),
        draft: pr["isDraft"].as_bool().ok_or(Unread::Transient)?,
        head,
        checks,
        marker,
    })
}
/// Every unresolved review thread, and the number of threads, resolved or not, whose first comment
/// is the reviewer's and was made on `head` (`originalCommit`: the commit the comment was made on,
/// where `commit` follows it to a later head); both `null` when a page could not be read, and the
/// number also without a reviewer's login.
fn threads(
    s: &mut impl System,
    policy: &Value,
    q: &Request,
    head: &str,
) -> Result<(Value, Value), Failure> {
    let (mut list, mut after, mut on_head) = (vec![], None::<String>, 0);
    for _ in 0..50 {
        let pr = match graphql(s, policy, q, THREADS, after.as_deref()) {
            Ok(pr) => pr,
            Err(Unread::Token(f)) => return Err(f),
            Err(_) => return Ok((Value::Null, Value::Null)),
        };
        let page = &pr["reviewThreads"];
        for t in page["nodes"].as_array().into_iter().flatten() {
            let first = &t["first"]["nodes"][0];
            if q.login
                .as_deref()
                .is_some_and(|l| login(&first["author"]) == l)
                && first["originalCommit"]["oid"] == head
            {
                on_head += 1;
            }
            if t["isResolved"] == true {
                continue;
            }
            let last = login(&t["last"]["nodes"][0]["author"]);
            list.push(json!({"id": t["id"], "path": t["path"], "line": t["line"],
                "author": login(&t["first"]["nodes"][0]["author"]),
                "answered": q.login.as_deref().is_none_or(|l| last != l),
                "comments": t["first"]["totalCount"]}));
        }
        match page["pageInfo"]["endCursor"].as_str() {
            Some(c) if page["pageInfo"]["hasNextPage"] == true => after = Some(c.to_owned()),
            _ => {
                return Ok((
                    json!(list),
                    q.login.as_ref().map_or(Value::Null, |_| json!(on_head)),
                ));
            }
        }
    }
    Ok((Value::Null, Value::Null))
}
fn ready(s: &mut impl System, policy: &Value, q: &Request, undo: bool) -> Result<bool, Failure> {
    let mut a = args(&["pr", "ready", &q.number.to_string(), "-R", &q.repository]);
    if undo {
        a.push("--undo".to_owned());
    }
    match call_gh(s, policy, Some(&q.repository), &a, &Value::Null, 60_000) {
        Ok(r) => Ok(r.success),
        Err(f) if f.code == "stage_token_unreadable" => Err(f),
        Err(_) => Ok(false),
    }
}
/// The numeric workflow run id of a GitHub Actions run URL (`.../actions/runs/<id>[/...]`).
pub(crate) fn workflow_run_id(url: &str) -> Option<&str> {
    let rest = url.split_once("/actions/runs/")?.1;
    let id = rest.split(['/', '?', '#']).next()?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}
/// Inspects the jobs of a failed workflow run via GitHub REST API: returns `Some(run_id)` when
/// the required check's job has `steps: []` (runner outage / billing cap — never started).
fn job_not_started(
    s: &mut impl System,
    policy: &Value,
    q: &Request,
    check: &Value,
) -> Result<Option<String>, Failure> {
    if check["state"] != "FAILURE" {
        return Ok(None);
    }
    let Some(name) = check["name"].as_str() else {
        return Ok(None);
    };
    let Some(run_id) = check["run"].as_str().and_then(workflow_run_id) else {
        return Ok(None);
    };
    let path = format!(
        "repos/{}/actions/runs/{run_id}/jobs?per_page=100",
        q.repository
    );
    let reply = match call_gh(
        s,
        policy,
        Some(&q.repository),
        &args(&["api", &path]),
        &Value::Null,
        60_000,
    ) {
        Ok(r) => r,
        Err(f) if f.code == "stage_token_unreadable" => return Err(f),
        Err(_) => return Ok(None),
    };
    if !reply.success {
        return Ok(None);
    }
    let Ok(v) = serde_json::from_slice::<Value>(&reply.stdout) else {
        return Ok(None);
    };
    let Some(jobs) = v["jobs"].as_array() else {
        return Ok(None);
    };
    let Some(job) = jobs.iter().rev().find(|j| j["name"].as_str() == Some(name)) else {
        return Ok(None);
    };
    Ok(job["steps"]
        .as_array()
        .is_some_and(Vec::is_empty)
        .then(|| run_id.to_owned()))
}
/// The exit code of each end.
fn status(end: &str) -> u8 {
    match end {
        "passed" => 0,
        "merged" | "closed" | "head_differs" | "head_moved" => 10,
        "check_failed" | "check_not_started" | "check_timeout" => 11,
        _ => 12,
    }
}
/// The results of the check `rust` on `head` itself, for a draft before its verifier: the pull
/// request's list of checks leaves out those of a dispatched run. One pending entry while a workflow
/// run of the head has not ended or a list cannot be read, so that nothing is judged or started
/// beside a run; none when the head has no result.
fn head_checks(
    s: &mut impl System,
    policy: &Value,
    q: &Request,
    head: &str,
) -> Result<Vec<Value>, Failure> {
    let mut read = |path: String, list: &str| {
        let a = args(&["api", &format!("repos/{}/{path}", q.repository)]);
        match call_gh(s, policy, Some(&q.repository), &a, &Value::Null, 60_000) {
            Err(f) if f.code == "stage_token_unreadable" => Err(f),
            Ok(r) if r.success => Ok(serde_json::from_slice::<Value>(&r.stdout)
                .ok()
                .and_then(|v| v[list].as_array().cloned())),
            _ => Ok(None),
        }
    };
    let runs = read(
        format!("actions/runs?head_sha={head}&per_page=100"),
        "workflow_runs",
    )?;
    let checks = read(
        format!("commits/{head}/check-runs?check_name=rust&per_page=100"),
        "check_runs",
    )?;
    match (runs, checks) {
        (Some(runs), Some(checks)) if runs.iter().all(|r| r["status"] == "completed") => {
            let mut found = crate::merge::rust_checks(&checks);
            found.retain(|c| c["state"] != "PENDING");
            Ok(found)
        }
        _ => Ok(vec![
            json!({"name": "rust", "state": "PENDING", "run": null}),
        ]),
    }
}
/// Dispatches the hosted run of a draft's `head` on its branch (`specs/ap/ci.md` R10) with the host's
/// login; false when the hosting service refuses it, as for a workflow without that trigger.
fn dispatch(s: &mut impl System, q: &Request, branch: &str, head: &str) -> bool {
    let (n, h) = (format!("pull_request={}", q.number), format!("head={head}"));
    let mut a = args(&["workflow", "run", "rust.yml", "--repo", &q.repository]);
    a.extend(args(&["--ref", branch, "-f", &n, "-f", &h]));
    call_gh_host_login(s, &a, &Value::Null, 60_000).is_ok_and(|r| r.success)
}
/// Blocks until one end of the closed list: `passed`, `merged`, `closed`, `head_differs`,
/// `head_moved`, `check_failed`, `check_not_started`, `check_timeout`, `ready_failed`, `github_unreadable`.
pub fn execute(s: &mut impl System, r: &Value) -> Result<(Value, u8), Failure> {
    wait(s, r, None)
}
/// `execute` before a verifier round (`specs/ap/unit-run.md` R17): a draft stays a draft while its
/// head has a result, a run in progress, or a run this call could dispatch on `branch`.
pub(crate) fn execute_draft(
    s: &mut impl System,
    r: &Value,
    branch: &str,
) -> Result<(Value, u8), Failure> {
    wait(s, r, Some(branch))
}
fn wait(s: &mut impl System, r: &Value, branch: Option<&str>) -> Result<(Value, u8), Failure> {
    let q = request(r)?;
    let policy = policy_of(s);
    let mut a = json!({"end": null, "repository": q.repository, "pull_request": q.number,
        "head": null, "marked_ready": false, "checks": [],
        "autoreview": {"login": q.login, "state": if q.login.is_some() { "waiting" } else { "off" },
            "commit": null, "has_unresolved_findings": null, "toggled": false, "threads_on_head": null}});
    let mut deadline = s.now() + q.check;
    // The head GitHub reported at the first reading; a caller's `head` is only compared with it.
    let (mut head, mut reviewing, mut dispatched) = (None::<String>, false, false);
    let end = loop {
        let v = match view(s, &policy, &q) {
            Ok(v) => v,
            Err(Unread::Token(f)) => return Err(f),
            // A cause that cannot pass, at the first reading, ends at once.
            Err(Unread::Fatal(cause)) if head.is_none() => {
                a["unreadable"] = json!(cause);
                break "github_unreadable";
            }
            Err(Unread::Fatal(cause)) if s.now() >= deadline => {
                a["unreadable"] = json!(cause);
                break "github_unreadable";
            }
            Err(Unread::Transient) if s.now() >= deadline => {
                a["unreadable"] = json!("no_answer");
                break "github_unreadable";
            }
            Err(_) => {
                s.pause(POLL);
                continue;
            }
        };
        let h = head.get_or_insert_with(|| v.head.clone());
        a["head"] = json!(h);
        match v.state.as_str() {
            "MERGED" => break "merged",
            "CLOSED" => break "closed",
            _ if q.head.as_ref().is_some_and(|e| e != h) => {
                a["expected"] = json!(q.head);
                break "head_differs";
            }
            _ if *h != v.head => {
                a["head_now"] = json!(v.head);
                break "head_moved";
            }
            _ => (),
        }
        let mut checks = v.checks;
        if v.draft && a["marked_ready"] == false {
            let own = match branch {
                None => None,
                Some(b) => {
                    let found = head_checks(s, &policy, &q, h)?;
                    dispatched = dispatched || (found.is_empty() && dispatch(s, &q, b, h));
                    (dispatched || !found.is_empty()).then_some(found)
                }
            };
            let Some(own) = own else {
                // Mark a draft pull request ready once so the hosting service runs the required check.
                if !ready(s, &policy, &q, false)? {
                    break "ready_failed";
                }
                a["marked_ready"] = json!(true);
                continue;
            };
            checks = own;
        }
        // The checks are judged at every reading, also while the gate waits for the review: a
        // rerun that is pending is waited for (until the bound of the phase).
        a["checks"] = json!(checks);
        // A check whose runs are all SKIPPED has no evidence either way: `latest_per_name` returns
        // it as a pending one, which waits, ready mark or not (`specs/ap/merge.md` R7).
        let waits = |c: &Value| c["state"] == "PENDING";
        let judged: Vec<_> = checks.iter().filter(|c| c["judged"] != false).collect();
        let bad = judged.iter().find(|c| c["state"] != "SUCCESS" && !waits(c));
        if let Some(c) = bad {
            a["failed_check"] = (*c).clone();
            if let Some(run_id) = job_not_started(s, &policy, &q, c)? {
                a["run_id"] = json!(run_id);
                break "check_not_started";
            }
            break "check_failed";
        }
        if judged.is_empty() || judged.iter().any(|c| waits(c)) {
            if s.now() >= deadline {
                break "check_timeout";
            }
            s.pause(POLL);
            continue;
        }
        if q.login.is_none() {
            break "passed";
        }
        if !reviewing {
            (reviewing, deadline) = (true, s.now() + q.review);
            // A push to a ready pull request is not reviewed: when the summary names another
            // commit, draft and ready once, unless this gate's own ready mark asked for a review.
            if v.marker["commit_sha"] != v.head.as_str() && a["marked_ready"] == false {
                if !ready(s, &policy, &q, true)? {
                    break "ready_failed";
                }
                // After the draft mark, ready is tried three times before the answer says so.
                let mut back = ready(s, &policy, &q, false)?;
                for _ in 0..2 {
                    if back {
                        break;
                    }
                    s.pause(POLL);
                    back = ready(s, &policy, &q, false)?;
                }
                if !back {
                    a["left_draft"] = json!(true);
                    break "ready_failed";
                }
                a["autoreview"]["toggled"] = json!(true);
            }
        }
        let m = &v.marker;
        if m["commit_sha"] == v.head.as_str() && m["status"] == "completed" {
            a["autoreview"]["state"] = json!("completed");
            a["autoreview"]["commit"] = m["commit_sha"].clone();
            a["autoreview"]["has_unresolved_findings"] = m["has_unresolved_findings"].clone();
            break "passed";
        }
        if s.now() >= deadline {
            // Not a failure: the answer says the review did not complete in time.
            a["autoreview"]["state"] = json!("timeout");
            break "passed";
        }
        s.pause(POLL);
    };
    a["end"] = json!(end);
    (a["threads"], a["autoreview"]["threads_on_head"]) = match &head {
        Some(head) if end != "github_unreadable" => threads(s, &policy, &q, head)?,
        _ => (Value::Null, Value::Null),
    };
    Ok((a, status(end)))
}
pub fn cli(argv: &[OsString]) -> ExitCode {
    let result = (|| {
        require!(argv.is_empty() => "usage", "args");
        let mut bytes = vec![];
        std::io::stdin()
            .take(crate::host::LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| error("io_error", "stdin"))?;
        require!(bytes.len() as u64 <= crate::host::LIMIT => "input_too_large", "stdin");
        let r: Value =
            serde_json::from_slice(&bytes).map_err(|_| error("invalid_input", "stdin"))?;
        execute(&mut crate::host::Host, &r)
    })();
    let (line, code, out) = match result {
        Ok((v, status)) => (v, status, true),
        Err(e) => (
            json!({"error":{"code":e.code,"field":e.field,"detail":e.detail}}),
            2,
            false,
        ),
    };
    let written = if out {
        writeln!(std::io::stdout(), "{line}")
    } else {
        writeln!(std::io::stderr(), "{line}")
    };
    ExitCode::from(if written.is_err() { 4 } else { code })
}

#[cfg(test)]
mod tests {
    use super::{call_gh, call_gh_host_login, workflow_run_id};
    use crate::host::{Answer, Reply, System};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    type EnvCall = (String, Vec<String>, Value, Vec<(String, String)>);

    #[derive(Default)]
    struct Fake {
        files: BTreeMap<String, Vec<u8>>,
        calls: Vec<EnvCall>,
        reply_stdout: Vec<u8>,
        env: Vec<(String, String)>,
        passwd_home: Option<PathBuf>,
    }
    impl System for Fake {
        fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
            self.calls
                .push((program.into(), args.to_vec(), input.clone(), vec![]));
            Ok(Reply {
                success: true,
                exit: Some(0),
                bytes: self.reply_stdout.clone(),
                stdout: self.reply_stdout.clone(),
            })
        }
        fn call_env(
            &mut self,
            program: &str,
            args: &[String],
            input: &Value,
            _ms: u64,
            env: &[(&str, &str)],
        ) -> Answer {
            self.calls.push((
                program.into(),
                args.to_vec(),
                input.clone(),
                env.iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            ));
            Ok(Reply {
                success: true,
                exit: Some(0),
                bytes: self.reply_stdout.clone(),
                stdout: self.reply_stdout.clone(),
            })
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.env.clone()
        }
        fn home(&self) -> Option<PathBuf> {
            self.passwd_home.clone()
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| std::io::ErrorKind::NotFound.into())
        }
    }

    #[test]
    fn workflow_run_id_extracts_numeric_id() {
        assert_eq!(
            workflow_run_id("https://github.com/o/r/actions/runs/123456/job/789"),
            Some("123456")
        );
        assert_eq!(
            workflow_run_id("https://github.com/o/r/actions/runs/99?foo=1"),
            Some("99")
        );
        assert_eq!(
            workflow_run_id("https://github.com/o/r/actions/runs/abc"),
            None
        );
        assert_eq!(workflow_run_id("https://example.invalid/1"), None);
    }

    #[test]
    fn call_gh_injects_stage_token_and_fails_closed() {
        let valid = format!("github_pat_{}", "a".repeat(30));
        let token_path = "/secrets/repo.token";
        let policy = json!({
            "units": {
                "github": {
                    "stage_tokens": {
                        "owner/repo": token_path
                    }
                }
            }
        });
        let big_json = format!(r#"{{"ok":true,"pad":"{}"}}"#, "x".repeat(300));
        let mut s = Fake {
            files: BTreeMap::from([(token_path.into(), format!("{valid}\r\n").into_bytes())]),
            reply_stdout: big_json.as_bytes().to_vec(),
            ..Default::default()
        };
        let argv = vec!["api".into(), "repos/owner/repo".into()];
        let reply = call_gh(
            &mut s,
            &policy,
            Some("owner/repo"),
            &argv,
            &Value::Null,
            30_000,
        )
        .expect("mapped valid token");
        assert_eq!(reply.stdout, big_json.as_bytes());
        assert_eq!(s.calls.len(), 1);
        assert_eq!(s.calls[0].0, "gh");
        assert_eq!(s.calls[0].1, argv);
        assert_eq!(s.calls[0].3, vec![("GH_TOKEN".into(), valid.clone())]);

        // Unreadable token file fails closed with reason "read" and zero gh calls.
        let mut s_missing = Fake::default();
        let err = call_gh(
            &mut s_missing,
            &policy,
            Some("owner/repo"),
            &argv,
            &Value::Null,
            30_000,
        )
        .err()
        .expect("missing token must fail");
        assert_eq!(err.code, "stage_token_unreadable");
        assert_eq!(err.detail, json!({"reason": "read"}));
        assert!(s_missing.calls.is_empty());

        // Malformed tokens (including gh[opsur]_ login tokens) fail closed with reason "form".
        let bad_login = format!("ghp_{}", "c".repeat(36));
        let bad_long = format!("github_pat_{}", "a".repeat(256));
        for bad in [
            bad_login.as_str(),
            "",
            "github_pat_",
            "github_pat_a-b",
            bad_long.as_str(),
        ] {
            let mut s_bad = Fake {
                files: BTreeMap::from([(token_path.into(), format!("{bad}\n").into_bytes())]),
                ..Default::default()
            };
            let err = call_gh(
                &mut s_bad,
                &policy,
                Some("owner/repo"),
                &argv,
                &Value::Null,
                30_000,
            )
            .err()
            .expect("malformed token must fail");
            assert_eq!(err.code, "stage_token_unreadable", "{bad}");
            assert_eq!(err.detail, json!({"reason": "form"}), "{bad}");
            assert!(s_bad.calls.is_empty());
        }

        // Unmapped repository delegates with empty env.
        let mut s_unmapped = Fake::default();
        call_gh(
            &mut s_unmapped,
            &policy,
            Some("owner/other"),
            &argv,
            &Value::Null,
            30_000,
        )
        .expect("unmapped delegates");
        assert_eq!(s_unmapped.calls.len(), 1);
        assert!(s_unmapped.calls[0].3.is_empty());
    }

    #[test]
    fn call_gh_host_login_resolves_config_dir_without_home() {
        let argv = vec!["run".into(), "rerun".into(), "42".into(), "--failed".into()];

        // 1. Explicit non-empty GH_CONFIG_DIR wins even when HOME points elsewhere.
        let mut s_env = Fake {
            env: vec![
                ("HOME".into(), "/nonexistent-empty-home".into()),
                ("GH_CONFIG_DIR".into(), "/custom/gh-config".into()),
            ],
            passwd_home: Some(PathBuf::from("/srv/ap")),
            ..Default::default()
        };
        call_gh_host_login(&mut s_env, &argv, &Value::Null, 30_000).expect("explicit config dir");
        assert_eq!(s_env.calls.len(), 1);
        assert_eq!(s_env.calls[0].0, "gh");
        assert_eq!(s_env.calls[0].1, argv);
        assert_eq!(
            s_env.calls[0].3,
            vec![("GH_CONFIG_DIR".into(), "/custom/gh-config".into())]
        );

        // 2. Empty or absent GH_CONFIG_DIR falls back to System::home() (/.config/gh), ignoring $HOME.
        let mut s_passwd = Fake {
            env: vec![
                ("HOME".into(), "/nonexistent-empty-home".into()),
                ("GH_CONFIG_DIR".into(), String::new()),
            ],
            passwd_home: Some(PathBuf::from("/srv/ap")),
            ..Default::default()
        };
        call_gh_host_login(&mut s_passwd, &argv, &Value::Null, 30_000).expect("passwd home");
        assert_eq!(
            s_passwd.calls[0].3,
            vec![("GH_CONFIG_DIR".into(), "/srv/ap/.config/gh".into())]
        );

        // 3. Absent GH_CONFIG_DIR and None System::home() falls back to /root/.config/gh.
        let mut s_default = Fake {
            env: vec![("HOME".into(), "/nonexistent-empty-home".into())],
            passwd_home: None,
            ..Default::default()
        };
        call_gh_host_login(&mut s_default, &argv, &Value::Null, 30_000).expect("root fallback");
        assert_eq!(
            s_default.calls[0].3,
            vec![("GH_CONFIG_DIR".into(), "/root/.config/gh".into())]
        );
    }
}
