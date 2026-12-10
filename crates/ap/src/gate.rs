//! The gate: waits on a pull request's head until its required checks are done, and the automatic
//! review too when the request names its reviewer, and prints one answer of what GitHub reported.
//! No reviewer is waited for unless named: the review of a unit is its own `verifier` stage. It decides nothing a person decides: it
//! resolves no thread, posts no status, merges nothing and calls no store. Its only writes are the
//! ready mark of a draft and the one toggle of draft and ready that asks for a review of the head.
//! `ap gate merge` (`specs/ap/gate.md` R1-R4) is the exception: it re-levels, carries a review,
//! posts `lead-review` `success` for a store-verified accept and merges.
use crate::host::{Failure, System, args, error, fail, require, text};
use crate::review::{self, GIT_SAFE};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::Read,
    io::Write,
    os::unix::fs::DirBuilderExt,
    path::{Component, Path, PathBuf},
    process::ExitCode,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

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
/// A failed reading: `Some(cause)` when waiting cannot make it pass, `None` when it can.
type Unread = Option<&'static str>;
/// One GraphQL read of the pull request.
fn graphql(
    s: &mut impl System,
    q: &Request,
    query: &str,
    after: Option<&str>,
) -> Result<Value, Unread> {
    let (owner, name) = q.repository.split_once('/').ok_or(None)?;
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
    let Ok(reply) = s.call("gh", &a, &Value::Null, 60_000) else {
        let started = s
            .call("gh", &args(&["--version"]), &Value::Null, 10_000)
            .is_ok();
        return Err((!started).then_some("gh_not_started"));
    };
    let v: Value = serde_json::from_slice(&reply.stdout).unwrap_or(Value::Null);
    let errors = v["errors"].as_array().into_iter().flatten();
    if errors.into_iter().any(|e| e["type"] == "NOT_FOUND") {
        return Err(Some("not_found"));
    }
    // `gh` exits 4 with this text when it has no login.
    if !reply.success && String::from_utf8_lossy(&reply.bytes).contains("gh auth login") {
        return Err(Some("no_login"));
    }
    match v.pointer("/data/repository/pullRequest") {
        Some(pr) if reply.success && pr.is_object() => Ok(pr.clone()),
        _ => Err(None),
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
/// The entries of a required check as GitHub judges them: of the check runs of one name on the
/// head, only the newest decides (`specs/ap/merge.md` R7). A pull request opened as a draft has the
/// draft run's `SKIPPED` check run beside the one of the run after its ready mark; that older entry
/// is not judged. Only check runs are grouped (a status context is kept as it is). A pending run
/// without `startedAt` (queued) is newer than every started one; when a completed run of a name
/// has no `startedAt` the runs of that name cannot be ordered and every entry is judged, as
/// before; runs tied at the newest start are all judged. Order of first appearance is kept and the
/// members `started` and `check_run` are removed.
pub(crate) fn latest_per_name(entries: Vec<Value>) -> Vec<Value> {
    let run = |e: &Value| e["check_run"] == true;
    let name = |e: &Value| e["name"].as_str().unwrap_or_default().to_owned();
    let started = |e: &Value| e["started"].as_str().map(str::to_owned);
    let mut keep = vec![true; entries.len()];
    for (i, e) in entries.iter().enumerate() {
        if !run(e) {
            continue;
        }
        let same: Vec<&Value> = entries
            .iter()
            .filter(|o| run(o) && name(o) == name(e))
            .collect();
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
        .zip(keep)
        .filter(|(_, k)| *k)
        .map(|(mut e, _)| {
            if let Some(o) = e.as_object_mut() {
                o.remove("started");
                o.remove("check_run");
            }
            e
        })
        .collect()
}
fn view(s: &mut impl System, q: &Request) -> Result<View, Unread> {
    let pr = graphql(s, q, VIEW, None)?;
    let head = pr["headRefOid"].as_str().ok_or(None)?.to_owned();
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
        let cursor = contexts["pageInfo"]["endCursor"].as_str().ok_or(None)?;
        pages += 1;
        if pages == 50 {
            return Err(None);
        }
        commit = graphql(s, q, VIEW, Some(cursor))?["commits"]["nodes"][0]["commit"].clone();
        if commit["oid"] != head.as_str() {
            return Err(None);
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
        state: pr["state"].as_str().ok_or(None)?.to_owned(),
        draft: pr["isDraft"].as_bool().ok_or(None)?,
        head,
        checks,
        marker,
    })
}
/// Every unresolved review thread, and the number of threads, resolved or not, whose first comment
/// is the reviewer's and was made on `head` (`originalCommit`: the commit the comment was made on,
/// where `commit` follows it to a later head); both `null` when a page could not be read, and the
/// number also without a reviewer's login.
fn threads(s: &mut impl System, q: &Request, head: &str) -> (Value, Value) {
    let (mut list, mut after, mut on_head) = (vec![], None::<String>, 0);
    for _ in 0..50 {
        let Ok(pr) = graphql(s, q, THREADS, after.as_deref()) else {
            return (Value::Null, Value::Null);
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
                return (
                    json!(list),
                    q.login.as_ref().map_or(Value::Null, |_| json!(on_head)),
                );
            }
        }
    }
    (Value::Null, Value::Null)
}
fn ready(s: &mut impl System, q: &Request, undo: bool) -> bool {
    let mut a = args(&["pr", "ready", &q.number.to_string(), "-R", &q.repository]);
    if undo {
        a.push("--undo".to_owned());
    }
    s.call("gh", &a, &Value::Null, 60_000)
        .is_ok_and(|r| r.success)
}
/// The numeric workflow run id of a GitHub Actions run URL (`.../actions/runs/<id>[/...]`).
fn workflow_run_id(url: &str) -> Option<&str> {
    let rest = url.split_once("/actions/runs/")?.1;
    let id = rest.split(['/', '?', '#']).next()?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}
/// Inspects the jobs of a failed workflow run via GitHub REST API: returns `Some(run_id)` when
/// the required check's job has `steps: []` (runner outage / billing cap — never started).
fn job_not_started(s: &mut impl System, q: &Request, check: &Value) -> Option<String> {
    if check["state"] != "FAILURE" {
        return None;
    }
    let name = check["name"].as_str()?;
    let run_id = check["run"].as_str().and_then(workflow_run_id)?;
    let path = format!(
        "repos/{}/actions/runs/{run_id}/jobs?per_page=100",
        q.repository
    );
    let reply = s
        .call("gh", &args(&["api", &path]), &Value::Null, 60_000)
        .ok()?;
    if !reply.success {
        return None;
    }
    let v: Value = serde_json::from_slice(&reply.stdout).ok()?;
    let jobs = v["jobs"].as_array()?;
    let job = jobs
        .iter()
        .rev()
        .find(|j| j["name"].as_str() == Some(name))?;
    job["steps"]
        .as_array()
        .is_some_and(Vec::is_empty)
        .then(|| run_id.to_owned())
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
/// Blocks until one end of the closed list: `passed`, `merged`, `closed`, `head_differs`,
/// `head_moved`, `check_failed`, `check_not_started`, `check_timeout`, `ready_failed`, `github_unreadable`.
pub fn execute(s: &mut impl System, r: &Value) -> Result<(Value, u8), Failure> {
    let q = request(r)?;
    let mut a = json!({"end": null, "repository": q.repository, "pull_request": q.number,
        "head": null, "marked_ready": false, "checks": [],
        "autoreview": {"login": q.login, "state": if q.login.is_some() { "waiting" } else { "off" },
            "commit": null, "has_unresolved_findings": null, "toggled": false, "threads_on_head": null}});
    let mut deadline = s.now() + q.check;
    // The head GitHub reported at the first reading; a caller's `head` is only compared with it.
    let (mut head, mut reviewing) = (None::<String>, false);
    let end = loop {
        let v = match view(s, &q) {
            Ok(v) => v,
            // A cause that cannot pass, at the first reading, ends at once.
            Err(Some(cause)) if head.is_none() => {
                a["unreadable"] = json!(cause);
                break "github_unreadable";
            }
            Err(cause) if s.now() >= deadline => {
                a["unreadable"] = json!(cause.unwrap_or("no_answer"));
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
        if v.draft && a["marked_ready"] == false {
            // Mark a draft pull request ready once so the hosting service runs the required check.
            if !ready(s, &q, false) {
                break "ready_failed";
            }
            a["marked_ready"] = json!(true);
            continue;
        }
        // The checks are judged at every reading, also while the gate waits for the review: a
        // rerun that is pending is waited for (until the bound of the phase).
        a["checks"] = json!(v.checks);
        // After this gate's ready mark, a check whose only entry is the draft run's SKIPPED one
        // waits for the run the mark starts (`specs/ap/merge.md` R7).
        let waits = |c: &Value| {
            c["state"] == "PENDING" || (a["marked_ready"] == true && c["state"] == "SKIPPED")
        };
        let judged: Vec<_> = v.checks.iter().filter(|c| c["judged"] != false).collect();
        let bad = judged.iter().find(|c| c["state"] != "SUCCESS" && !waits(c));
        if let Some(c) = bad {
            a["failed_check"] = (*c).clone();
            if let Some(run_id) = job_not_started(s, &q, c) {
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
                if !ready(s, &q, true) {
                    break "ready_failed";
                }
                // After the draft mark, ready is tried three times before the answer says so.
                let mut back = ready(s, &q, false);
                for _ in 0..2 {
                    if back {
                        break;
                    }
                    s.pause(POLL);
                    back = ready(s, &q, false);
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
        Some(head) if end != "github_unreadable" => threads(s, &q, head),
        _ => (Value::Null, Value::Null),
    };
    Ok((a, status(end)))
}
const MERGE_MEMBERS: [&str; 11] = [
    "repository",
    "pull_request",
    "head",
    "max_rounds",
    "check_minutes",
    "autoreview",
    "autoreview_minutes",
    "store",
    "clone",
    "remote",
    "scratch_dir",
];
static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

struct MergeRequest {
    repository: String,
    number: u64,
    head: String,
    max_rounds: u64,
    check_minutes: u64,
    login: Option<String>,
    autoreview_minutes: u64,
    store: Option<String>,
    clone: Option<String>,
    remote: String,
    scratch_dir: Option<String>,
}
struct ScratchDir(PathBuf);
impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn abs_clean_path(r: &Value, key: &str) -> Result<Option<String>, Failure> {
    let Some(_) = r.get(key) else {
        return Ok(None);
    };
    let s = text(r, key)?;
    let p = Path::new(s);
    require!(
        p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir)) => "invalid_input",
        key
    );
    Ok(Some(s.to_owned()))
}
fn hex40(h: &str) -> bool {
    h.len() == 40
        && h.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
fn merge_request(r: &Value) -> Result<MergeRequest, Failure> {
    let o = r
        .as_object()
        .ok_or_else(|| error("invalid_input", "stdin"))?;
    if let Some(k) = o.keys().find(|k| !MERGE_MEMBERS.contains(&k.as_str())) {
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
    let number = r["pull_request"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| error("invalid_input", "pull_request"))?;
    let head = text(r, "head")?;
    require!(hex40(head) => "invalid_input", "head");
    let max_rounds = match r.get("max_rounds") {
        None => 3,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=10).contains(n))
            .ok_or_else(|| error("invalid_input", "max_rounds"))?,
    };
    let check_minutes = match r.get("check_minutes") {
        None => 90,
        Some(v) => v
            .as_u64()
            .filter(|m| (1..=1440).contains(m))
            .ok_or_else(|| error("invalid_input", "check_minutes"))?,
    };
    let autoreview_minutes = match r.get("autoreview_minutes") {
        None => 40,
        Some(v) => v
            .as_u64()
            .filter(|m| (1..=1440).contains(m))
            .ok_or_else(|| error("invalid_input", "autoreview_minutes"))?,
    };
    let login = match r.get("autoreview") {
        None | Some(Value::Bool(false)) => None,
        Some(Value::String(l)) if !l.is_empty() && l.len() <= 100 => Some(l.clone()),
        Some(_) => return Err(error("invalid_input", "autoreview")),
    };
    let store = abs_clean_path(r, "store")?;
    let clone = abs_clean_path(r, "clone")?;
    let scratch_dir = abs_clean_path(r, "scratch_dir")?;
    let remote = match r.get("remote") {
        None => format!("https://github.com/{repository}.git"),
        Some(_) => text(r, "remote")?.to_owned(),
    };
    Ok(MergeRequest {
        repository: repository.to_owned(),
        number,
        head: head.to_owned(),
        max_rounds,
        check_minutes,
        login,
        autoreview_minutes,
        store,
        clone,
        remote,
        scratch_dir,
    })
}
fn merge_status(end: &str) -> u8 {
    match end {
        "merged" => 0,
        "already_merged" | "closed" | "head_differs" | "head_moved" => 10,
        "conflict"
        | "check_failed"
        | "check_not_started"
        | "check_timeout"
        | "max_rounds_exceeded"
        | "carry_refused"
        | "review_missing"
        | "cross_repository" => 11,
        _ => 12,
    }
}
fn git_call(
    s: &mut impl System,
    wt: Option<&str>,
    extra_config: &[&str],
    command: &[&str],
    ms: u64,
) -> Result<crate::host::Reply, Failure> {
    let mut argv = args(&["--no-replace-objects"]);
    if let Some(dir) = wt {
        argv.extend(args(&["-C", dir]));
    }
    argv.extend(args(&GIT_SAFE));
    argv.extend(args(extra_config));
    argv.extend(args(command));
    s.call("git", &argv, &Value::Null, ms)
}
fn create_scratch(base_opt: Option<&str>, number: u64) -> Result<ScratchDir, String> {
    let base = match base_opt {
        Some(p) => PathBuf::from(p),
        None => std::env::temp_dir(),
    };
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for _ in 0..8 {
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("ap-gate-merge-{pid}-{number}-{nanos}-{seq}"));
        let mut b = std::fs::DirBuilder::new();
        b.mode(0o700);
        match b.create(&dir) {
            Ok(()) => return Ok(ScratchDir(dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err("scratch_dir_unwritable".into()),
        }
    }
    Err("scratch_dir_unwritable".into())
}
fn read_pr(s: &mut impl System, repository: &str, number: u64) -> Result<Value, String> {
    let reply = s
        .call(
            "gh",
            &args(&[
                "pr",
                "view",
                &number.to_string(),
                "--repo",
                repository,
                "--json",
                "state,baseRefName,headRefName,headRefOid,isCrossRepository",
            ]),
            &Value::Null,
            30_000,
        )
        .map_err(|_| "gh_not_started".to_owned())?;
    if !reply.success {
        return Err(crate::unit::redact(&reply.bytes));
    }
    serde_json::from_slice(&reply.stdout).map_err(|_| "invalid_json".to_owned())
}
fn ensure_clone(
    s: &mut impl System,
    q: &MergeRequest,
    scratch: &mut Option<ScratchDir>,
    wt_path: &mut Option<String>,
) -> Result<String, String> {
    if let Some(wt) = wt_path.as_ref() {
        return Ok(wt.clone());
    }
    let dir = create_scratch(q.scratch_dir.as_deref(), q.number)?;
    let wt = dir.0.join("wt");
    let wt_str = wt.to_string_lossy().into_owned();
    let reference = q
        .clone
        .clone()
        .or_else(|| crate::unit::object::clone_of(s, &q.repository).ok());
    let mut cmd: Vec<&str> = vec!["clone", "--quiet"];
    if let Some(ref_path) = reference.as_deref() {
        cmd.extend(["--reference-if-able", ref_path]);
    }
    cmd.extend(["--", &q.remote, &wt_str]);
    let reply = git_call(s, None, &[], &cmd, 120_000).map_err(|_| "clone_failed".to_owned())?;
    if !reply.success {
        return Err(crate::unit::redact(&reply.bytes));
    }
    *scratch = Some(dir);
    *wt_path = Some(wt_str.clone());
    Ok(wt_str)
}
fn fetch_refs(
    s: &mut impl System,
    wt: &str,
    base_branch: &str,
    head_branch: Option<&str>,
) -> Result<String, String> {
    let base_ref = format!("+refs/heads/{base_branch}:refs/remotes/origin/{base_branch}");
    let head_ref = head_branch.map(|h| format!("+refs/heads/{h}:refs/remotes/origin/{h}"));
    let mut cmd = vec!["fetch", "--quiet", "origin", base_ref.as_str()];
    if let Some(hr) = head_ref.as_deref() {
        cmd.push(hr);
    }
    let reply = git_call(s, Some(wt), &[], &cmd, 120_000).map_err(|_| "fetch_failed".to_owned())?;
    if !reply.success {
        return Err(crate::unit::redact(&reply.bytes));
    }
    let spec = format!("refs/remotes/origin/{base_branch}^{{commit}}");
    let rev = git_call(
        s,
        Some(wt),
        &[],
        &["rev-parse", "--verify", "--quiet", &spec],
        30_000,
    )
    .map_err(|_| "rev_parse_failed".to_owned())?;
    if !rev.success {
        return Err(crate::unit::redact(&rev.bytes));
    }
    let oid = String::from_utf8_lossy(&rev.stdout).trim().to_owned();
    if !hex40(&oid) {
        return Err("invalid_base_oid".into());
    }
    Ok(oid)
}
fn is_ancestor(s: &mut impl System, wt: &str, ancestor: &str, descendant: &str) -> bool {
    git_call(
        s,
        Some(wt),
        &[],
        &["merge-base", "--is-ancestor", ancestor, descendant],
        30_000,
    )
    .is_ok_and(|r| r.success)
}
/// How often and how far apart the merge loop reads a pushed head back before it carries (R2).
const HEAD_SEEN_TRIES: u32 = 20;
const HEAD_SEEN_PAUSE: Duration = Duration::from_secs(3);
/// Deterministic re-level + carry-forward + required-check gate + merge loop (`specs/ap/gate.md`).
pub fn execute_merge(s: &mut impl System, r: &Value) -> Result<(Value, u8), Failure> {
    let q = merge_request(r)?;
    let mut answer = json!({
        "end": null,
        "repository": q.repository,
        "pull_request": q.number,
        "initial_head": q.head,
        "head": q.head,
        "max_rounds": q.max_rounds,
        "rounds": [],
    });
    let mut rounds: Vec<Value> = vec![];
    let mut current_head = q.head.clone();
    let mut scratch: Option<ScratchDir> = None;
    let mut wt_path: Option<String> = None;

    let end = 'rounds: {
        for round in 1..=q.max_rounds {
            let pr = match read_pr(s, &q.repository, q.number) {
                Ok(v) => v,
                Err(why) => {
                    answer["unreadable"] = json!(why);
                    break 'rounds "github_unreadable";
                }
            };
            let state = pr["state"].as_str().unwrap_or("");
            if state == "MERGED" {
                break 'rounds "already_merged";
            }
            if state == "CLOSED" {
                break 'rounds "closed";
            }
            let pr_head = match pr["headRefOid"].as_str().filter(|h| hex40(h)) {
                Some(h) => h.to_owned(),
                None => {
                    answer["unreadable"] = json!("missing_head");
                    break 'rounds "github_unreadable";
                }
            };
            if pr_head != current_head {
                answer["expected"] = json!(current_head);
                answer["head_now"] = json!(pr_head);
                break 'rounds if round == 1 {
                    "head_differs"
                } else {
                    "head_moved"
                };
            }
            if pr["isCrossRepository"] == true {
                answer["cross_repository"] = json!(true);
                break 'rounds "cross_repository";
            }
            if pr["isCrossRepository"] != false {
                answer["unreadable"] = json!("missing_cross_repository");
                break 'rounds "github_unreadable";
            }
            let base_branch = match pr["baseRefName"].as_str().filter(|b| !b.is_empty()) {
                Some(b) => b.to_owned(),
                None => {
                    answer["unreadable"] = json!("missing_base_ref");
                    break 'rounds "github_unreadable";
                }
            };
            let head_branch = match pr["headRefName"].as_str().filter(|b| !b.is_empty()) {
                Some(b) => b.to_owned(),
                None => {
                    answer["unreadable"] = json!("missing_head_ref");
                    break 'rounds "github_unreadable";
                }
            };
            let wt = match ensure_clone(s, &q, &mut scratch, &mut wt_path) {
                Ok(w) => w,
                Err(why) => {
                    rounds.push(json!({"round": round, "head_before": current_head, "head_after": current_head, "releveled": false, "outcome": "git_failed", "git_error": why}));
                    answer["git_error"] = json!(why);
                    break 'rounds "git_failed";
                }
            };
            let base_oid = match fetch_refs(s, &wt, &base_branch, Some(&head_branch)) {
                Ok(oid) => oid,
                Err(why) => {
                    rounds.push(json!({"round": round, "head_before": current_head, "head_after": current_head, "releveled": false, "outcome": "git_failed", "git_error": why}));
                    answer["git_error"] = json!(why);
                    break 'rounds "git_failed";
                }
            };
            let head_before = current_head.clone();
            let mut round_obj = json!({
                "round": round,
                "head_before": head_before,
                "head_after": current_head,
                "base": base_oid,
                "releveled": false,
            });
            if !is_ancestor(s, &wt, &base_oid, &current_head) {
                let checkout = git_call(
                    s,
                    Some(&wt),
                    &[],
                    &["checkout", "--quiet", "--force", "--detach", &current_head],
                    30_000,
                );
                if !checkout.as_ref().is_ok_and(|r| r.success) {
                    let why = checkout.ok().map_or_else(
                        || "checkout_failed".into(),
                        |r| crate::unit::redact(&r.bytes),
                    );
                    round_obj["outcome"] = json!("git_failed");
                    round_obj["git_error"] = json!(why);
                    rounds.push(round_obj);
                    answer["git_error"] = json!(why);
                    break 'rounds "git_failed";
                }
                let msg = format!("Merge origin/{base_branch} into {head_branch}");
                let merged = git_call(
                    s,
                    Some(&wt),
                    &[
                        "-c",
                        "user.name=ap gate merge",
                        "-c",
                        "user.email=ap-gate@agents.invalid",
                    ],
                    &["merge", "--no-edit", "--no-ff", "-m", &msg, &base_oid],
                    60_000,
                );
                let merge_reply = match merged {
                    Ok(reply) => reply,
                    Err(_) => {
                        round_obj["outcome"] = json!("git_failed");
                        round_obj["git_error"] = json!("merge_exec_failed");
                        rounds.push(round_obj);
                        answer["git_error"] = json!("merge_exec_failed");
                        break 'rounds "git_failed";
                    }
                };
                if !merge_reply.success {
                    let diff_u = git_call(
                        s,
                        Some(&wt),
                        &[],
                        &[
                            "diff",
                            "--name-only",
                            "--diff-filter=U",
                            "--ignore-submodules=all",
                        ],
                        30_000,
                    );
                    let mut conflicts: Vec<String> = diff_u
                        .ok()
                        .filter(|r| r.success)
                        .map(|r| {
                            String::from_utf8_lossy(&r.stdout)
                                .lines()
                                .filter(|l| !l.is_empty())
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                    conflicts.sort();
                    let _ = git_call(s, Some(&wt), &[], &["merge", "--abort"], 30_000);
                    let is_conflict = !conflicts.is_empty()
                        || String::from_utf8_lossy(&merge_reply.bytes).contains("CONFLICT");
                    if is_conflict {
                        round_obj["outcome"] = json!("conflict");
                        round_obj["conflicts"] = json!(conflicts);
                        rounds.push(round_obj);
                        answer["conflicts"] = json!(conflicts);
                        break 'rounds "conflict";
                    }
                    let why = crate::unit::redact(&merge_reply.bytes);
                    round_obj["outcome"] = json!("git_failed");
                    round_obj["git_error"] = json!(why);
                    rounds.push(round_obj);
                    answer["git_error"] = json!(why);
                    break 'rounds "git_failed";
                }
                let rev = git_call(
                    s,
                    Some(&wt),
                    &[],
                    &["rev-parse", "--verify", "HEAD"],
                    30_000,
                );
                let new_head = match rev {
                    Ok(r) if r.success => String::from_utf8_lossy(&r.stdout).trim().to_owned(),
                    _ => {
                        round_obj["outcome"] = json!("git_failed");
                        round_obj["git_error"] = json!("rev_parse_head_failed");
                        rounds.push(round_obj);
                        answer["git_error"] = json!("rev_parse_head_failed");
                        break 'rounds "git_failed";
                    }
                };
                if !hex40(&new_head) {
                    round_obj["outcome"] = json!("git_failed");
                    round_obj["git_error"] = json!("invalid_head_oid");
                    rounds.push(round_obj);
                    answer["git_error"] = json!("invalid_head_oid");
                    break 'rounds "git_failed";
                }
                let refspec = format!("HEAD:refs/heads/{head_branch}");
                let pushed = git_call(s, Some(&wt), &[], &["push", "origin", &refspec], 120_000);
                if !pushed.as_ref().is_ok_and(|r| r.success) {
                    let why = pushed.ok().map_or_else(
                        || "push_exec_failed".into(),
                        |r| crate::unit::redact(&r.bytes),
                    );
                    round_obj["head_after"] = json!(new_head);
                    round_obj["outcome"] = json!("push_failed");
                    round_obj["push_error"] = json!(why);
                    rounds.push(round_obj);
                    answer["push_error"] = json!(why);
                    break 'rounds "push_failed";
                }
                current_head = new_head.clone();
                answer["head"] = json!(current_head);
                round_obj["head_after"] = json!(current_head);
                round_obj["releveled"] = json!(true);
                // GitHub names a pushed head some seconds after the push; the carry reads the pull
                // request's head and refuses `review_head_differs` before then (R2).
                let mut reads = 0;
                loop {
                    reads += 1;
                    let seen = read_pr(s, &q.repository, q.number)
                        .is_ok_and(|p| p["headRefOid"].as_str() == Some(current_head.as_str()));
                    if seen || reads > HEAD_SEEN_TRIES {
                        break;
                    }
                    s.pause(HEAD_SEEN_PAUSE);
                }
                if reads > 1 {
                    round_obj["head_reads"] = json!(reads);
                }

                let mut carry_req = json!({
                    "kind": "packet",
                    "repository": q.repository,
                    "pull_request": q.number,
                    "head": current_head,
                    "base": base_oid,
                    "worktree": wt,
                    "carry_forward": true,
                });
                if let Some(store) = &q.store {
                    carry_req["store"] = json!(store);
                }
                match review::execute(s, "start", &carry_req) {
                    Ok((carried, _)) => {
                        round_obj["carried_review"] = carried;
                    }
                    Err(e) => {
                        let ce = json!({"code": e.code, "field": e.field, "detail": e.detail});
                        round_obj["outcome"] = json!("carry_refused");
                        round_obj["carry_error"] = ce.clone();
                        rounds.push(round_obj);
                        answer["carry_error"] = ce;
                        break 'rounds "carry_refused";
                    }
                }
            }

            let mut gate_req = json!({
                "repository": q.repository,
                "pull_request": q.number,
                "head": current_head,
                "check_minutes": q.check_minutes,
                "autoreview_minutes": q.autoreview_minutes,
            });
            match &q.login {
                Some(l) => gate_req["autoreview"] = json!(l),
                None => gate_req["autoreview"] = json!(false),
            }
            let (gate_ans, _) = execute(s, &gate_req)?;
            let gate_end = gate_ans["end"].as_str().unwrap_or("github_unreadable");
            round_obj["gate"] = gate_ans.clone();
            if gate_end != "passed" {
                round_obj["outcome"] = json!(gate_end);
                rounds.push(round_obj);
                for k in [
                    "failed_check",
                    "run_id",
                    "expected",
                    "head_now",
                    "unreadable",
                    "left_draft",
                ] {
                    if let Some(v) = gate_ans.get(k) {
                        answer[k] = v.clone();
                    }
                }
                break 'rounds match gate_end {
                    "merged" => "already_merged",
                    "closed" => "closed",
                    "head_differs" => "head_differs",
                    "head_moved" => "head_moved",
                    "check_failed" => "check_failed",
                    "check_not_started" => "check_not_started",
                    "check_timeout" => "check_timeout",
                    "ready_failed" => "ready_failed",
                    _ => "github_unreadable",
                };
            }

            let review_id = match review::verify_head_accepted(
                s,
                q.store.as_deref(),
                &q.repository,
                q.number,
                &current_head,
            ) {
                Ok(id) => id,
                Err(why) => {
                    let detail = json!({"reason": why, "head": current_head});
                    round_obj["outcome"] = json!("review_missing");
                    round_obj["review_missing"] = detail.clone();
                    rounds.push(round_obj);
                    answer["review_missing"] = detail;
                    break 'rounds "review_missing";
                }
            };
            let read = review::lead_review_read(s, &q.repository, &current_head);
            let mut lead_state = read.clone().ok().flatten();
            // A Lead's packet review closed by `ap review close` posts no status; the store has
            // just verified it, so the gate posts `success` as the unit merge does (unit-run R31),
            // only over a read that succeeded and named no status or a `pending` one. An unreadable
            // status, `failure` or `error` (a rejection, a failed merge) is never written over.
            if matches!(
                read.as_ref().map(Option::as_deref),
                Ok(None | Some("pending"))
            ) {
                let key = review_id["native_key"].as_str().unwrap_or("");
                let target = json!({"repository": q.repository, "head": current_head});
                if review::post(s, &target, "success", &format!("review {key} accept")).is_ok() {
                    round_obj["posted_lead_review"] = json!(true);
                    lead_state = review::lead_review(s, &q.repository, &current_head);
                }
            }
            if lead_state.as_deref() != Some("success") {
                let detail = json!({
                    "reason": "lead_review_not_success",
                    "head": current_head,
                    "review": review_id,
                    "lead_review": lead_state,
                });
                round_obj["outcome"] = json!("review_missing");
                round_obj["review_missing"] = detail.clone();
                rounds.push(round_obj);
                answer["review_missing"] = detail;
                break 'rounds "review_missing";
            }
            round_obj["verified_review"] = review_id;

            // The checks may take an hour and `main` may move meanwhile: `gh pr merge --admin` would
            // then make a merge whose tree is not the reviewed head's (PR #544 over #545, finding
            // lo-gate-merge-stale-base; `specs/ap/deliver.md` R25 refuses it). Read the base again.
            match fetch_refs(s, &wt, &base_branch, None) {
                Ok(latest) if is_ancestor(s, &wt, &latest, &current_head) => {}
                Ok(latest) => {
                    round_obj["outcome"] = json!("main_moved");
                    round_obj["base_now"] = json!(latest);
                    rounds.push(round_obj);
                    if round < q.max_rounds {
                        continue;
                    }
                    break 'rounds "max_rounds_exceeded";
                }
                Err(why) => {
                    round_obj["outcome"] = json!("git_failed");
                    round_obj["git_error"] = json!(why);
                    rounds.push(round_obj);
                    answer["git_error"] = json!(why);
                    break 'rounds "git_failed";
                }
            }

            let merge_call = s.call(
                "gh",
                &args(&[
                    "pr",
                    "merge",
                    &q.number.to_string(),
                    "--repo",
                    &q.repository,
                    "--merge",
                    "--admin",
                    "--match-head-commit",
                    &current_head,
                ]),
                &Value::Null,
                60_000,
            );
            match merge_call {
                Ok(reply) if reply.success => {
                    round_obj["outcome"] = json!("merged");
                    rounds.push(round_obj);
                    break 'rounds "merged";
                }
                other => {
                    let said = match other {
                        Ok(reply) => crate::unit::redact(&reply.bytes),
                        Err(_) => "gh_merge_exec_failed".into(),
                    };
                    round_obj["merge_error"] = json!(said);
                    if let Ok(latest_base) = fetch_refs(s, &wt, &base_branch, None)
                        && !is_ancestor(s, &wt, &latest_base, &current_head)
                    {
                        round_obj["outcome"] = json!("main_moved");
                        round_obj["base_now"] = json!(latest_base);
                        rounds.push(round_obj);
                        if round < q.max_rounds {
                            continue;
                        }
                        break 'rounds "max_rounds_exceeded";
                    }
                    round_obj["outcome"] = json!("merge_failed");
                    rounds.push(round_obj);
                    answer["merge_error"] = json!(said);
                    break 'rounds "merge_failed";
                }
            }
        }
        "max_rounds_exceeded"
    };

    answer["end"] = json!(end);
    answer["head"] = json!(current_head);
    answer["rounds"] = json!(rounds);
    Ok((answer, merge_status(end)))
}
pub fn cli(argv: &[OsString]) -> ExitCode {
    let result = (|| {
        let mode_merge = match argv {
            [] => false,
            [one] if one == "merge" => true,
            _ => return Err(error("usage", "args")),
        };
        let mut bytes = vec![];
        std::io::stdin()
            .take(crate::host::LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| error("io_error", "stdin"))?;
        require!(bytes.len() as u64 <= crate::host::LIMIT => "input_too_large", "stdin");
        let r: Value =
            serde_json::from_slice(&bytes).map_err(|_| error("invalid_input", "stdin"))?;
        if mode_merge {
            execute_merge(&mut crate::host::Host, &r)
        } else {
            execute(&mut crate::host::Host, &r)
        }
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
