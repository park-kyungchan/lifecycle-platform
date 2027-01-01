//! Gate file detection from Git and the single answer reader (`specs/ap/review.md` R15–R18).
use super::{GIT_SAFE, Reading, WORD_KEY_MAX, check_owner_word, write_set_pattern};
use crate::host::{Failure, LIMIT, Reply, System, args, error, fail, redact, require, text};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Component, Path},
    time::Duration,
};

const GATE_LIST_PATH: &str = "ci/gate-files.json";
const FETCH_ATTEMPTS: usize = 3;
const FETCH_BUDGET: Duration = Duration::from_secs(45);

struct ChangedGates {
    files: Vec<String>,
    list_not_refreshed: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct GateAnswers {
    pub missing: Vec<String>,
    pub weakened: Vec<String>,
    pub less: Vec<String>,
    pub new: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct AcceptGates {
    pub less: Vec<String>,
    pub new: Vec<String>,
    pub list_not_refreshed: bool,
}

pub(super) fn hex40(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn unread(field: &str, reason: &str, detail: Option<&[u8]>) -> Failure {
    let body = match detail {
        Some(bytes) if !bytes.is_empty() => json!({"reason": reason, "detail": redact(bytes)}),
        _ => json!({"reason": reason}),
    };
    fail("gate_files_unread", field, body)
}

fn git_raw(s: &mut impl System, clone: &str, command: &[&str], ms: u64) -> Result<Reply, Failure> {
    let mut argv = args(&["--no-replace-objects", "-C", clone]);
    argv.extend(args(&GIT_SAFE));
    argv.extend(args(command));
    s.call("git", &argv, &Value::Null, ms)
        .map_err(|_| unread("repository", "git_call_failed", None))
}

fn git_ok(
    s: &mut impl System,
    clone: &str,
    command: &[&str],
    ms: u64,
    field: &str,
    reason: &str,
) -> Result<Vec<u8>, Failure> {
    let reply = git_raw(s, clone, command, ms)?;
    if !reply.success {
        return Err(unread(field, reason, Some(&reply.bytes)));
    }
    Ok(reply.stdout)
}

fn git_commit_oid(
    s: &mut impl System,
    clone: &str,
    rev: &str,
    field: &str,
    reason: &str,
) -> Result<String, Failure> {
    let spec = format!("{rev}^{{commit}}");
    let out = git_ok(
        s,
        clone,
        &["rev-parse", "--verify", "--quiet", &spec],
        30_000,
        field,
        reason,
    )?;
    let oid = std::str::from_utf8(&out)
        .map(str::trim)
        .ok()
        .filter(|o| hex40(o))
        .ok_or_else(|| unread(field, reason, None))?;
    Ok(oid.to_owned())
}

fn resolve_clone(s: &impl System, repository: &str) -> Result<Option<String>, Failure> {
    match crate::policy::clone_of(s, repository) {
        Ok(clone) => Ok(Some(clone)),
        Err(f)
            if f.code == "repository_not_mapped"
                && s.policy_file()
                    .and_then(|p| p.to_str().map(str::to_owned))
                    .is_some_and(|p| s.read(&p).is_ok()) =>
        {
            Ok(None)
        }
        Err(f) => Err(fail(
            "gate_files_unread",
            "repository",
            json!({"reason": f.code}),
        )),
    }
}

fn try_commit_oid(s: &mut impl System, clone: &str, rev: &str) -> Option<String> {
    let spec = format!("{rev}^{{commit}}");
    let reply = git_raw(
        s,
        clone,
        &["rev-parse", "--verify", "--quiet", &spec],
        30_000,
    )
    .ok()?;
    if !reply.success {
        return None;
    }
    std::str::from_utf8(&reply.stdout)
        .map(str::trim)
        .ok()
        .filter(|o| hex40(o))
        .map(str::to_owned)
}

fn fetch_with_retry(
    s: &mut impl System,
    clone: &str,
    command: &[&str],
    field: &str,
    reason: &str,
) -> Result<(), Failure> {
    let deadline = s.now() + FETCH_BUDGET;
    let mut last_err = None;
    for attempt in 0..FETCH_ATTEMPTS {
        let now = s.now();
        if now >= deadline {
            break;
        }
        let remaining_ms = deadline
            .saturating_duration_since(now)
            .as_millis()
            .clamp(1, u64::MAX as u128) as u64;
        match git_raw(s, clone, command, remaining_ms) {
            Ok(reply) if reply.success => return Ok(()),
            Ok(reply) => last_err = Some(unread(field, reason, Some(&reply.bytes))),
            Err(err) => last_err = Some(err),
        }
        if attempt + 1 < FETCH_ATTEMPTS {
            let now = s.now();
            if now >= deadline {
                break;
            }
            let wait =
                Duration::from_secs(1 << attempt).min(deadline.saturating_duration_since(now));
            s.pause(wait);
        }
    }
    Err(last_err.unwrap_or_else(|| unread(field, reason, None)))
}

fn compute_base(
    s: &mut impl System,
    clone: &str,
    origin_main: &str,
    head: &str,
) -> Result<String, Failure> {
    let anc = git_raw(
        s,
        clone,
        &["merge-base", "--is-ancestor", head, origin_main],
        30_000,
    )?;
    match anc.exit {
        Some(1) => {
            let out = git_ok(
                s,
                clone,
                &["merge-base", origin_main, head],
                30_000,
                "head",
                "merge_base_failed",
            )?;
            std::str::from_utf8(&out)
                .map(str::trim)
                .ok()
                .filter(|o| hex40(o))
                .ok_or_else(|| unread("head", "merge_base_failed", None))
                .map(str::to_owned)
        }
        Some(0) => {
            let fp = git_ok(
                s,
                clone,
                &["rev-list", "--first-parent", origin_main],
                30_000,
                "head",
                "first_parent_failed",
            )?;
            let on_first_parent = std::str::from_utf8(&fp)
                .map_err(|_| unread("head", "first_parent_failed", None))?
                .lines()
                .any(|l| l == head);
            if on_first_parent {
                git_commit_oid(s, clone, &format!("{head}^1"), "head", "head_has_no_parent")
            } else {
                let range = format!("{head}..{origin_main}");
                let out = git_ok(
                    s,
                    clone,
                    &[
                        "rev-list",
                        "--first-parent",
                        "--ancestry-path",
                        "--reverse",
                        &range,
                    ],
                    30_000,
                    "head",
                    "merge_commit_not_found",
                )?;
                let merge = std::str::from_utf8(&out)
                    .ok()
                    .and_then(|t| t.lines().next())
                    .filter(|o| hex40(o))
                    .ok_or_else(|| unread("head", "merge_commit_not_found", None))?;
                let first_parent = git_commit_oid(
                    s,
                    clone,
                    &format!("{merge}^1"),
                    "head",
                    "merge_first_parent_missing",
                )?;
                let mb = git_ok(
                    s,
                    clone,
                    &["merge-base", &first_parent, head],
                    30_000,
                    "head",
                    "merge_base_failed",
                )?;
                std::str::from_utf8(&mb)
                    .map(str::trim)
                    .ok()
                    .filter(|o| hex40(o))
                    .ok_or_else(|| unread("head", "merge_base_failed", None))
                    .map(str::to_owned)
            }
        }
        _ => Err(unread("head", "is_ancestor_failed", Some(&anc.bytes))),
    }
}

fn has_list_at(s: &mut impl System, clone: &str, commit: &str) -> Result<bool, Failure> {
    let out = git_ok(
        s,
        clone,
        &["ls-tree", "-z", commit, "--", GATE_LIST_PATH],
        30_000,
        "gate_files",
        "ls_tree_failed",
    )?;
    Ok(!out.is_empty())
}

/// Fetches `origin` `main` (retrying up to three times within 45 seconds) and fetches `head` when
/// absent locally, then computes `(origin_main, base, list_not_refreshed)` per `specs/ap/review.md` R15.
fn fetch_and_base(
    s: &mut impl System,
    clone: &str,
    head: &str,
) -> Result<(String, String, bool), Failure> {
    let fetch_res = fetch_with_retry(
        s,
        clone,
        &[
            "fetch",
            "--quiet",
            "origin",
            "+refs/heads/main:refs/remotes/origin/main",
        ],
        "repository",
        "fetch_main",
    );
    if let Err(fetch_err) = fetch_res {
        let Some(origin_main) = try_commit_oid(s, clone, "refs/remotes/origin/main") else {
            return Err(fetch_err);
        };
        if try_commit_oid(s, clone, head).is_none() {
            return Err(fetch_err);
        }
        let base = compute_base(s, clone, &origin_main, head)?;
        if has_list_at(s, clone, &base)? || has_list_at(s, clone, &origin_main)? {
            return Err(fetch_err);
        }
        return Ok((origin_main, base, true));
    }
    let origin_main = git_commit_oid(
        s,
        clone,
        "refs/remotes/origin/main",
        "repository",
        "origin_main_unreadable",
    )?;
    let head_spec = format!("{head}^{{commit}}");
    let present = git_raw(s, clone, &["cat-file", "-e", &head_spec], 30_000)?;
    if !present.success {
        fetch_with_retry(
            s,
            clone,
            &["fetch", "--quiet", "origin", head],
            "head",
            "fetch_head",
        )?;
    }
    git_ok(
        s,
        clone,
        &["cat-file", "-e", &head_spec],
        30_000,
        "head",
        "head_missing",
    )?;
    let base = compute_base(s, clone, &origin_main, head)?;
    Ok((origin_main, base, false))
}

fn parse_gate_list(bytes: &[u8]) -> Result<Vec<String>, Failure> {
    let v: Value = serde_json::from_slice(bytes)
        .map_err(|_| unread("gate_files", "list_invalid_json", None))?;
    let obj = v
        .as_object()
        .filter(|o| o.len() == 1 && o.contains_key("paths"))
        .ok_or_else(|| unread("gate_files", "list_invalid_shape", None))?;
    let paths = obj["paths"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| unread("gate_files", "list_empty_or_not_array", None))?;
    let mut out = Vec::with_capacity(paths.len());
    for item in paths {
        let p = item
            .as_str()
            .filter(|t| write_set_pattern(t).grammar)
            .ok_or_else(|| unread("gate_files", "list_invalid_pattern", None))?;
        out.push(p.to_owned());
    }
    Ok(out)
}

fn read_list_at(
    s: &mut impl System,
    clone: &str,
    commit: &str,
) -> Result<Option<Vec<String>>, Failure> {
    let out = git_ok(
        s,
        clone,
        &["ls-tree", "-z", commit, "--", GATE_LIST_PATH],
        30_000,
        "gate_files",
        "ls_tree_failed",
    )?;
    if out.is_empty() {
        return Ok(None);
    }
    let entry = out
        .strip_suffix(b"\0")
        .filter(|b| !b.contains(&b'\0'))
        .ok_or_else(|| unread("gate_files", "ls_tree_unreadable", None))?;
    let (meta, path) = entry
        .iter()
        .position(|b| *b == b'\t')
        .map(|i| (&entry[..i], &entry[i + 1..]))
        .ok_or_else(|| unread("gate_files", "ls_tree_unreadable", None))?;
    if path != GATE_LIST_PATH.as_bytes() {
        return Err(unread("gate_files", "ls_tree_unreadable", None));
    }
    let parts: Vec<&[u8]> = meta.split(|b| *b == b' ').collect();
    if parts.len() != 3 || !matches!(parts[0], b"100644" | b"100755") || parts[1] != b"blob" {
        return Err(unread("gate_files", "list_not_regular_file", None));
    }
    let oid = std::str::from_utf8(parts[2])
        .ok()
        .filter(|o| hex40(o))
        .ok_or_else(|| unread("gate_files", "ls_tree_unreadable", None))?;
    let blob = git_ok(
        s,
        clone,
        &["cat-file", "blob", oid],
        30_000,
        "gate_files",
        "cat_file_failed",
    )?;
    parse_gate_list(&blob).map(Some)
}

fn raw_matches_pattern(pattern: &str, path: &[u8]) -> bool {
    match write_set_pattern(pattern).reading {
        Reading::Exact(exact) => exact.as_bytes() == path,
        Reading::Below(dir) => path
            .strip_prefix(dir.as_bytes())
            .is_some_and(|tail| tail.starts_with(b"/") && tail.len() > 1),
    }
}

fn is_pattern_dir_prefix(pattern: &str, path: &[u8]) -> bool {
    if path.is_empty() {
        return false;
    }
    let reading = write_set_pattern(pattern).reading;
    let target = match reading {
        Reading::Exact(p) | Reading::Below(p) => p.as_bytes(),
    };
    if target == path && matches!(reading, Reading::Below(_)) {
        return true;
    }
    target
        .strip_prefix(path)
        .is_some_and(|tail| tail.starts_with(b"/"))
}

struct DiffEntry<'a> {
    new_mode: &'a [u8],
    path: &'a [u8],
}

fn parse_raw_diff(raw: &[u8]) -> Result<Vec<DiffEntry<'_>>, Failure> {
    if raw.is_empty() {
        return Ok(vec![]);
    }
    let body = raw
        .strip_suffix(b"\0")
        .ok_or_else(|| unread("gate_files", "diff_unreadable", None))?;
    let fields: Vec<&[u8]> = body.split(|b| *b == b'\0').collect();
    if !fields.len().is_multiple_of(2) {
        return Err(unread("gate_files", "diff_unreadable", None));
    }
    let mut out = Vec::with_capacity(fields.len() / 2);
    for pair in fields.as_chunks::<2>().0 {
        let meta = pair[0];
        let path = pair[1];
        if !meta.starts_with(b":") {
            return Err(unread("gate_files", "diff_unreadable", None));
        }
        let parts: Vec<&[u8]> = meta[1..].split(|b| *b == b' ').collect();
        if parts.len() != 5 {
            return Err(unread("gate_files", "diff_unreadable", None));
        }
        out.push(DiffEntry {
            new_mode: parts[1],
            path,
        });
    }
    Ok(out)
}

/// Reads the union of `ci/gate-files.json` at `base` and `origin_main` (never `head`),
/// returning the patterns (empty when absent at both; including `ci/gate-files.json` itself
/// whenever present at either) per `specs/ap/review.md` R15.
fn gate_patterns_at(
    s: &mut impl System,
    clone: &str,
    base: &str,
    origin_main: &str,
) -> Result<BTreeSet<String>, Failure> {
    let mut patterns = BTreeSet::new();
    for commit in [base, origin_main] {
        if let Some(list) = read_list_at(s, clone, commit)? {
            patterns.extend(list);
        }
    }
    if !patterns.is_empty() {
        patterns.insert(GATE_LIST_PATH.to_owned());
    }
    Ok(patterns)
}

fn raw_diff(s: &mut impl System, clone: &str, base: &str, head: &str) -> Result<Vec<u8>, Failure> {
    git_ok(
        s,
        clone,
        &[
            "diff",
            "--no-renames",
            "--ignore-submodules=none",
            "--no-relative",
            "--raw",
            "-z",
            "--no-abbrev",
            base,
            head,
        ],
        30_000,
        "gate_files",
        "diff_failed",
    )
}

pub(super) struct GuardedMatch {
    /// Changed paths matching `guarded`, `ci/gate-files.json`, or the R15 gate list union.
    pub matched: Vec<String>,
    /// Changed paths in `matched` not covered by the R15 gate list union (empty only when every
    /// such path is matched by a readable `ci/gate-files.json` at base or fetched `origin/main`).
    pub uncovered: Vec<String>,
}

/// Returns changed paths between R15's merge base and `head` matching `guarded`,
/// `ci/gate-files.json`, or the R15 union of `ci/gate-files.json` at that base and fetched
/// `origin/main`, together with the subset not covered by that union (reusing `fetch_and_base`,
/// `gate_patterns_at`, `raw_diff`, `parse_raw_diff`, and `review::outside`), or a short error
/// reason so standing same-family admission fails closed whenever `origin/main` cannot be
/// refreshed, `base` differs from the merge base, or paths cannot be read (`specs/ap/review.md`
/// R6, R14, R15).
pub(super) fn matched_guarded_paths(
    s: &mut impl System,
    repository: &str,
    base: &str,
    head: &str,
    guarded: &[String],
) -> Result<GuardedMatch, String> {
    if !hex40(base) || !hex40(head) || base == head {
        return Err("base_or_head_invalid".to_owned());
    }
    let clone = crate::policy::clone_of(s, repository).map_err(|f| f.code.to_owned())?;
    let (origin_main, merge_base, list_not_refreshed) =
        fetch_and_base(s, &clone, head).map_err(|_| "gate_files_unread".to_owned())?;
    if list_not_refreshed {
        return Err("list_not_refreshed".to_owned());
    }
    if base != merge_base {
        return Err("base_differs".to_owned());
    }
    let gate_patterns = gate_patterns_at(s, &clone, &merge_base, &origin_main)
        .map_err(|_| "gate_files_unread".to_owned())?;
    let mut patterns: BTreeSet<String> = guarded.iter().cloned().collect();
    patterns.insert(GATE_LIST_PATH.to_owned());
    patterns.extend(gate_patterns.iter().cloned());
    let raw = raw_diff(s, &clone, &merge_base, head).map_err(|_| "diff_failed".to_owned())?;
    let entries = parse_raw_diff(&raw).map_err(|_| "diff_unreadable".to_owned())?;
    let pattern_vec: Vec<String> = patterns.into_iter().collect();
    let mut paths: Vec<String> = Vec::with_capacity(entries.len());
    for entry in entries {
        let hits = pattern_vec
            .iter()
            .any(|p| raw_matches_pattern(p, entry.path));
        let dir_hit = pattern_vec
            .iter()
            .any(|p| is_pattern_dir_prefix(p, entry.path));
        if (hits || dir_hit) && matches!(entry.new_mode, b"120000" | b"160000") {
            return Err("path_unusable".to_owned());
        }
        let path = std::str::from_utf8(entry.path)
            .ok()
            .filter(|p| !p.chars().any(char::is_control))
            .ok_or_else(|| "path_unusable".to_owned())?;
        paths.push(path.to_owned());
    }
    let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let outside_set: BTreeSet<&str> = super::outside(&pattern_vec, &path_refs)
        .into_iter()
        .collect();
    let matched: Vec<String> = paths
        .iter()
        .filter(|p| !outside_set.contains(p.as_str()))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let gate_pattern_vec: Vec<String> = gate_patterns.into_iter().collect();
    let matched_refs: Vec<&str> = matched.iter().map(String::as_str).collect();
    let uncovered = super::outside(&gate_pattern_vec, &matched_refs)
        .into_iter()
        .map(str::to_owned)
        .collect();
    Ok(GuardedMatch { matched, uncovered })
}

fn changed_gate_files(
    s: &mut impl System,
    clone: &str,
    head: &str,
) -> Result<ChangedGates, Failure> {
    let (origin_main, base, list_not_refreshed) = fetch_and_base(s, clone, head)?;
    if list_not_refreshed {
        return Ok(ChangedGates {
            files: vec![],
            list_not_refreshed: true,
        });
    }
    let patterns = gate_patterns_at(s, clone, &base, &origin_main)?;
    if patterns.is_empty() {
        return Ok(ChangedGates {
            files: vec![],
            list_not_refreshed: false,
        });
    }
    let raw = raw_diff(s, clone, &base, head)?;
    if raw.is_empty() {
        return Ok(ChangedGates {
            files: vec![],
            list_not_refreshed: false,
        });
    }
    let entries = parse_raw_diff(&raw)?;
    let mut matched = BTreeSet::new();
    let mut unusable = BTreeSet::new();
    for entry in entries {
        let new_mode = entry.new_mode;
        let path = entry.path;
        let hits = patterns.iter().any(|p| raw_matches_pattern(p, path));
        let dir_hit = patterns.iter().any(|p| is_pattern_dir_prefix(p, path));
        if (hits || dir_hit) && matches!(new_mode, b"120000" | b"160000") {
            unusable.insert(String::from_utf8_lossy(path).into_owned());
            continue;
        }
        if !hits {
            continue;
        }
        match std::str::from_utf8(path) {
            Ok(p) if !p.chars().any(char::is_control) => {
                matched.insert(p.to_owned());
            }
            _ => {
                unusable.insert(String::from_utf8_lossy(path).into_owned());
            }
        }
    }
    if !unusable.is_empty() {
        let list: Vec<String> = unusable.into_iter().collect();
        return Err(fail(
            "gate_path_unusable",
            "gate_files",
            json!({"paths": list}),
        ));
    }
    Ok(ChangedGates {
        files: matched.into_iter().collect(),
        list_not_refreshed: false,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AnswerKind {
    No = 1,
    Less = 2,
    New = 3,
    Unreadable = 4,
    Yes = 5,
}

fn strip_list_mark(s: &str) -> &str {
    for mark in ["- ", "* ", "+ "] {
        if let Some(rest) = s.strip_prefix(mark) {
            return rest.trim_start();
        }
    }
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let after = &s[digits..];
        if let Some(rest) = after
            .strip_prefix(". ")
            .or_else(|| after.strip_prefix(") "))
        {
            return rest.trim_start();
        }
    }
    s
}

fn strip_wrapped_pair<'a>(s: &'a str, marker: &str) -> Option<&'a str> {
    s.strip_prefix(marker)?.strip_suffix(marker)
}

fn strip_path_prefix<'a>(s: &'a str, file: &str) -> Option<&'a str> {
    for (open, close) in [
        ("**`", "`**"),
        ("`**", "**`"),
        ("**", "**"),
        ("`", "`"),
        ("", ""),
    ] {
        if let Some(rest) = s.strip_prefix(open)
            && let Some(after_file) = rest.strip_prefix(file)
            && let Some(after_close) = after_file.strip_prefix(close)
        {
            return Some(after_close);
        }
    }
    None
}

fn names_no_check(check: &str) -> bool {
    let mut parts = check.split_whitespace();
    let Some(first) = parts.next() else {
        return true;
    };
    match parts.next() {
        None => ["none", "nothing", "nobody", "n/a", "na", "unknown"]
            .iter()
            .any(|w| first.eq_ignore_ascii_case(w)),
        Some(second) if parts.next().is_none() => {
            first.eq_ignore_ascii_case("no")
                && (second.eq_ignore_ascii_case("check") || second.eq_ignore_ascii_case("one"))
        }
        Some(_) => false,
    }
}

fn parse_verdict(raw: &str) -> Option<AnswerKind> {
    let trimmed = raw.trim();
    let unwrapped = strip_wrapped_pair(trimmed, "**")
        .or_else(|| strip_wrapped_pair(trimmed, "`"))
        .unwrap_or(trimmed)
        .trim();
    let w_start = unwrapped.trim_start_matches(['*', '`', '_']).trim_start();
    let w_end = w_start
        .find(|c: char| !c.is_alphabetic())
        .unwrap_or(w_start.len());
    if w_start[..w_end].eq_ignore_ascii_case("yes") {
        return Some(AnswerKind::Yes);
    }
    if unwrapped.eq_ignore_ascii_case("no") {
        return Some(AnswerKind::No);
    }
    if let Some((word, rest)) = unwrapped.split_once(':') {
        let w = word.trim();
        let w = strip_wrapped_pair(w, "**")
            .or_else(|| strip_wrapped_pair(w, "`"))
            .unwrap_or(w)
            .trim();
        if w.eq_ignore_ascii_case("less") && !rest.trim().is_empty() {
            return Some(AnswerKind::Less);
        }
        if w.eq_ignore_ascii_case("new") {
            let lower = rest.to_ascii_lowercase();
            let phrase = "still judged by";
            if let Some(pos) = lower.rfind(phrase) {
                let before_ok = rest[..pos]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_alphanumeric());
                let what = rest[..pos]
                    .trim()
                    .trim_end_matches([';', ',', '.', '—', '-'])
                    .trim();
                let after_phrase = &rest[pos + phrase.len()..];
                let has_space = after_phrase.starts_with([' ', '\t']);
                let check = after_phrase.trim_matches(|c: char| !c.is_alphanumeric());
                if before_ok && has_space && !what.is_empty() && !names_no_check(check) {
                    return Some(AnswerKind::New);
                }
            }
        }
    }
    None
}

fn parse_gate_line<'a>(files: &'a [String], line: &str) -> Option<(&'a str, AnswerKind)> {
    let mut s = strip_list_mark(line.trim());
    if let Some(inner) = strip_wrapped_pair(s, "**") {
        s = inner.trim();
    }
    let after_gate = s
        .strip_prefix("**Gate:**")
        .or_else(|| s.strip_prefix("Gate:"))?
        .trim_start();
    files
        .iter()
        .filter_map(|file| {
            let after_path = strip_path_prefix(after_gate, file)?;
            let after_colon = after_path.trim_start().strip_prefix(':')?;
            let kind = parse_verdict(after_colon).unwrap_or(AnswerKind::Unreadable);
            Some((file.as_str(), kind))
        })
        .max_by_key(|(file, _)| file.len())
}

fn fence_marker(line: &str) -> Option<(u8, usize)> {
    let spaces = line.bytes().take_while(|b| *b == b' ').count();
    if spaces > 3 {
        return None;
    }
    let rest = &line.as_bytes()[spaces..];
    let ch = *rest.first()?;
    if !matches!(ch, b'`' | b'~') {
        return None;
    }
    let count = rest.iter().take_while(|b| **b == ch).count();
    if count < 3 {
        return None;
    }
    if ch == b'`' && rest[count..].contains(&b'`') {
        return None;
    }
    Some((ch, count))
}

/// The single reader of gate answers (`specs/ap/review.md` R16).
pub(crate) fn parse_answers(files: &[String], report: &[u8]) -> GateAnswers {
    let mut best = vec![0u8; files.len()];
    let mut fence: Option<(u8, usize)> = None;
    for raw_line in report.split(|b| *b == b'\n') {
        let line = String::from_utf8_lossy(raw_line);
        let line = line.strip_suffix('\r').unwrap_or(&line);
        if let Some((fch, fcount)) = fence {
            let spaces = line.bytes().take_while(|b| *b == b' ').count();
            let rest = &line.as_bytes()[spaces..];
            let count = rest.iter().take_while(|b| **b == fch).count();
            if spaces <= 3
                && count >= fcount
                && rest[count..].iter().all(|b| matches!(b, b' ' | b'\t'))
            {
                fence = None;
                continue;
            }
        } else if let Some(marker) = fence_marker(line) {
            fence = Some(marker);
            continue;
        }
        if let Some((matched, kind)) = parse_gate_line(files, line)
            && (matches!(kind, AnswerKind::Yes | AnswerKind::Unreadable) || fence.is_none())
            && let Some(idx) = files.iter().position(|f| f == matched)
        {
            best[idx] = best[idx].max(kind as u8);
        }
    }
    let mut out = GateAnswers::default();
    for (file, rank) in files.iter().zip(best) {
        match rank {
            0 | 4 => out.missing.push(file.clone()),
            2 => out.less.push(file.clone()),
            3 => out.new.push(file.clone()),
            5 => out.weakened.push(file.clone()),
            _ => {}
        }
    }
    out
}

fn pr_num(n: &str) -> Option<u64> {
    (!n.starts_with('0') && n.bytes().all(|c| c.is_ascii_digit())).then(|| n.parse().ok())?
}

fn parse_weakened_target(target: &str) -> Option<Vec<(&str, u64, &str)>> {
    let body = (target.len() <= 300).then(|| target.strip_suffix(":weakened_gate"))??;
    let ch = |c: u8| c.is_ascii_alphanumeric() || b"-_.".contains(&c);
    let ok = |p: &str| !p.is_empty() && p.bytes().all(ch);
    let mut out = vec![];
    for group in body.split(';') {
        let (repo, list) = group.split_once('#')?;
        let (o, n) = repo.split_once('/')?;
        (ok(o) && ok(n) && !out.iter().any(|&(r, _, _)| r == repo)).then_some(())?;
        for item in list.split(',') {
            let (n, h) = item.split_once('@')?;
            let num = pr_num(n)?;
            (hex40(h) && !out.iter().any(|&(r, m, _)| r == repo && m == num)).then_some(())?;
            out.push((repo, num, h));
        }
    }
    Some(out)
}

/// Whether `target` is a weakened-gate list holding `(repository, pull_request, head)` (`specs/ap/review.md` R18).
pub(crate) fn weakened_target(
    target: &str,
    repository: &str,
    pull_request: u64,
    head: &str,
) -> bool {
    pull_request > 0
        && hex40(head)
        && parse_weakened_target(target)
            .is_some_and(|es| es.contains(&(repository, pull_request, head)))
}

fn words_match(w: &Value, req: &Value) -> Option<()> {
    let es = parse_weakened_target(w["target"].as_str()?)?;
    if es.len() <= 1 {
        return Some(());
    }
    let words = req["words"].as_str().filter(|_| req["truncated"] != true)?;
    let q = [('"', '"'), ('\'', '\''), ('`', '`'), ('“', '”'), ('‘', '’')];
    let mut ls = vec![];
    for raw in words.lines().filter(|l| !l.trim().is_empty()) {
        let s = raw.trim();
        let s = s.strip_prefix("- ").unwrap_or(s).trim();
        let (s, dot) = s.strip_suffix('.').map_or((s, false), |r| (r.trim(), true));
        let unq = |&(l, r)| s.strip_prefix(l)?.strip_suffix(r);
        let s = q.iter().find_map(unq).unwrap_or(s).trim();
        let b = s.strip_suffix('.').unwrap_or(s);
        let s = if dot { s } else { b };
        let rest = s.trim().strip_suffix(", gate 변경 포함")?;
        let (p, h) = rest
            .strip_suffix(") 승인")
            .and_then(|r| r.rsplit_once(" ("))
            .or_else(|| rest.rsplit_once(" 승인 "))?;
        let ok_h = (8..=40).contains(&h.len())
            && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        let (repo, n) = p.split_once(' ').unwrap_or(("lifecycle-platform", p));
        ls.push(ok_h.then_some((repo, pr_num(n)?, h))?);
    }
    (ls.len() == es.len()).then_some(())?;
    for (er, en, eh) in &es {
        let r = er.split_once('/')?.1;
        let m = |x: &(&str, u64, &str)| x.0 == r && x.1 == *en && eh.starts_with(x.2);
        ls.swap_remove(ls.iter().position(m)?);
    }
    Some(())
}

/// Validates optional `owner_word` on `ap review close` (`specs/ap/review.md` R18).
pub(crate) fn owner_word(r: &Value) -> Result<Option<&str>, Failure> {
    match r.get("owner_word") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .filter(|w| !w.is_empty() && w.len() <= WORD_KEY_MAX)
            .filter(|w| !w.contains(char::is_whitespace))
            .map(Some)
            .ok_or_else(|| error("invalid_input", "owner_word")),
    }
}

fn read_gate_report(s: &impl System, path: &str) -> Result<Vec<u8>, Failure> {
    let p = Path::new(path);
    require!(
        p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir))
            => "review_report_unreadable", "report"
    );
    let bytes = s
        .read(path)
        .map_err(|_| error("review_report_unreadable", "report"))?;
    require!(bytes.len() as u64 <= LIMIT => "review_report_unreadable", "report");
    Ok(bytes)
}

/// `ap review gate`: read-only list of changed gate files and optional report evaluation (R15–R16).
pub(super) fn execute(s: &mut impl System, r: &Value) -> Result<Value, Failure> {
    let repository = text(r, "repository")?;
    let head = text(r, "head")?;
    require!(hex40(head) => "invalid_input", "head");
    let report = match r.get("report") {
        None | Some(Value::Null) => None,
        Some(_) => Some(read_gate_report(s, text(r, "report")?)?),
    };
    let (gates, unmapped) = match resolve_clone(s, repository)? {
        Some(clone) => (changed_gate_files(s, &clone, head)?, false),
        None => (
            ChangedGates {
                files: vec![],
                list_not_refreshed: false,
            },
            true,
        ),
    };
    let mut out = if let Some(bytes) = report {
        let answers = parse_answers(&gates.files, &bytes);
        json!({
            "files": gates.files,
            "missing": answers.missing,
            "weakened": answers.weakened,
            "less": answers.less,
            "new": answers.new,
        })
    } else {
        json!({"files": gates.files})
    };
    if unmapped {
        out["unmapped"] = json!(true);
    }
    if gates.list_not_refreshed {
        out["list_not_refreshed"] = json!(true);
    }
    Ok(out)
}

/// Enforces R17 and R18 on `ap review close` with `Verdict: accept`; returns `AcceptGates`.
pub(super) fn check_accept(
    s: &mut impl System,
    r: &Value,
    review_fields: &Value,
    report_bytes: &[u8],
) -> Result<AcceptGates, Failure> {
    if review_fields["kind"] != "packet" {
        return Ok(AcceptGates::default());
    }
    let Some(repository) = review_fields["repository"]
        .as_str()
        .filter(|t| !t.is_empty())
    else {
        return Ok(AcceptGates::default());
    };
    let head = review_fields["head"]
        .as_str()
        .filter(|h| hex40(h))
        .ok_or_else(|| unread("head", "review_head_unreadable", None))?;
    let Some(clone) = resolve_clone(s, repository)? else {
        return Ok(AcceptGates::default());
    };
    let gates = changed_gate_files(s, &clone, head)?;
    if gates.files.is_empty() {
        return Ok(AcceptGates {
            list_not_refreshed: gates.list_not_refreshed,
            ..AcceptGates::default()
        });
    }
    let answers = parse_answers(&gates.files, report_bytes);
    if !answers.missing.is_empty() {
        return Err(fail(
            "gate_answer_missing",
            "report",
            json!({"files": answers.missing}),
        ));
    }
    if !answers.weakened.is_empty() {
        let Some(word) = owner_word(r)? else {
            return Err(fail(
                "gate_weakened",
                "report",
                json!({"files": answers.weakened}),
            ));
        };
        let pr = review_fields["pull_request"].as_u64().unwrap_or(0);
        let store = r.get("store").and_then(Value::as_str);
        let (w, req) =
            check_owner_word(s, store, word, |t| weakened_target(t, repository, pr, head))?;
        require!(words_match(&w, &req).is_some() => "word_does_not_name_it", "owner_word");
    }
    Ok(AcceptGates {
        less: answers.less,
        new: answers.new,
        list_not_refreshed: gates.list_not_refreshed,
    })
}
