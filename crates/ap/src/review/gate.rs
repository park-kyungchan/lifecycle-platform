//! Gate file detection from Git and the single answer reader (`specs/ap/review.md` R15–R18).
use super::{GIT_SAFE, Reading, WORD_KEY_MAX, check_owner_word_granted, write_set_pattern};
use crate::host::{Failure, LIMIT, Reply, System, args, error, fail, redact, require, text};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Component, Path},
};

const GATE_LIST_PATH: &str = "ci/gate-files.json";

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct GateAnswers {
    pub missing: Vec<String>,
    pub weakened: Vec<String>,
    pub less: Vec<String>,
}

fn hex40(s: &str) -> bool {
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

/// Fetches `origin` `main` (always, so a stale `origin/main` cannot hide a gate file) and fetches
/// `head` when absent locally, then computes `(origin_main, base)` per `specs/ap/review.md` R15.
fn fetch_and_base(
    s: &mut impl System,
    clone: &str,
    head: &str,
) -> Result<(String, String), Failure> {
    git_ok(
        s,
        clone,
        &[
            "fetch",
            "--quiet",
            "origin",
            "+refs/heads/main:refs/remotes/origin/main",
        ],
        120_000,
        "repository",
        "fetch_main",
    )?;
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
        git_ok(
            s,
            clone,
            &["fetch", "--quiet", "origin", head],
            120_000,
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
    let anc = git_raw(
        s,
        clone,
        &["merge-base", "--is-ancestor", head, &origin_main],
        30_000,
    )?;
    let base = match anc.exit {
        Some(1) => {
            let out = git_ok(
                s,
                clone,
                &["merge-base", &origin_main, head],
                30_000,
                "head",
                "merge_base_failed",
            )?;
            std::str::from_utf8(&out)
                .map(str::trim)
                .ok()
                .filter(|o| hex40(o))
                .ok_or_else(|| unread("head", "merge_base_failed", None))?
                .to_owned()
        }
        Some(0) => {
            let fp = git_ok(
                s,
                clone,
                &["rev-list", "--first-parent", &origin_main],
                30_000,
                "head",
                "first_parent_failed",
            )?;
            let on_first_parent = std::str::from_utf8(&fp)
                .map_err(|_| unread("head", "first_parent_failed", None))?
                .lines()
                .any(|l| l == head);
            if on_first_parent {
                git_commit_oid(s, clone, &format!("{head}^1"), "head", "head_has_no_parent")?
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
                    .ok_or_else(|| unread("head", "merge_base_failed", None))?
                    .to_owned()
            }
        }
        _ => return Err(unread("head", "is_ancestor_failed", Some(&anc.bytes))),
    };
    Ok((origin_main, base))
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

fn changed_gate_files(
    s: &mut impl System,
    clone: &str,
    head: &str,
) -> Result<Vec<String>, Failure> {
    let (origin_main, base) = fetch_and_base(s, clone, head)?;
    let mut patterns = BTreeSet::new();
    for commit in [&base, &origin_main] {
        if let Some(list) = read_list_at(s, clone, commit)? {
            patterns.extend(list);
        }
    }
    if patterns.is_empty() {
        return Ok(vec![]);
    }
    let raw = git_ok(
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
            &base,
            head,
        ],
        30_000,
        "gate_files",
        "diff_failed",
    )?;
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
    let mut matched = BTreeSet::new();
    let mut unusable = BTreeSet::new();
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
        let new_mode = parts[1];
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
    Ok(matched.into_iter().collect())
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AnswerKind {
    No = 1,
    Less = 2,
    Yes = 3,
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

fn parse_verdict(raw: &str) -> Option<AnswerKind> {
    let trimmed = raw.trim();
    let unwrapped = strip_wrapped_pair(trimmed, "**")
        .or_else(|| strip_wrapped_pair(trimmed, "`"))
        .unwrap_or(trimmed)
        .trim();
    if unwrapped == "no" {
        return Some(AnswerKind::No);
    }
    if unwrapped == "yes" {
        return Some(AnswerKind::Yes);
    }
    if let Some((word, rest)) = unwrapped.split_once(':') {
        let w = word.trim();
        let w = strip_wrapped_pair(w, "**")
            .or_else(|| strip_wrapped_pair(w, "`"))
            .unwrap_or(w)
            .trim();
        let what = rest.trim();
        return match w {
            "yes" => Some(AnswerKind::Yes),
            "less" if !what.is_empty() => Some(AnswerKind::Less),
            _ => None,
        };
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
    for file in files {
        let Some(after_path) = strip_path_prefix(after_gate, file) else {
            continue;
        };
        let Some(after_colon) = after_path.trim_start().strip_prefix(':') else {
            continue;
        };
        if let Some(kind) = parse_verdict(after_colon) {
            return Some((file.as_str(), kind));
        }
    }
    None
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
            && (kind == AnswerKind::Yes || fence.is_none())
            && let Some(idx) = files.iter().position(|f| f == matched)
        {
            best[idx] = best[idx].max(kind as u8);
        }
    }
    let mut out = GateAnswers::default();
    for (file, rank) in files.iter().zip(best) {
        match rank {
            0 => out.missing.push(file.clone()),
            2 => out.less.push(file.clone()),
            3 => out.weakened.push(file.clone()),
            _ => {}
        }
    }
    out
}

/// Whether `target` is `<repository>#<pull_request>:weakened_gate` (`specs/ap/review.md` R18).
pub(crate) fn weakened_target(target: &str, repository: &str, pull_request: u64) -> bool {
    pull_request > 0 && target == format!("{repository}#{pull_request}:weakened_gate")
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

fn commit_time(s: &mut impl System, clone: &str, head: &str) -> Result<u64, Failure> {
    let out = git_ok(
        s,
        clone,
        &["show", "-s", "--format=%ct", head],
        30_000,
        "head",
        "commit_time_unreadable",
    )?;
    std::str::from_utf8(&out)
        .ok()
        .and_then(|t| t.trim().parse::<u64>().ok())
        .ok_or_else(|| unread("head", "commit_time_unreadable", None))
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
    let (files, unmapped) = match resolve_clone(s, repository)? {
        Some(clone) => (changed_gate_files(s, &clone, head)?, false),
        None => (vec![], true),
    };
    if let Some(bytes) = report {
        let answers = parse_answers(&files, &bytes);
        let mut out = json!({
            "files": files,
            "missing": answers.missing,
            "weakened": answers.weakened,
            "less": answers.less,
        });
        if unmapped {
            out["unmapped"] = json!(true);
        }
        Ok(out)
    } else if unmapped {
        Ok(json!({"files": files, "unmapped": true}))
    } else {
        Ok(json!({"files": files}))
    }
}

/// Enforces R17 and R18 on `ap review close` with `Verdict: accept`; returns files answered `less`.
pub(super) fn check_accept(
    s: &mut impl System,
    r: &Value,
    review_fields: &Value,
    report_bytes: &[u8],
) -> Result<Vec<String>, Failure> {
    if review_fields["kind"] != "packet" {
        return Ok(vec![]);
    }
    let Some(repository) = review_fields["repository"]
        .as_str()
        .filter(|t| !t.is_empty())
    else {
        return Ok(vec![]);
    };
    let head = review_fields["head"]
        .as_str()
        .filter(|h| hex40(h))
        .ok_or_else(|| unread("head", "review_head_unreadable", None))?;
    let Some(clone) = resolve_clone(s, repository)? else {
        return Ok(vec![]);
    };
    let files = changed_gate_files(s, &clone, head)?;
    if files.is_empty() {
        return Ok(vec![]);
    }
    let answers = parse_answers(&files, report_bytes);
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
        let granted_at =
            check_owner_word_granted(s, store, word, |t| weakened_target(t, repository, pr))?;
        let committed_at = commit_time(s, &clone, head)?;
        if committed_at > granted_at {
            return Err(fail(
                "word_expired",
                "owner_word",
                json!({"committed_at": committed_at, "granted_at": granted_at}),
            ));
        }
    }
    Ok(answers.less)
}
