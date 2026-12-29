//! `ap intent`: the intent of an objective drafted with its success criteria, amended, led, confirmed,
//! checked and closed, and shown (README "One intent", `specs/ap/intent.md`).
use crate::host::{Failure, Host, System, error, fail, id};
use crate::store::{self, Actor, Applied, Lead, at, bad, only, shaped, sized};
use serde_json::{Map, Value, json};
use std::{ffi::OsString, io::Write, process::ExitCode};

/// A refusal of the call: `after` the last step this call applied, `intent` the intent it names or
/// drafted, `criteria` the keys of the criteria it added.
#[derive(Debug)]
pub struct Refusal {
    pub code: String,
    pub field: String,
    pub detail: Value,
    pub after: Option<String>,
    pub intent: Option<String>,
    pub criteria: Vec<String>,
}
#[derive(Default)]
struct Done {
    after: Option<String>,
    intent: Option<String>,
    criteria: Vec<String>,
}
type Plain<S> = fn(&mut S, Option<&str>, &Actor<'_>, String, Value) -> Result<Applied, Failure>;
type Role<S> =
    fn(&mut S, Option<&str>, &Actor<'_>, String, Value, &Lead) -> Result<Applied, Failure>;
/// An action without the role, or one of the two that carry it (`assume_intent`, `confirm_intent_delegated`).
enum Act<S> {
    Plain(Plain<S>),
    Role(Role<S>),
}
/// One action of a writing `op`: the action, its engine action type name, its request id suffix,
/// its parameters, and the object read back (`kind`, and its key, or none when the action creates it).
struct Plan<S> {
    act: Act<S>,
    action_name: &'static str,
    suffix: &'static str,
    p: Value,
    kind: &'static str,
    key: Option<String>,
}
impl<S> Plan<S> {
    /// An action on the intent `key`, read back as the intent.
    fn on(
        act: Act<S>,
        action_name: &'static str,
        suffix: &'static str,
        p: Value,
        key: &str,
    ) -> Self {
        let (kind, key) = ("intent", Some(key.to_owned()));
        Self {
            act,
            action_name,
            suffix,
            p,
            kind,
            key,
        }
    }
}
/// The texts of `draft` and `amend`, with the schema's bounds; the first two are required by `draft`.
const SUBSTANCE: [(&str, usize); 6] = [
    ("outcome", 1200),
    ("first_user", 600),
    ("why", 800),
    ("not_included", 800),
    ("constraints", 800),
    ("directory", 300),
];
/// How the statement of a criterion about the first real use begins (R30).
const FIRST_USE: &str = "First use:";
/// The check of the criterion that `draft` adds itself (R30).
const FIRST_USE_CHECK: &str = "The evidence names the day, who used it, and what that use showed, read from a record of it; a test or a trial by its author is no use.";
/// The findings a refusal `findings_left` names by key (R31).
const FINDINGS_NAMED: usize = 20;
/// What to do with each finding left on an intent, by the store's own actions (R31, R33).
const FINDINGS_HINT_RETIRE: &str = "For each finding: move it to an open intent (ont action plan_finding_as_intent), close it when the change is made (close_finding), or dismiss it with a reason (dismiss_finding); then retire the intent.";
const FINDINGS_HINT_CLOSE: &str = "For each finding: move it to an open intent (ont action plan_finding_as_intent), close it when the change is made (close_finding), or dismiss it with a reason (dismiss_finding); then close the intent.";
/// Maximum criteria accepted in a single `op: sync` call (R34).
const MAX_SYNC_CRITERIA: usize = 50;
/// What a refusal of `confirm` on the first use alone says, and how to get past it (R32).
const FIRST_USE_ALONE: &str =
    "Only the first use stands: the intent has no other success criterion that is not waived.";
const FIRST_USE_HINT: &str = "Add a success criterion, then confirm: `ap intent` with `op` `criterion`, `do` `add`, `intent`, `statement` and `check`.";
/// Maximum clarification questions across rounds.
const MAX_QUESTIONS: usize = 25;
/// Valid SDD entry modes on an intent.
const ENTRY_MODES: [&str; 2] = ["requirements_first", "design_first"];
/// Canonical clarification focus vocabulary (warning-only in Phase A, R28).
const CANONICAL_FOCUS: [&str; 6] = [
    "niche_problem",
    "host_lifecycle",
    "edge_failure",
    "ontology_fit",
    "criteria_lock",
    "other",
];
/// The five substantive canonical focus axes tracked by `uncovered_focus_axes` (excluding `other`).
const SUBSTANTIVE_FOCUS: [&str; 5] = [
    "niche_problem",
    "host_lifecycle",
    "edge_failure",
    "ontology_fit",
    "criteria_lock",
];
/// Target ops admitted by read-only `op: readiness` (R27).
const READINESS_OPS: [&str; 3] = ["confirm", "design", "close"];
/// A string of at most `max` bytes (an empty one is the store's to refuse), or none when not required.
fn text<'a>(
    v: Option<&'a Value>,
    f: &str,
    max: usize,
    required: bool,
) -> Result<Option<&'a str>, Failure> {
    match v {
        None if !required => Ok(None),
        Some(Value::String(t)) if t.len() <= max => Ok(Some(t)),
        Some(Value::String(t)) => Err(fail(
            "invalid_input",
            f,
            json!({"bytes": t.len(), "limit": max}),
        )),
        _ => Err(bad(f)),
    }
}
fn need<'a>(r: &'a Value, k: &str, max: usize) -> Result<&'a str, Failure> {
    Ok(text(r.get(k), k, max, true)?.unwrap_or_default())
}
/// A native key of 1 to 512 bytes.
fn key<'a>(r: &'a Value, k: &str) -> Result<&'a str, Failure> {
    sized(&r[k], k, 512)
}
/// The key of a new intent: 1 to 60 bytes of lower-case ASCII letters, digits and `-`, a letter first.
fn new_key(r: &Value) -> Result<&str, Failure> {
    let ok = |t: &&str| {
        (1..=60).contains(&t.len())
            && t.starts_with(|c: char| c.is_ascii_lowercase())
            && t.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    };
    r["intent"].as_str().filter(ok).ok_or_else(|| bad("intent"))
}
/// At most 25 questions across rounds, each with a nonempty `question` and `default`, optional
/// `answer`, and optional `round` (integer >= 1) and `focus` (1..=120 bytes) stored in `clarify_rounds`.
fn questions(q: &Value) -> Result<(Value, Option<Value>), Failure> {
    let list = q.as_array().ok_or_else(|| bad("questions"))?;
    if list.len() > MAX_QUESTIONS {
        return Err(fail("too_many_questions", "questions", json!(list.len())));
    }
    let mut qs = Vec::with_capacity(list.len());
    let mut meta: Vec<Value> = vec![];
    for (i, q) in list.iter().enumerate() {
        let at = format!("questions.{i}.");
        only(q, "question default answer round focus", &at)?;
        let filled = |k: &str| {
            q[k].as_str()
                .filter(|t| !t.is_empty())
                .ok_or_else(|| bad(&format!("{at}{k}")))
        };
        let answer = text(q.get("answer"), &format!("{at}answer"), usize::MAX, false)?;
        let round = match q.get("round") {
            None => None,
            Some(v) => Some(
                v.as_i64()
                    .filter(|n| *n >= 1)
                    .ok_or_else(|| bad(&format!("{at}round")))?,
            ),
        };
        let focus = match q.get("focus") {
            None => None,
            Some(v) => Some(sized(v, &format!("{at}focus"), 120)?),
        };
        if round.is_some() || focus.is_some() {
            meta.push(json!({
                "index": (i + 1) as i64,
                "round": round.unwrap_or(1),
                "focus": focus.unwrap_or(""),
            }));
        }
        qs.push(json!({
            "question": filled("question")?,
            "default": filled("default")?,
            "answer": answer.unwrap_or("")
        }));
    }
    let clarify_rounds = (!meta.is_empty()).then_some(Value::from(meta));
    Ok((Value::from(qs), clarify_rounds))
}
/// Whether `s` is a valid repo-relative design path `<owner>/<repo>:<path>` with optional `@<sha>`.
fn repo_design_ok(path: &str) -> bool {
    let Some((repo, rest)) = path.split_once(':') else {
        return false;
    };
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    let part_ok = |s: &str| {
        !s.is_empty()
            && !s.contains('/')
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !part_ok(owner) || !part_ok(name) {
        return false;
    }
    let rel = match rest.rsplit_once('@') {
        Some((p, sha))
            if (7..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            p
        }
        Some(_) => return false,
        None => rest,
    };
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
}
/// The path of a design record (R25): either an absolute host path (`/...`) or a repo-relative
/// Git path `<owner>/<repo>:<path>[@<sha>]`, 1 to 300 bytes, no component `..`. The file is read by `write`
/// only for an intent of the lane `objective` (`design_checked`).
fn design(r: &Value) -> Result<&str, Failure> {
    let path = r["design"].as_str().filter(|p| {
        !p.is_empty()
            && p.len() <= 300
            && ((p.starts_with('/') && !p.split('/').any(|c| c == "..")) || repo_design_ok(p))
    });
    path.ok_or_else(|| bad("design"))
}
/// The header of the table of a design's section `## Ontology` (R25).
pub const ONTOLOGY_HEADER: &str = "| Decision | Data | Logic | Action | Security | Answered by |";
/// The cells of one table line: the text between its pipes, trimmed, `\|` an escaped pipe; none when the
/// line does not start and end with a pipe.
fn cells(line: &str) -> Option<Vec<String>> {
    let inner = line.trim().strip_prefix('|')?;
    let (mut cells, mut cell, mut escaped) = (vec![], String::new(), false);
    for c in inner.chars() {
        if c == '|' && !escaped {
            cells.push(std::mem::take(&mut cell).trim().to_owned());
        } else {
            cell.push(c);
        }
        escaped = c == '\\' && !escaped;
    }
    cell.trim().is_empty().then_some(cells)
}
/// Whether `s` has the form of a unit key: 1 to 59 bytes, a lowercase letter first, then lowercase
/// letters, digits and `-`.
fn unit_key_form(s: &str) -> bool {
    (1..=59).contains(&s.len())
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
/// Whether a cell "Answered by" names a store call (`ap status ...`, `ont fn <name>`, `ont render <view>`,
/// `ont search <type>`, arguments after the name allowed) or a gap (`gap <unit key>`), in backticks or not.
fn answered_by(cell: &str) -> bool {
    let c = cell.trim();
    let c = c
        .strip_prefix('`')
        .and_then(|c| c.strip_suffix('`'))
        .unwrap_or(c)
        .trim();
    let words: Vec<&str> = c.split_whitespace().collect();
    let name = |w: &&str| {
        w.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    match words.as_slice() {
        ["ap", "status", ..] => true,
        ["ont", "fn" | "render" | "search", n, ..] => name(n),
        ["gap", key] => unit_key_form(key),
        _ => false,
    }
}
/// The section `## Ontology` of a design (R25), read for its form only: the first line that is that heading,
/// then (after blank lines) the one line `none: <reason>` with a reason, or a table with the header
/// `ONTOLOGY_HEADER`, its separator line and at least one row of six cells, the first five not empty and the
/// last a store call or a gap. The form `"table"` or `"none"` and the count of rows; `design_unreadable` over
/// 1 MiB, `design_ontology_missing` without the heading, `design_ontology_malformed` with the number of the
/// first line that breaks the form. No model, no store: the bytes alone.
pub fn ontology(bytes: &[u8]) -> Result<(&'static str, usize), Failure> {
    if bytes.len() as u64 > crate::host::LIMIT {
        return Err(fail("design_unreadable", "design", json!(bytes.len())));
    }
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let heading = lines.iter().position(|l| l.trim_end() == "## Ontology");
    let heading = heading.ok_or_else(|| error("design_ontology_missing", "design"))?;
    let malformed = |n: usize| fail("design_ontology_malformed", "design", json!(n + 1));
    let mut n = heading + 1;
    while n < lines.len() && lines[n].trim().is_empty() {
        n += 1;
    }
    let Some(first) = lines.get(n) else {
        return Err(malformed(n.min(lines.len().saturating_sub(1))));
    };
    if let Some(reason) = first.trim().strip_prefix("none:") {
        return match reason.trim().is_empty() {
            true => Err(malformed(n)),
            false => Ok(("none", 0)),
        };
    }
    if first.trim() != ONTOLOGY_HEADER {
        return Err(malformed(n));
    }
    let dashes = |c: &String| {
        let d = c.trim_start_matches(':').trim_end_matches(':');
        !d.is_empty() && d.bytes().all(|b| b == b'-')
    };
    match lines.get(n + 1).and_then(|l| cells(l)) {
        Some(sep) if sep.len() == 6 && sep.iter().all(dashes) => {}
        _ => return Err(malformed(n + 1)),
    }
    let mut rows = 0;
    for (i, line) in lines.iter().enumerate().skip(n + 2) {
        if !line.trim_start().starts_with('|') {
            break;
        }
        match cells(line) {
            Some(c)
                if c.len() == 6 && c[..5].iter().all(|x| !x.is_empty()) && answered_by(&c[5]) =>
            {
                rows += 1;
            }
            _ => return Err(malformed(i)),
        }
    }
    match rows {
        0 => Err(malformed(n + 2)),
        _ => Ok(("table", rows)),
    }
}
/// Whether intent `key` is of the lane `objective` (R25): one of its units is of that lane, or it has no
/// unit yet.
fn objective(s: &mut impl System, store: Option<&str>, key: &str) -> Result<bool, Failure> {
    let view = "units_of_intent";
    let units = at(
        store::view_keys(s, store, view, json!({"intent": key})),
        view,
    )?;
    for unit in units.iter().map(String::as_str) {
        if at(store::get(s, store, "unit", unit), "unit")?.is_some_and(|u| u["lane"] == "objective")
        {
            return Ok(true);
        }
    }
    Ok(units.is_empty())
}
/// The design file at `path` read through the port, then its section `## Ontology` (R25) and
/// non-blocking `null_hypothesis` check (R26): a path that is not a host path, or a file that
/// cannot be read, is `design_unreadable`.
fn design_checked_with_warnings(
    s: &impl System,
    path: &str,
) -> Result<((&'static str, usize), Vec<Value>), Failure> {
    if !path.starts_with('/') {
        return Err(fail(
            "design_unreadable",
            "design",
            json!("not a host path"),
        ));
    }
    let bytes = s.read(path);
    let bytes =
        bytes.map_err(|e| fail("design_unreadable", "design", json!(e.kind().to_string())))?;
    let ont = ontology(&bytes)?;
    let warnings = match null_hypothesis(&bytes) {
        Ok(_) => vec![],
        Err(f) => vec![json!({"code": f.code, "field": f.field, "detail": f.detail})],
    };
    Ok((ont, warnings))
}
/// The file at `path`, a regular file of at most 1 MiB (`design_unreadable` otherwise), read with the file
/// system alone.
fn read_design(path: &str) -> Result<Vec<u8>, Failure> {
    use std::io::Read;
    let unreadable = |d: String| fail("design_unreadable", "path", json!(d));
    let meta = std::fs::metadata(path).map_err(|e| unreadable(e.kind().to_string()))?;
    if !meta.is_file() {
        return Err(unreadable("not a regular file".into()));
    }
    let file = std::fs::File::open(path).map_err(|e| unreadable(e.kind().to_string()))?;
    let mut bytes = vec![];
    let read = file.take(crate::host::LIMIT + 1).read_to_end(&mut bytes);
    read.map_err(|e| unreadable(e.kind().to_string()))?;
    if bytes.len() as u64 > crate::host::LIMIT {
        return Err(unreadable("over 1 MiB".into()));
    }
    Ok(bytes)
}
/// Result of validating the structured `## Null Hypothesis` / `## Alternatives` section (R26).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NullHypothesisCheck {
    pub heading: String,
    pub rows: usize,
}
fn leading_spaces(line: &str) -> (usize, &str) {
    let count = line.bytes().take_while(|&b| b == b' ').count();
    (count, &line[count..])
}
/// Top-level CommonMark §4.5 opening fence: 0..=3 spaces + >= 3 `` ` `` (no backtick in info
/// string) or `>= 3` `~`. Blockquote/list-item container nesting (§5.1–§5.3) is an explicit
/// non-goal (R26, Design v8 §2 21.2b).
fn fence_open(line: &str) -> Option<(u8, usize)> {
    let (indent, rest) = leading_spaces(line);
    if indent > 3 {
        return None;
    }
    let ch = *rest.as_bytes().first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let len = rest.bytes().take_while(|&b| b == ch).count();
    if len < 3 {
        return None;
    }
    if ch == b'`' && rest.as_bytes()[len..].contains(&b'`') {
        return None;
    }
    Some((ch, len))
}
/// Top-level CommonMark §4.5 closing fence: 0..=3 spaces + >= `min_len` of `ch` + optional
/// spaces/tabs to EOL.
fn fence_close(line: &str, ch: u8, min_len: usize) -> bool {
    let (indent, rest) = leading_spaces(line);
    if indent > 3 {
        return false;
    }
    let len = rest.bytes().take_while(|&b| b == ch).count();
    if len < min_len {
        return false;
    }
    rest.as_bytes()[len..]
        .iter()
        .all(|&b| b == b' ' || b == b'\t')
}
/// Advance top-level CommonMark §4.5 fence state. Returns `true` if `line` is part of a fence.
fn advance_fence(fence: &mut Option<(u8, usize)>, line: &str) -> bool {
    if let Some((ch, min_len)) = *fence {
        if fence_close(line, ch, min_len) {
            *fence = None;
        }
        return true;
    }
    if let Some(open) = fence_open(line) {
        *fence = Some(open);
        return true;
    }
    false
}
fn is_null_hypothesis_heading(line: &str) -> bool {
    let (indent, rest) = leading_spaces(line);
    if indent > 3 {
        return false;
    }
    let Some(after_hashes) = rest.strip_prefix("##") else {
        return false;
    };
    if !matches!(after_hashes.as_bytes().first(), Some(b' ' | b'\t')) {
        return false;
    }
    let trimmed = after_hashes
        .trim_start_matches([' ', '\t'])
        .trim_end_matches([' ', '\t']);
    let without_num = {
        let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 && trimmed.as_bytes().get(digits) == Some(&b'.') {
            let after_dot = &trimmed[digits + 1..];
            if matches!(after_dot.as_bytes().first(), Some(b' ' | b'\t')) {
                after_dot.trim_start_matches([' ', '\t'])
            } else {
                trimmed
            }
        } else {
            trimmed
        }
    };
    let lower = without_num.to_ascii_lowercase();
    lower.starts_with("null hypothesis") || lower.starts_with("alternatives")
}
/// CommonMark §4.2 level-1 or level-2 ATX heading (`#` or `##` followed by space, tab, or EOL).
fn is_section_boundary(line: &str) -> bool {
    let (indent, rest) = leading_spaces(line);
    if indent > 3 {
        return false;
    }
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if hashes != 1 && hashes != 2 {
        return false;
    }
    matches!(rest.as_bytes().get(hashes), None | Some(b' ' | b'\t'))
}
fn is_table_divider(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('|') {
        return false;
    }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut saw_cell = false;
    for cell in inner.split('|') {
        let c = cell.trim();
        let d = c.trim_start_matches(':').trim_end_matches(':');
        if d.is_empty() || !d.bytes().all(|b| b == b'-') {
            return false;
        }
        saw_cell = true;
    }
    saw_cell
}
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
fn has_token_boundary(line: &str, token: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = line[start..].find(token) {
        let abs = start + pos;
        let end = abs + token.len();
        let left_ok = line[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !is_word_char(c));
        let right_ok = line[end..].chars().next().is_none_or(|c| !is_word_char(c));
        if left_ok && right_ok {
            return true;
        }
        start = end;
    }
    false
}
fn is_substantive_null_row(line: &str) -> bool {
    let has_null_marker = line.contains("`NO`") || has_token_boundary(line, "construct=none");
    let has_verdict = has_token_boundary(line, "REJECTED")
        || has_token_boundary(line, "HELD")
        || has_token_boundary(line, "ACCEPTED");
    has_null_marker && has_verdict
}
/// Checks the structured `## Null Hypothesis` / `## Alternatives` section of a design (R26).
/// Tracks top-level CommonMark §4.5 fenced code blocks exclusively here so `ontology()` stays byte-for-byte unchanged.
pub fn null_hypothesis(bytes: &[u8]) -> Result<NullHypothesisCheck, Failure> {
    if bytes.len() as u64 > crate::host::LIMIT {
        return Err(fail("design_unreadable", "design", json!(bytes.len())));
    }
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let mut fence: Option<(u8, usize)> = None;
    let mut heading_idx: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        if advance_fence(&mut fence, line) {
            continue;
        }
        if is_null_hypothesis_heading(line) {
            heading_idx = Some(i);
            break;
        }
    }
    let heading_idx =
        heading_idx.ok_or_else(|| error("design_null_hypothesis_missing", "design"))?;
    let heading = lines[heading_idx].trim().to_owned();
    let mut content_lines = 0usize;
    let mut valid_rows = 0usize;
    let mut section_fence: Option<(u8, usize)> = None;
    for line in lines.iter().skip(heading_idx + 1) {
        if advance_fence(&mut section_fence, line) {
            continue;
        }
        if is_section_boundary(line) {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || is_table_divider(trimmed) {
            continue;
        }
        content_lines += 1;
        if is_substantive_null_row(trimmed) {
            valid_rows += 1;
        }
    }
    if content_lines == 0 {
        return Err(fail(
            "design_null_hypothesis_empty",
            "design",
            json!(heading_idx + 1),
        ));
    }
    if valid_rows == 0 {
        return Err(fail(
            "design_null_hypothesis_no_option",
            "design",
            json!(heading_idx + 1),
        ));
    }
    Ok(NullHypothesisCheck {
        heading,
        rows: valid_rows,
    })
}
/// `ap intent check-design [--strict] <absolute path>` (R26): the verdict of `ontology` and
/// `null_hypothesis` on that one file, by its arguments alone: no standard input, no store, no write.
pub fn check_design(argv: &[OsString]) -> Result<Value, Failure> {
    let (strict, path) = match argv {
        [path] => (false, path),
        [flag, path] if flag == "--strict" => (true, path),
        _ => return Err(fail("usage", "args", json!(argv.len()))),
    };
    let lossy = path.to_string_lossy();
    let path = (path.to_str())
        .filter(|p| p.starts_with('/'))
        .ok_or_else(|| fail("usage", "args", json!(lossy)))?;
    let bytes = read_design(path)?;
    let (form, rows) = ontology(&bytes)?;
    match null_hypothesis(&bytes) {
        Ok(nh) => Ok(json!({
            "status": "ok",
            "path": path,
            "ontology": form,
            "rows": rows,
            "null_hypothesis": {"ok": true, "code": Value::Null, "rows": nh.rows},
            "warnings": [],
        })),
        Err(f) if strict => Err(f),
        Err(f) => Ok(json!({
            "status": "ok",
            "path": path,
            "ontology": form,
            "rows": rows,
            "null_hypothesis": {"ok": false, "code": f.code},
            "warnings": [{"code": f.code, "field": f.field, "detail": f.detail}],
        })),
    }
}
fn entry_mode(r: &Value, allow_blank: bool) -> Result<Option<&str>, Failure> {
    match r.get("entry_mode") {
        None => Ok(None),
        Some(Value::Null) if allow_blank => Ok(None),
        Some(Value::String(s)) if allow_blank && s.trim().is_empty() => Ok(None),
        Some(v) => v
            .as_str()
            .filter(|m| ENTRY_MODES.contains(m))
            .map(Some)
            .ok_or_else(|| bad("entry_mode")),
    }
}
/// Non-blocking warnings for `questions[].focus` on `op: clarify` (R28).
fn focus_warnings(q: &Value) -> Vec<Value> {
    let mut warnings = vec![];
    for (i, item) in q.as_array().into_iter().flatten().enumerate() {
        let field = format!("questions.{i}.focus");
        match item.get("focus").and_then(Value::as_str).map(str::trim) {
            None | Some("") => warnings.push(json!({
                "code": "missing_focus",
                "field": field,
                "allowed": CANONICAL_FOCUS,
            })),
            Some(f) if !CANONICAL_FOCUS.contains(&f) => warnings.push(json!({
                "code": "non_canonical_focus",
                "field": field,
                "value": f,
                "allowed": CANONICAL_FOCUS,
            })),
            Some(_) => {}
        }
    }
    warnings
}
/// Non-blocking warning when `entry_mode` is omitted, `null`, or empty/whitespace on `op: draft` (R29).
fn missing_entry_mode_warning(r: &Value) -> Option<Value> {
    let missing = r
        .get("entry_mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none();
    missing.then(|| {
        json!({
            "code": "missing_entry_mode",
            "field": "entry_mode",
            "allowed": ENTRY_MODES,
        })
    })
}
/// The substance of `draft` (`required`) or `amend` into the parameters `p`.
fn substance(r: &Value, p: &mut Map<String, Value>, required: bool) -> Result<(), Failure> {
    for (i, (k, max)) in SUBSTANCE.into_iter().enumerate() {
        if let Some(t) = text(r.get(k), k, max, required && i < 2)? {
            p.insert(k.into(), json!(t));
        }
    }
    if let Some(m) = entry_mode(r, required)? {
        p.insert("entry_mode".into(), json!(m));
    }
    if let Some(q) = r.get("questions") {
        let (qs, rounds) = questions(q)?;
        p.insert("questions".into(), qs);
        if let Some(rounds) = rounds {
            p.insert("clarify_rounds".into(), rounds);
        }
    }
    Ok(())
}
/// One criterion of intent `key`: `statement` 1 to 600 bytes, `check` 1 to 800, optional `baseline` to 300.
fn criterion(c: &Value, at: &str, key: &str) -> Result<Value, Failure> {
    let statement = sized(&c["statement"], &format!("{at}statement"), 600)?;
    let check = sized(&c["check"], &format!("{at}check"), 800)?;
    let mut p = json!({"intent": id("intent", key), "statement": statement, "check": check});
    if let Some(b) = text(c.get("baseline"), &format!("{at}baseline"), 300, false)? {
        p["baseline"] = json!(b);
    }
    Ok(p)
}
/// The criteria of `draft`: 1 to 12, each checked as `criterion` before anything is applied.
fn criteria(r: &Value, key: &str) -> Result<Vec<Value>, Failure> {
    let Some(list) = r.get("criteria") else {
        return Ok(vec![]);
    };
    let list = list.as_array().filter(|l| (1..=12).contains(&l.len()));
    let list = list.ok_or_else(|| bad("criteria"))?;
    let one = |(i, c): (usize, &Value)| {
        let at = format!("criteria.{i}.");
        only(c, "statement check baseline", &at)?;
        criterion(c, &at, key)
    };
    list.iter().enumerate().map(one).collect()
}
/// Whether the statement of the criterion `c` is about the first use (R30).
fn about_first_use(c: &Value) -> bool {
    let statement = c["statement"].as_str();
    statement.is_some_and(|t| t.starts_with(FIRST_USE))
}
/// The criterion of the first use that `draft` adds when none of the `given` ones is about it (R30).
fn first_use(r: &Value, key: &str, given: &[Value]) -> Option<Value> {
    if given.iter().any(about_first_use) {
        return None;
    }
    let user = r["first_user"].as_str().unwrap_or_default();
    let user = user.trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    let said = |user: &str| {
        format!("{FIRST_USE} {user} has used it once for real, and what it showed is recorded")
    };
    let room = 600 - said("").len();
    let statement = match user.len() > room {
        true => said(&format!("{}...", crate::status::cut(user, room - 3).0)),
        false => said(user),
    };
    Some(json!({"intent": id("intent", key), "statement": statement, "check": FIRST_USE_CHECK}))
}
/// Validate pre-fetched `finding` rows (`state` in `open|planned`) against intent `key` (R31, R33).
fn findings_settled_rows(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    verb: &str,
    rows: Vec<store::Found>,
) -> Result<(), Failure> {
    let mut left: Vec<String> = rows
        .into_iter()
        .filter(|(_, f)| f["intent"]["native_key"] == key)
        .map(|(k, _)| k)
        .collect();
    if left.is_empty() {
        return Ok(());
    }
    let intent = at(store::get(s, store, "intent", key), "intent")?;
    let ended = |i: &Value| matches!(i["status"].as_str(), Some("met" | "retired"));
    if intent.as_ref().is_none_or(ended) {
        return Ok(());
    }
    let count = left.len();
    left.sort();
    left.truncate(FINDINGS_NAMED);
    let hint = if verb == "close" {
        FINDINGS_HINT_CLOSE
    } else {
        FINDINGS_HINT_RETIRE
    };
    Err(fail(
        "findings_left",
        "intent",
        json!({"count": count, "findings": left, "hint": hint}),
    ))
}
/// `findings_left` when a finding `open` or `planned` has the intent `key` as its `intent` (R31, R33). An intent
/// that has ended already is the store's to answer.
fn findings_settled(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    verb: &str,
) -> Result<(), Failure> {
    // `intent` is optional on a finding, so a filter on it is not qualified: the rows are kept here.
    let live = vec![json!({"in": ["state", ["open", "planned"]]})];
    let live = store::search_selected(s, store, "finding", live, &["intent"], store::BULK_PAGE);
    let rows = at(live, "findings")?;
    findings_settled_rows(s, store, key, verb, rows)
}
type CloseParts = (
    Vec<store::Found>,
    Vec<store::Found>,
    Vec<store::Found>,
    Vec<store::Found>,
);
/// One `ont read` over domain `work` (0 retries, 10 s bound) for `readiness(for: "close")`:
/// fetches `criterion`, `request(intent)`, `request(subject)`, and open/planned `finding` rows
/// together so `readiness` stays at 1 `read` call and 0 `search` calls (R18, R27, R33).
fn read_close_parts(s: &mut impl System, store: Option<&str>, key: &str) -> Option<CloseParts> {
    let eq = |k: &str, v: Value| json!({"eq": [k, v]});
    let intent_id = id("intent", key);
    let req_s = |field: &str| {
        json!({
            "op": "search",
            "request": {
                "object_type": "request",
                "where": {"all": [eq(field, intent_id.clone()), eq("status", json!("current")), eq("route", json!(field))]},
                "select": [field, "topic", "kind", "said_at", "words_verified"],
                "limit": store::BULK_PAGE,
            }
        })
    };
    let reads = vec![
        json!({"op": "search", "request": {"object_type": "criterion", "where": {"all": [eq("intent", intent_id.clone())]}, "limit": store::STATUS_PAGE}}),
        req_s("intent"),
        req_s("subject"),
        json!({"op": "search", "request": {"object_type": "finding", "where": {"all": [{"in": ["state", ["open", "planned"]]}]}, "select": ["intent"], "limit": store::BULK_PAGE}}),
    ];
    let body = json!({"domain": "work", "reads": reads});
    let v = store::answer_in(s, store, &["read"], &body, (0, 10_000)).ok()?;
    let answers = v["answers"].as_array().filter(|a| a.len() == reads.len())?;
    let read_search = |e: &Value, kind: &str| -> Option<Vec<store::Found>> {
        if e["exit"].as_u64() != Some(0) || e["answer"]["status"] != "ok" {
            return None;
        }
        let r = e["answer"]["result"].as_object()?;
        if r.get("basis").and_then(|b| b["qualified"].as_bool()) != Some(true)
            || !r.get("continuation").is_some_and(Value::is_null)
        {
            return None;
        }
        r.get("objects")?
            .as_array()?
            .iter()
            .map(|o| {
                let oid = o["id"].as_object()?;
                let ot = oid.get("object_type").and_then(Value::as_str);
                let k = oid
                    .get("native_key")?
                    .as_str()
                    .filter(|_| ot == Some(kind))?;
                Some((
                    k.to_owned(),
                    store::values(o["head"]["fields"].as_object()?),
                ))
            })
            .collect()
    };
    Some((
        read_search(&answers[0], "criterion")?,
        read_search(&answers[1], "request")?,
        read_search(&answers[2], "request")?,
        read_search(&answers[3], "finding")?,
    ))
}
/// `no_criterion` when the first use is all that stands on the intent `key` (R32). An intent with no
/// criterion that is not waived, and one that is not `draft` or `assumed`, is the store's to answer.
fn more_than_first_use(s: &mut impl System, store: Option<&str>, key: &str) -> Result<(), Failure> {
    let mine = vec![json!({"eq": ["intent", id("intent", key)]})];
    let criteria = at(store::search(s, store, "criterion", mine), "criteria")?;
    let living = criteria.iter().filter(|(_, c)| c["state"] != "waived");
    let (first, other): (Vec<_>, Vec<_>) = living.partition(|(_, c)| about_first_use(c));
    if first.is_empty() || !other.is_empty() {
        return Ok(());
    }
    let intent = at(store::get(s, store, "intent", key), "intent")?;
    let unconfirmed = |i: &Value| matches!(i["status"].as_str(), Some("draft" | "assumed"));
    if !intent.as_ref().is_some_and(unconfirmed) {
        return Ok(());
    }
    Err(fail(
        "no_criterion",
        "intent",
        json!({"message": FIRST_USE_ALONE, "hint": FIRST_USE_HINT}),
    ))
}
/// The `answers` of `answer`: 1 to 25 objects of exactly `question` (a position from 1) and `answer`
/// (1 to 600 bytes), no position twice; the pairs of position and answer, from the request alone.
fn answers(r: &Value) -> Result<Vec<(usize, String)>, Failure> {
    let list = r["answers"]
        .as_array()
        .filter(|l| (1..=MAX_QUESTIONS).contains(&l.len()));
    let list = list.ok_or_else(|| bad("answers"))?;
    let mut all: Vec<(usize, String)> = vec![];
    for (i, a) in list.iter().enumerate() {
        let at = format!("answers.{i}.");
        only(a, "question answer", &at)?;
        let position = a["question"].as_u64().filter(|n| *n >= 1);
        let position = position.ok_or_else(|| bad(&format!("{at}question")))?;
        let text = sized(&a["answer"], &format!("{at}answer"), 600)?;
        let position = usize::try_from(position).map_err(|_| bad("answers"))?;
        if all.iter().any(|(n, _)| *n == position) {
            return Err(fail(
                "invalid_input",
                "answers",
                json!({"question": position}),
            ));
        }
        all.push((position, text.to_owned()));
    }
    Ok(all)
}
/// The stored list of questions of intent `key` with only the named answers replaced; a position the
/// list does not have is refused `invalid_input` (field `answers`).
fn answered(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    given: &[(usize, String)],
) -> Result<Value, Failure> {
    let read = at(store::get(s, store, "intent", key), "intent")?;
    let intent = read.ok_or_else(|| error("unknown_intent", "intent"))?;
    let mut list = intent["questions"].as_array().cloned().unwrap_or_default();
    for (position, text) in given {
        let q = list.get_mut(position - 1);
        let q = q.ok_or_else(|| fail("invalid_input", "answers", json!({"question": position})))?;
        q["answer"] = json!(text);
    }
    let whole = |q: &Value| {
        let g = |k: &str| q[k].as_str().unwrap_or_default();
        json!({"question": g("question"), "default": g("default"), "answer": g("answer")})
    };
    Ok(list.iter().map(whole).collect())
}
/// The action of a writing `op`, from the request alone: nothing is read or applied here.
fn plan<S: System>(op: &str, r: &Value) -> Result<Plan<S>, Failure> {
    let on = |k: &str| json!({"intent": id("intent", k)});
    let reason = |max| need(r, "reason", max);
    let k = || key(r, "intent");
    Ok(match op {
        "draft" | "amend" => {
            let k = if op == "draft" { new_key(r)? } else { k()? };
            let mut p = Map::from_iter([("intent".to_owned(), id("intent", k))]);
            if op == "amend" {
                let has_substance = [
                    "outcome",
                    "first_user",
                    "why",
                    "not_included",
                    "constraints",
                    "questions",
                ]
                .iter()
                .any(|f| r.get(*f).is_some());
                let has_meta_only = ["directory", "entry_mode", "notes", "design", "priority"]
                    .iter()
                    .any(|f| r.get(*f).is_some());
                if !has_substance && has_meta_only {
                    if let Some(d) = text(r.get("directory"), "directory", 300, false)? {
                        p.insert("directory".into(), json!(d));
                    }
                    if let Some(m) = entry_mode(r, false)? {
                        p.insert("entry_mode".into(), json!(m));
                    }
                    if let Some(n) = text(r.get("notes"), "notes", 4000, false)? {
                        p.insert("notes".into(), json!(n));
                    }
                    if r.get("design").is_some() {
                        p.insert("design".into(), json!(design(r)?));
                    }
                    if let Some(v) = r.get("priority") {
                        let pr = v.as_i64().ok_or_else(|| bad("priority"))?;
                        p.insert("priority".into(), json!(pr));
                    }
                    return Ok(Plan::on(
                        Act::Plain(store::amend_intent_metadata),
                        "amend_intent_metadata",
                        "amend",
                        p.into(),
                        k,
                    ));
                }
                if r.get("notes").is_some() {
                    return Err(bad("notes"));
                }
                if r.get("design").is_some() {
                    return Err(bad("design"));
                }
                if r.get("priority").is_some() {
                    return Err(bad("priority"));
                }
            }
            substance(r, &mut p, op == "draft")?;
            if op == "amend" {
                return Ok(Plan::on(
                    Act::Plain(store::amend_intent),
                    "amend_intent",
                    "amend",
                    p.into(),
                    k,
                ));
            }
            p.insert("origin".into(), id("request", key(r, "origin")?));
            Plan::on(
                Act::Plain(store::draft_intent),
                "draft_intent",
                "draft",
                p.into(),
                k,
            )
        }
        "clarify" => {
            let k = k()?;
            let mut p = Map::from_iter([("intent".to_owned(), id("intent", k))]);
            let Some(q) = r.get("questions") else {
                return Err(bad("questions"));
            };
            let (qs, rounds) = questions(q)?;
            p.insert("questions".into(), qs);
            if let Some(rounds) = rounds {
                p.insert("clarify_rounds".into(), rounds);
            }
            if let Some(v) = r.get("append")
                && !v.is_boolean()
            {
                return Err(bad("append"));
            }
            Plan::on(
                Act::Plain(store::clarify_intent),
                "clarify_intent",
                "clarify",
                p.into(),
                k,
            )
        }
        "answer" => {
            // The whole list of questions is filled in `write`, once the intent is read.
            let mut p = on(k()?);
            p["by"] = id("request", key(r, "by")?);
            Plan::on(
                Act::Plain(store::answer_questions),
                "answer_questions",
                "answer",
                p,
                k()?,
            )
        }
        "note" => {
            let mut p = on(k()?);
            p["notes"] = json!(need(r, "notes", 4000)?);
            Plan::on(
                Act::Plain(store::note_intent),
                "note_intent",
                "note",
                p,
                k()?,
            )
        }
        "design" => {
            let mut p = on(k()?);
            p["design"] = json!(design(r)?);
            Plan::on(
                Act::Plain(store::name_design),
                "name_design",
                "design",
                p,
                k()?,
            )
        }
        "lead" => {
            let mut p = on(k()?);
            p["session"] = json!(shaped(r, "lead_session", 64, "._:-")?);
            p["by"] = id("request", key(r, "by")?);
            Plan::on(Act::Plain(store::name_lead), "name_lead", "lead", p, k()?)
        }
        "assume" | "close" | "retire" => {
            let mut p = on(k()?);
            p["reason"] = json!(reason(600)?);
            let (act, action_name, suffix) = match op {
                "assume" => (
                    Act::Role(store::assume_intent as Role<S>),
                    "assume_intent",
                    "assume",
                ),
                "close" => (
                    Act::Plain(store::close_intent as Plain<S>),
                    "close_intent",
                    "close",
                ),
                _ => (
                    Act::Plain(store::retire_intent as Plain<S>),
                    "retire_intent",
                    "retire",
                ),
            };
            Plan::on(act, action_name, suffix, p, k()?)
        }
        "confirm" => {
            let mut p = on(k()?);
            let (act, action_name) = match (r.get("by"), r.get("delegation"), r.get("reason")) {
                (Some(_), None, None) => {
                    p["by"] = id("request", key(r, "by")?);
                    (
                        Act::Plain(store::confirm_intent as Plain<S>),
                        "confirm_intent",
                    )
                }
                (Some(_), None, Some(_)) => return Err(bad("reason")),
                (None, Some(_), _) => {
                    p["delegation"] = id("request", key(r, "delegation")?);
                    p["reason"] = json!(reason(600)?);
                    (
                        Act::Role(store::confirm_intent_delegated as Role<S>),
                        "confirm_intent_delegated",
                    )
                }
                (Some(_), Some(_), _) => return Err(bad("delegation")),
                (None, None, _) => return Err(bad("by")),
            };
            Plan::on(act, action_name, "confirm", p, k()?)
        }
        "criterion" => {
            let (act, action_name, suffix, p, key): (Plain<S>, _, _, _, _) = match r["do"].as_str()
            {
                Some("add") => (
                    store::add_criterion,
                    "add_criterion",
                    "criterion",
                    criterion(r, "", k()?)?,
                    None,
                ),
                Some("check") => {
                    let state = r["state"].as_str().filter(|s| ["pass", "fail"].contains(s));
                    let p = json!({"criterion": id("criterion", key(r, "criterion")?),
                        "state": state.ok_or_else(|| bad("state"))?, "evidence": need(r, "evidence", 1000)?});
                    (
                        store::check_criterion,
                        "check_criterion",
                        "check",
                        p,
                        Some(key(r, "criterion")?),
                    )
                }
                _ => {
                    let p = json!({"criterion": id("criterion", key(r, "criterion")?),
                        "by": id("request", key(r, "by")?), "reason": reason(1000)?});
                    (
                        store::waive_criterion,
                        "waive_criterion",
                        "waive",
                        p,
                        Some(key(r, "criterion")?),
                    )
                }
            };
            let (act, key) = (Act::Plain(act), key.map(str::to_owned));
            Plan {
                act,
                action_name,
                suffix,
                p,
                kind: "criterion",
                key,
            }
        }
        _ => {
            let k = key(r, "request")?;
            let p = json!({"request": id("request", k), "stopped_by": id("request", key(r, "stopped_by")?)});
            let (act, key) = (Act::Plain(store::end_delegation), Some(k.to_owned()));
            Plan {
                act,
                action_name: "end_delegation",
                suffix: "end",
                p,
                kind: "request",
                key,
            }
        }
    })
}
/// The members each writing `op` admits besides `op`, `request_id`, `agent` and `session`.
fn members(op: &str, r: &Value) -> Result<&'static str, Failure> {
    Ok(match op {
        "draft" => {
            "intent outcome first_user origin why not_included constraints directory entry_mode questions criteria"
        }
        "amend" => {
            "intent outcome first_user why not_included constraints directory entry_mode notes design priority questions"
        }
        "clarify" => "intent questions append",
        "answer" => "intent by answers",
        "note" => "intent notes",
        "lead" => "intent lead_session by",
        "design" => "intent design",
        "assume" | "close" | "retire" => "intent reason",
        "confirm" => "intent by delegation reason",
        "criterion" => match r["do"].as_str() {
            Some("add") => "do intent statement check baseline",
            Some("check") => "do criterion state evidence",
            Some("waive") => "do criterion by reason",
            _ => return Err(bad("do")),
        },
        "end_delegation" => "request stopped_by",
        _ => return Err(bad("op")),
    })
}
/// The role `lead` for `session` on intent `key`: only when the intent, read once, names that session
/// as its Lead; the revision read is the apply's `expected`.
fn lead(
    s: &mut impl System,
    store: Option<&str>,
    session: &str,
    key: &str,
) -> Result<Lead, Failure> {
    let read = at(store::head(s, store, "intent", key), "intent")?;
    let (revision, intent) = read.ok_or_else(|| error("unknown_intent", "intent"))?;
    if intent["lead_session"].as_str() != Some(session) {
        return Err(fail(
            "not_the_lead",
            "session",
            intent["lead_session"].clone(),
        ));
    }
    Ok(Lead {
        intent: id("intent", key),
        revision,
    })
}
/// The engine gives the role of `ONT_ROLE` to a request that carries none.
fn lead_in_environment(s: &impl System) -> bool {
    s.environment()
        .iter()
        .any(|(k, v)| k == "ONT_ROLE" && v == "lead")
}
/// One apply of a plan with the request id `<request_id>-<name>`, then its object read back: its key,
/// the outcome and the fields read.
#[allow(
    clippy::too_many_arguments,
    reason = "one apply of a plan reads each of its parts as its own argument"
)]
fn step<S: System>(
    s: &mut S,
    store: Option<&str>,
    actor: &Actor,
    (rid, name): (&str, String),
    plan: &Plan<S>,
    lead: Option<&Lead>,
    done: &mut Done,
) -> Result<(String, String, Value), Failure> {
    let (id_, p) = (format!("{rid}-{name}"), plan.p.clone());
    let applied = match (&plan.act, lead) {
        (Act::Plain(f), _) => f(s, store, actor, id_, p),
        (Act::Role(f), Some(lead)) => f(s, store, actor, id_, p, lead),
        (Act::Role(_), None) => return Err(error("not_the_lead", "session")),
    };
    let applied = at(applied, &name).map_err(|mut f| {
        let req_key = match store::code(&f).as_str() {
            "origin_not_current" => plan.p["origin"]["native_key"].as_str(),
            "request_not_current" => plan.p["request"]["native_key"].as_str(),
            "not_a_delegation" => plan.p["delegation"]["native_key"]
                .as_str()
                .or_else(|| plan.p["request"]["native_key"].as_str()),
            "by_not_the_users_word" => plan.p["stopped_by"]["native_key"]
                .as_str()
                .or_else(|| plan.p["by"]["native_key"].as_str()),
            _ => None,
        };
        store::note_superseded_current(s, store, &mut f, req_key);
        f
    })?;
    let made = applied
        .made(plan.kind)
        .and_then(|i| i["native_key"].as_str());
    let key = plan.key.clone().or(made.map(str::to_owned));
    done.after = Some(name);
    let key = key.ok_or_else(|| error("store_answer_unreadable", plan.kind))?;
    let back = at(store::get(s, store, plan.kind, &key), plan.kind)?;
    let back = back.ok_or_else(|| error("store_answer_unreadable", plan.kind))?;
    Ok((key, applied.outcome, back))
}
/// Shared Lead/environment check used by both `write()` and `readiness()` (S1).
fn lead_check<S: System>(
    s: &mut S,
    store: Option<&str>,
    plan: &Plan<S>,
    actor: &Actor<'_>,
) -> Result<Option<Lead>, Failure> {
    match (&plan.act, &plan.key) {
        (Act::Role(_), Some(k)) => Ok(Some(lead(s, store, actor.session, k)?)),
        _ if lead_in_environment(s) => Err(error("role_in_environment", "ONT_ROLE")),
        _ => Ok(None),
    }
}
/// Resolve the actor identically for writing ops and read-only `op: readiness` (N1).
fn actor_of(r: &Value) -> Result<Actor<'_>, Failure> {
    Ok(Actor {
        agent: shaped(r, "agent", 64, "._:-")?,
        session: shaped(r, "session", 64, "._:-")?,
        role: "lead",
    })
}
/// A writing `op`: its plan, the role when it needs it, the apply, the read back and the answer.
fn write<S: System>(
    s: &mut S,
    store: Option<&str>,
    r: &Value,
    op: &str,
    done: &mut Done,
) -> Result<Value, Failure> {
    only(
        r,
        &format!("op request_id agent session {}", members(op, r)?),
        "",
    )?;
    done.intent = r["intent"].as_str().map(str::to_owned);
    let rid = shaped(r, "request_id", 44, "._-")?;
    let actor = actor_of(r)?;
    let mut plan: Plan<S> = plan(op, r)?;
    let added = match op {
        "draft" => {
            let k = plan.key.as_deref().unwrap_or_default();
            let mut all = criteria(r, k)?;
            all.extend(first_use(r, k, &all));
            all
        }
        _ => vec![],
    };
    let given = match op {
        "answer" => answers(r)?,
        _ => vec![],
    };
    let lead = lead_check(s, store, &plan, &actor)?;
    let mut design_warnings: Vec<Value> = vec![];
    let check_design_now = op == "design"
        || (op == "amend"
            && r.get("design")
                .and_then(Value::as_str)
                .is_some_and(|p| p.starts_with('/')));
    if check_design_now && objective(s, store, plan.key.as_deref().unwrap_or_default())? {
        design_warnings =
            design_checked_with_warnings(s, plan.p["design"].as_str().unwrap_or_default())?.1;
    }
    if op == "confirm" {
        more_than_first_use(s, store, plan.key.as_deref().unwrap_or_default())?;
    }
    if op == "close" {
        findings_settled(s, store, plan.key.as_deref().unwrap_or_default(), "close")?;
    }
    if op == "retire" {
        findings_settled(s, store, plan.key.as_deref().unwrap_or_default(), "retire")?;
    }
    if op == "answer" {
        plan.p["questions"] = answered(s, store, plan.key.as_deref().unwrap_or_default(), &given)?;
    }
    let mut pending_note: Option<String> = None;
    if op == "amend"
        && plan.action_name == "amend_intent_metadata"
        && let Some(new_notes) = plan
            .p
            .get("notes")
            .and_then(Value::as_str)
            .map(str::to_owned)
    {
        let k = plan.key.as_deref().unwrap_or_default();
        let stored = at(store::get(s, store, "intent", k), "intent")?;
        let open = stored
            .as_ref()
            .is_some_and(|i| !matches!(i["status"].as_str(), Some("met" | "retired")));
        if open {
            let stored_notes = stored.as_ref().and_then(|i| i["notes"].as_str());
            if let Some(obj) = plan.p.as_object_mut() {
                obj.remove("notes");
            }
            if stored_notes != Some(new_notes.as_str()) {
                pending_note = Some(new_notes);
            }
            let only_intent = plan.p.as_object().is_some_and(|m| m.len() == 1);
            if only_intent && pending_note.is_none() {
                let status = stored
                    .as_ref()
                    .map(|i| i["status"].clone())
                    .unwrap_or(Value::Null);
                let mut answer =
                    json!({"intent": k, "outcome": "already_applied", "status": status});
                if !design_warnings.is_empty() {
                    answer["warnings"] = Value::from(design_warnings);
                }
                return Ok(answer);
            }
        }
    }
    if op == "clarify" && r.get("append").and_then(Value::as_bool) == Some(true) {
        let k = plan.key.as_deref().unwrap_or_default();
        let read = at(store::get(s, store, "intent", k), "intent")?;
        let intent = read.ok_or_else(|| error("unknown_intent", "intent"))?;
        let mut existing = intent["questions"].as_array().cloned().unwrap_or_default();
        let offset = existing.len() as i64;
        let new_qs = plan.p["questions"].as_array().cloned().unwrap_or_default();
        if existing.len() + new_qs.len() > MAX_QUESTIONS {
            return Err(fail(
                "too_many_questions",
                "questions",
                json!(existing.len() + new_qs.len()),
            ));
        }
        existing.extend(new_qs);
        plan.p["questions"] = Value::from(existing);
        let mut rounds = intent["clarify_rounds"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if let Some(new_rounds) = plan.p.get("clarify_rounds").and_then(Value::as_array) {
            for item in new_rounds {
                let mut shifted = item.clone();
                if let Some(idx) = item["index"].as_i64() {
                    shifted["index"] = json!(idx + offset);
                }
                rounds.push(shifted);
            }
        }
        if !rounds.is_empty() {
            plan.p["clarify_rounds"] = Value::from(rounds);
        }
    }
    let name = plan.suffix.to_owned();
    let only_note = op == "amend"
        && plan.action_name == "amend_intent_metadata"
        && pending_note.is_some()
        && plan.p.as_object().is_some_and(|m| m.len() == 1);
    let applied = if only_note {
        let k = plan.key.as_deref().unwrap_or_default();
        let note_text = pending_note.take().unwrap_or_default();
        let note_plan = Plan::on(
            Act::Plain(store::note_intent),
            "note_intent",
            "note",
            json!({"intent": id("intent", k), "notes": note_text}),
            k,
        );
        step(
            s,
            store,
            &actor,
            (rid, "note".to_owned()),
            &note_plan,
            None,
            done,
        )
    } else {
        step(s, store, &actor, (rid, name), &plan, lead.as_ref(), done)
    };
    let (key, mut outcome, mut back) = match applied {
        Err(f)
            if op == "draft" && done.after.is_none() && store::code(&f) == "revision_conflict" =>
        {
            return Err(fail("intent_exists", "intent", f.detail));
        }
        other => other?,
    };
    if let Some(note_text) = pending_note {
        let note_plan = Plan::on(
            Act::Plain(store::note_intent),
            "note_intent",
            "note",
            json!({"intent": id("intent", &key), "notes": note_text}),
            &key,
        );
        let (_, note_outcome, note_back) = step(
            s,
            store,
            &actor,
            (rid, "note".to_owned()),
            &note_plan,
            None,
            done,
        )?;
        outcome = note_outcome;
        back = note_back;
    }
    if plan.kind == "criterion" {
        let intent = back["intent"]["native_key"].clone();
        return Ok(
            json!({"criterion": key, "intent": intent, "outcome": outcome, "state": back["state"]}),
        );
    }
    for (n, p) in added.into_iter().enumerate() {
        let (act, kind) = (Act::Plain(store::add_criterion), "criterion");
        let one = Plan::<S> {
            act,
            action_name: "add_criterion",
            suffix: "criterion",
            p,
            kind,
            key: None,
        };
        let name = format!("criterion-{}", n + 1);
        let (criterion, ..) = step(s, store, &actor, (rid, name), &one, None, done)?;
        done.criteria.push(criterion);
    }
    let mut answer = json!({plan.kind: key, "outcome": outcome, "status": back["status"]});
    if op == "draft" {
        answer["criteria"] = json!(done.criteria);
        if let Some(w) = missing_entry_mode_warning(r) {
            answer["warnings"] = json!([w]);
        }
    } else if op == "clarify" {
        let warnings = focus_warnings(&r["questions"]);
        if !warnings.is_empty() {
            answer["warnings"] = Value::from(warnings);
        }
    } else if !design_warnings.is_empty() {
        answer["warnings"] = Value::from(design_warnings);
    }
    Ok(answer)
}
/// Whether a failure is an R6 intent/policy/design/store refusal surfaced as a `readiness` blocker
/// (exit 0) rather than an infrastructure failure (exit 2).
fn is_readiness_blocker(f: &Failure) -> bool {
    matches!(
        f.code,
        store::REFUSED
            | "unknown_intent"
            | "not_the_lead"
            | "role_in_environment"
            | "design_unreadable"
            | "design_ontology_missing"
            | "design_ontology_malformed"
            | "no_criterion"
            | "findings_left"
    )
}
fn ap_blocker(f: Failure) -> Value {
    let field = if f.field.is_empty() {
        Value::Null
    } else {
        json!(f.field)
    };
    json!({
        "code": store::code(&f),
        "source": "ap",
        "field": field,
        "detail": f.detail,
    })
}
fn push_store_validate_blockers(v: &Value, blockers: &mut Vec<Value>) -> Result<(), Failure> {
    if v["result"]["valid"] == true {
        return Ok(());
    }
    let Some(criteria) = v["result"]["criteria"].as_array() else {
        return Err(error("store_answer_unreadable", "validate"));
    };
    let failed: Vec<&Value> = criteria.iter().filter(|c| c["passed"] == false).collect();
    if failed.is_empty() {
        return Err(error("store_answer_unreadable", "validate"));
    }
    let codes: Vec<&str> = failed.iter().filter_map(|c| c["code"].as_str()).collect();
    for c in failed {
        let code = c["code"]
            .as_str()
            .ok_or_else(|| error("store_answer_unreadable", "validate"))?;
        blockers.push(json!({
            "code": code,
            "source": "store",
            "field": Value::Null,
            "detail": {
                "code": "submission_criteria",
                "failed": codes,
                "message": c["message"],
            },
        }));
    }
    Ok(())
}
fn push_store_refusal_blockers(f: Failure, blockers: &mut Vec<Value>) {
    if f.detail["code"] == "submission_criteria"
        && let Some(failed) = f.detail["failed"].as_array()
        && !failed.is_empty()
    {
        for item in failed {
            if let Some(code) = item.as_str() {
                blockers.push(json!({
                    "code": code,
                    "source": "store",
                    "field": Value::Null,
                    "detail": f.detail,
                }));
            }
        }
        return;
    }
    blockers.push(json!({
        "code": store::code(&f),
        "source": "store",
        "field": Value::Null,
        "detail": f.detail,
    }));
}
fn readiness_advisories(
    s: &mut impl System,
    store: Option<&str>,
    k: &str,
    target_op: &str,
    prefetched: Option<(Vec<store::Found>, Vec<store::Found>, Vec<store::Found>)>,
    fallback_no_read: bool,
    extra: Vec<Value>,
) -> Result<Vec<Value>, Failure> {
    let mut advisories = extra;
    let intent = match store::get(s, store, "intent", k) {
        Ok(Some(v)) => v,
        Ok(None) => return Ok(advisories),
        Err(f) if is_readiness_blocker(&f) => return Ok(advisories),
        Err(f) => return Err(f),
    };
    let entry_mode_val = intent["entry_mode"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if entry_mode_val.is_none() {
        advisories.push(json!({
            "code": "missing_entry_mode",
            "detail": {"allowed": ENTRY_MODES},
        }));
    }
    let question_count = intent["questions"].as_array().map_or(0, Vec::len);
    let rounds = intent["clarify_rounds"].as_array();
    let mut covered: Vec<&str> = vec![];
    let mut covered_indices: Vec<usize> = vec![];
    let mut missing_or_bad_focus = false;
    match rounds.filter(|l| !l.is_empty()) {
        None => {
            if question_count > 0 {
                missing_or_bad_focus = true;
            }
        }
        Some(list) => {
            for item in list {
                let focus = item["focus"].as_str().map(str::trim).unwrap_or("");
                if focus.is_empty() || !CANONICAL_FOCUS.contains(&focus) {
                    missing_or_bad_focus = true;
                } else {
                    if !covered.contains(&focus) {
                        covered.push(focus);
                    }
                    if let Some(idx) = item["index"].as_u64() {
                        let idx = idx as usize;
                        if !covered_indices.contains(&idx) {
                            covered_indices.push(idx);
                        }
                    }
                }
            }
            // Catch questions that lack a corresponding canonical clarify_rounds entry (S3).
            if (1..=question_count).any(|i| !covered_indices.contains(&i)) {
                missing_or_bad_focus = true;
            }
        }
    }
    if missing_or_bad_focus {
        advisories.push(json!({
            "code": "missing_canonical_focus",
            "detail": {"allowed": CANONICAL_FOCUS},
        }));
    }
    // Suppress uncovered_focus_axes when entry_mode is design_first (N5).
    if entry_mode_val != Some("design_first") {
        let missing: Vec<&str> = SUBSTANTIVE_FOCUS
            .iter()
            .copied()
            .filter(|axis| !covered.contains(axis))
            .collect();
        if !missing.is_empty() {
            advisories.push(json!({
                "code": "uncovered_focus_axes",
                "detail": {"missing": missing},
            }));
        }
    }
    if target_op == "close" {
        let shown = if let Some((criteria, requests, routed)) = prefetched {
            Some(store::assemble_intent_shown(
                k, intent, criteria, requests, routed,
            ))
        } else if fallback_no_read {
            match store::intent_shown_single(s, store, k, intent) {
                Ok(v) => Some(v),
                Err(f) if is_readiness_blocker(&f) => None,
                Err(f) => return Err(f),
            }
        } else {
            match store::intent_shown(s, store, k, intent) {
                Ok(v) => Some(v),
                Err(f) if is_readiness_blocker(&f) => None,
                Err(f) => return Err(f),
            }
        };
        if let Some(shown) = shown {
            let mut pass = 0u64;
            let mut waived = 0u64;
            for c in shown["criteria"].as_array().into_iter().flatten() {
                match c["state"].as_str() {
                    Some("pass") => pass += 1,
                    Some("waived") => waived += 1,
                    _ => {}
                }
            }
            let total = pass + waived;
            if total > 0 && waived * 100 > total * 30 {
                advisories.push(json!({
                    "code": "high_waiver_share",
                    "detail": {
                        "waived": waived,
                        "pass": pass,
                        "ratio": (waived as f64) / (total as f64),
                    },
                }));
            }
        }
    }
    Ok(advisories)
}
/// Read-only pre-flight readiness check (R27): shares `actor_of`, `plan`, `ap` pre-checks, and
/// `store::validate` (`ont action validate --client ap`). Never writes to the store.
fn readiness<S: System>(
    s: &mut S,
    store: Option<&str>,
    r: &Value,
    done: &mut Done,
) -> Result<Value, Failure> {
    done.intent = r["intent"].as_str().map(str::to_owned);
    if r.get("request_id").is_some() {
        return Err(fail(
            "invalid_input",
            "request_id",
            json!("readiness synthesizes its own request_id"),
        ));
    }
    let target_op = r["for"]
        .as_str()
        .filter(|t| READINESS_OPS.contains(t))
        .ok_or_else(|| bad("for"))?;
    only(
        r,
        &format!("op for agent session {}", members(target_op, r)?),
        "",
    )?;
    let actor = actor_of(r)?;
    let plan: Plan<S> = plan(target_op, r)?;
    let k = plan.key.as_deref().unwrap_or_default();
    let seed = format!("{target_op}:{k}:{}:{}", actor.agent, actor.session);
    // Fixed-length synthetic request_id (34 bytes <= 64-byte engine limit, N2).
    let rid = format!("readiness-{}", &crate::host::digest(seed.as_bytes())[..24]);
    let mut blockers: Vec<Value> = vec![];
    let mut stopped = false;
    let lead_opt = match lead_check(s, store, &plan, &actor) {
        Ok(l) => l,
        Err(f) if is_readiness_blocker(&f) => {
            blockers.push(ap_blocker(f));
            stopped = true;
            None
        }
        Err(f) => return Err(f),
    };
    let mut extra_advisories: Vec<Value> = vec![];
    let mut prefetched_close: Option<(Vec<store::Found>, Vec<store::Found>, Vec<store::Found>)> =
        None;
    let mut fallback_no_read = false;
    if !stopped && target_op == "design" {
        match objective(s, store, k) {
            Ok(true) => {
                match design_checked_with_warnings(s, plan.p["design"].as_str().unwrap_or_default())
                {
                    Ok((_, ws)) => extra_advisories.extend(ws),
                    Err(f) if is_readiness_blocker(&f) => blockers.push(ap_blocker(f)),
                    Err(f) => return Err(f),
                }
            }
            Ok(false) => {}
            Err(f) if is_readiness_blocker(&f) => {
                blockers.push(ap_blocker(f));
                stopped = true;
            }
            Err(f) => return Err(f),
        }
    }
    if !stopped && target_op == "confirm" {
        match more_than_first_use(s, store, k) {
            Ok(()) => {}
            Err(f) if is_readiness_blocker(&f) => blockers.push(ap_blocker(f)),
            Err(f) => return Err(f),
        }
    }
    if !stopped && target_op == "close" {
        let finding_check =
            if let Some((criteria, requests, routed, findings)) = read_close_parts(s, store, k) {
                prefetched_close = Some((criteria, requests, routed));
                findings_settled_rows(s, store, k, "close", findings)
            } else {
                fallback_no_read = true;
                findings_settled(s, store, k, "close")
            };
        match finding_check {
            Ok(()) => {}
            Err(f) if is_readiness_blocker(&f) => blockers.push(ap_blocker(f)),
            Err(f) => return Err(f),
        }
    }
    if !stopped {
        let mut body = store::body(&actor, plan.action_name, rid, plan.p.clone());
        if let Some(l) = &lead_opt {
            body["expected"] = json!([{"id": l.intent, "revision": l.revision}]);
        }
        match store::validate(s, store, &body) {
            Ok(v) => push_store_validate_blockers(&v, &mut blockers)?,
            Err(f) if f.code == store::REFUSED => push_store_refusal_blockers(f, &mut blockers),
            Err(f) => return Err(f),
        }
    }
    let advisories = readiness_advisories(
        s,
        store,
        k,
        target_op,
        prefetched_close,
        fallback_no_read,
        extra_advisories,
    )?;
    Ok(json!({
        "intent": k,
        "for": target_op,
        "ready": blockers.is_empty(),
        "blockers": blockers,
        "advisories": advisories,
    }))
}
fn order_criteria(v: &mut Value, logged: &[String]) {
    let place = |c: &Value| logged.iter().position(|k| c["criterion"] == *k);
    if let Some(list) = v["criteria"].as_array_mut() {
        // Stable: a criterion the log does not hold keeps its place, ahead of the logged ones.
        list.sort_by_key(place);
    }
}
/// `show`: the intent as the store holds it, with its criteria and the requests routed to it.
fn show(s: &mut impl System, store: Option<&str>, r: &Value) -> Result<Value, Failure> {
    only(r, "op intent", "")?;
    let key = key(r, "intent")?;
    if let Some(parts) = store::read_intent_parts(s, store, key, true)
        && let Some(intent) = parts.intent
    {
        let mut v =
            store::assemble_intent_shown(key, intent, parts.criteria, parts.requests, parts.routed);
        order_criteria(&mut v, &parts.logged);
        return Ok(v);
    }
    let intent = at(store::get(s, store, "intent", key), "intent")?;
    let v = intent.ok_or_else(|| error("unknown_intent", "intent"))?;
    let mut v = store::intent_shown_single(s, store, key, v)?;
    let needed: std::collections::HashSet<String> = v["criteria"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["criterion"].as_str().map(str::to_owned))
        .collect();
    // 0 or 1 criteria has only one order, so R18 needs no `ont log` scan.
    if needed.len() <= 1 {
        return Ok(v);
    }
    // `added_at` is equal to the second for the criteria of one `draft` and their keys are hashes,
    // and R18 places any criterion absent from the log ahead of logged ones: read `ont log` with
    // early exit as soon as every criterion key of this intent has been found.
    let logged = at(
        store::criteria_logged_subset(s, store, key, &needed),
        "criteria",
    )?;
    order_criteria(&mut v, &logged);
    Ok(v)
}
/// The lines of `show --text`.
pub fn text_of(v: &Value) -> String {
    let g = |k: &str| v[k].as_str().unwrap_or_default();
    let mut out = format!("{} {}", g("intent"), g("status"));
    if v["confirmed"] == "by delegation" {
        out.push_str(" (confirmed by delegation)");
    } else if v["status"] == "assumed" {
        out.push_str(&format!(" (assumed: {})", g("assumed_reason")));
    }
    out.push_str(&format!(
        "\noutcome: {}\nfirst user: {}\n",
        g("outcome"),
        g("first_user")
    ));
    if v["entry_mode"].is_string() {
        out.push_str(&format!("entry mode: {}\n", g("entry_mode")));
    }
    if v["not_included"].is_string() {
        out.push_str(&format!("not included: {}\n", g("not_included")));
    }
    for q in v["questions"].as_array().into_iter().flatten() {
        let q = |k: &str| q[k].as_str().unwrap_or_default().to_owned();
        out.push_str(&format!(
            "question: {} (default: {}; answer: {})\n",
            q("question"),
            q("default"),
            q("answer")
        ));
    }
    for c in v["criteria"].as_array().into_iter().flatten() {
        let c = |k: &str| c[k].as_str().unwrap_or_default().to_owned();
        out.push_str(&format!(
            "[{}] {} — {}\n",
            c("state"),
            c("statement"),
            c("check")
        ));
    }
    if v["notes"].is_string() {
        out.push_str(&format!("notes: {}\n", g("notes")));
    }
    if v["design"].is_string() {
        out.push_str(&format!("design: {}\n", g("design")));
    }
    if v["plan_design"].is_string() {
        out.push_str(&format!("plan design: {}\n", g("plan_design")));
    }
    out
}
/// Extract leading `[r<digits>/<id>]` tag from a question string (R34).
fn question_tag(q: &str) -> Option<&str> {
    let rest = q.strip_prefix("[r")?;
    let slash = rest.find('/')?;
    if slash == 0 || !rest[..slash].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let after = &rest[slash + 1..];
    let close = after.find(']')?;
    if close == 0 {
        return None;
    }
    Some(&q[..2 + slash + 1 + close + 1])
}
/// Validate `criteria` for `op: sync` (0 to 50 items, R34).
fn sync_criteria(r: &Value, key: &str) -> Result<Vec<Value>, Failure> {
    let Some(list) = r.get("criteria") else {
        return Ok(vec![]);
    };
    let list = list
        .as_array()
        .filter(|l| l.len() <= MAX_SYNC_CRITERIA)
        .ok_or_else(|| bad("criteria"))?;
    list.iter()
        .enumerate()
        .map(|(i, c)| {
            let at = format!("criteria.{i}.");
            only(c, "statement check baseline", &at)?;
            criterion(c, &at, key)
        })
        .collect()
}
fn norm_question(q: &Value) -> Value {
    let g = |k: &str| q[k].as_str().unwrap_or_default();
    json!({"question": g("question"), "default": g("default"), "answer": g("answer")})
}
/// Cohesive multi-round idempotent synchronizer for an intent and its criteria (R34).
fn sync<S: System>(
    s: &mut S,
    store: Option<&str>,
    r: &Value,
    done: &mut Done,
) -> Result<Value, Failure> {
    only(
        r,
        "op request_id agent session intent round origin outcome first_user why not_included constraints directory entry_mode notes design priority questions criteria by answers allow_unconfirm diagnostics",
        "",
    )?;
    if let Some(d) = r.get("diagnostics")
        && !d.is_object()
        && !d.is_null()
    {
        return Err(bad("diagnostics"));
    }
    if lead_in_environment(s) {
        return Err(error("role_in_environment", "ONT_ROLE"));
    }
    let rid = shaped(r, "request_id", 44, "._-")?;
    let actor = actor_of(r)?;
    let intent_key = new_key(r)?;
    done.intent = Some(intent_key.to_owned());
    if let Some(v) = r.get("round") {
        let _ = v.as_u64().filter(|n| *n >= 1).ok_or_else(|| bad("round"))?;
    }
    let allow_unconfirm = match r.get("allow_unconfirm") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(bad("allow_unconfirm")),
    };
    let origin_key = match r.get("origin") {
        None => None,
        Some(_) => Some(key(r, "origin")?),
    };
    let mut subst_in: Map<String, Value> = Map::new();
    for (k, max) in [
        ("outcome", 1200),
        ("first_user", 600),
        ("why", 800),
        ("not_included", 800),
        ("constraints", 800),
    ] {
        if let Some(t) = text(r.get(k), k, max, false)? {
            subst_in.insert(k.into(), json!(t));
        }
    }
    let dir_in = text(r.get("directory"), "directory", 300, false)?.map(str::to_owned);
    let em_in = entry_mode(r, true)?.map(str::to_owned);
    let notes_in = text(r.get("notes"), "notes", 4000, false)?.map(str::to_owned);
    let design_in = match r.get("design") {
        None => None,
        Some(_) => Some(design(r)?.to_owned()),
    };
    let priority_in = match r.get("priority") {
        None => None,
        Some(v) => Some(v.as_i64().ok_or_else(|| bad("priority"))?),
    };
    let in_qs_opt = match r.get("questions") {
        None => None,
        Some(q) => Some(questions(q)?),
    };
    let in_criteria = sync_criteria(r, intent_key)?;
    let (by_key, in_answers) = match (r.get("by"), r.get("answers")) {
        (None, None) => (None, vec![]),
        (Some(_), None) => return Err(bad("answers")),
        (None, Some(_)) => return Err(bad("by")),
        (Some(_), Some(_)) => (Some(key(r, "by")?), answers(r)?),
    };

    // Read current state once (`read_intent_parts` with fallback to `store::get` + `store::search`).
    let (stored_intent, existing_criteria) =
        match store::read_intent_parts(s, store, intent_key, true) {
            Some(parts) => (parts.intent, parts.criteria),
            None => {
                let intent = at(store::get(s, store, "intent", intent_key), "intent")?;
                let crit = if intent.is_some() {
                    let mine = vec![json!({"eq": ["intent", id("intent", intent_key)]})];
                    at(store::search(s, store, "criterion", mine), "criteria")?
                } else {
                    vec![]
                };
                (intent, crit)
            }
        };
    let existed = stored_intent.is_some();
    if let Some(ref si) = stored_intent {
        if matches!(si["status"].as_str(), Some("met" | "retired")) {
            return Err(error("intent_closed", "intent"));
        }
    } else {
        if origin_key.is_none() {
            return Err(bad("origin"));
        }
        if !subst_in.contains_key("outcome") {
            return Err(bad("outcome"));
        }
        if !subst_in.contains_key("first_user") {
            return Err(bad("first_user"));
        }
    }

    // Check whether non-question substance differs on an existing intent (HIGH-03B).
    let mut amend_diff: Map<String, Value> = Map::new();
    if let Some(ref si) = stored_intent {
        for (k, v) in &subst_in {
            if si.get(k).and_then(Value::as_str) != v.as_str() {
                amend_diff.insert(k.clone(), v.clone());
            }
        }
        if !amend_diff.is_empty() && si["status"] == "confirmed" && !allow_unconfirm {
            return Err(fail(
                "intent_already_confirmed",
                "intent",
                json!({"status": "confirmed"}),
            ));
        }
    }

    // Pre-compute multi-round question merge, 25-cap archiving, and answer slot mapping (BLK-02).
    let mut warnings: Vec<Value> = vec![];
    let stored_qs: Vec<Value> = stored_intent
        .as_ref()
        .and_then(|i| i["questions"].as_array())
        .map(|arr| arr.iter().map(norm_question).collect())
        .unwrap_or_default();
    let stored_rounds: Vec<Value> = stored_intent
        .as_ref()
        .and_then(|i| i["clarify_rounds"].as_array())
        .cloned()
        .unwrap_or_default();
    let mut merged_qs: Vec<Value> = if existed {
        stored_qs.clone()
    } else {
        in_qs_opt
            .as_ref()
            .and_then(|(qs, _)| qs.as_array())
            .map(|arr| arr.iter().map(norm_question).collect())
            .unwrap_or_default()
    };
    let mut merged_rounds: Vec<Value> = if existed {
        stored_rounds.clone()
    } else {
        in_qs_opt
            .as_ref()
            .and_then(|(_, cr)| cr.as_ref())
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut pos_map: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    if existed
        && let Some((in_qs_val, in_cr_opt)) = &in_qs_opt
        && let Some(in_list) = in_qs_val.as_array()
    {
        let in_rounds_map: std::collections::HashMap<usize, &Value> = in_cr_opt
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| item["index"].as_u64().map(|idx| (idx as usize, item)))
            .collect();
        for (i, raw_q) in in_list.iter().enumerate() {
            let round_pos = i + 1;
            let in_q = norm_question(raw_q);
            let in_text = in_q["question"].as_str().unwrap_or_default();
            let found_idx = if let Some(tag) = question_tag(in_text) {
                merged_qs.iter().position(|eq| {
                    question_tag(eq["question"].as_str().unwrap_or_default()) == Some(tag)
                })
            } else {
                merged_qs.iter().position(|eq| {
                    eq["question"].as_str().unwrap_or_default().trim() == in_text.trim()
                })
            };
            let m_idx = if let Some(idx) = found_idx {
                merged_qs[idx]["default"] = in_q["default"].clone();
                let cur_ans = merged_qs[idx]["answer"].as_str().unwrap_or_default();
                if cur_ans.is_empty() || cur_ans == "[default_taken]" {
                    merged_qs[idx]["answer"] = in_q["answer"].clone();
                }
                if let Some(meta) = in_rounds_map.get(&round_pos) {
                    let mut entry = (*meta).clone();
                    entry["index"] = json!((idx + 1) as i64);
                    if let Some(rpos) = merged_rounds
                        .iter()
                        .position(|m| m["index"].as_u64() == Some((idx + 1) as u64))
                    {
                        merged_rounds[rpos] = entry;
                    } else {
                        merged_rounds.push(entry);
                    }
                }
                idx
            } else {
                let idx = merged_qs.len();
                merged_qs.push(in_q);
                if let Some(meta) = in_rounds_map.get(&round_pos) {
                    let mut entry = (*meta).clone();
                    entry["index"] = json!((idx + 1) as i64);
                    merged_rounds.push(entry);
                }
                idx
            };
            pos_map.insert(round_pos, m_idx);
        }
        // Archive oldest `[default_taken]` entries not targeted by incoming answers when > 25.
        if merged_qs.len() > MAX_QUESTIONS {
            let protected: std::collections::HashSet<usize> = in_answers
                .iter()
                .filter_map(|(rp, _)| pos_map.get(rp).copied())
                .collect();
            let candidates: Vec<usize> = merged_qs
                .iter()
                .enumerate()
                .filter(|(idx, q)| {
                    q["answer"].as_str() == Some("[default_taken]") && !protected.contains(idx)
                })
                .map(|(idx, _)| idx)
                .collect();
            let need_drop = merged_qs.len() - MAX_QUESTIONS;
            if candidates.len() < need_drop {
                return Err(fail(
                    "too_many_questions",
                    "questions",
                    json!(merged_qs.len() - candidates.len()),
                ));
            }
            let drop_set: std::collections::HashSet<usize> =
                candidates.into_iter().take(need_drop).collect();
            let mut remap: Vec<Option<usize>> = vec![None; merged_qs.len()];
            let mut next_qs = Vec::with_capacity(MAX_QUESTIONS);
            for (old_idx, q) in merged_qs.into_iter().enumerate() {
                if !drop_set.contains(&old_idx) {
                    remap[old_idx] = Some(next_qs.len());
                    next_qs.push(q);
                }
            }
            merged_qs = next_qs;
            merged_rounds = merged_rounds
                .into_iter()
                .filter_map(|mut m| {
                    let old_idx = usize::try_from(m["index"].as_u64()?.checked_sub(1)?).ok()?;
                    let new_idx = (*remap.get(old_idx)?)?;
                    m["index"] = json!((new_idx + 1) as i64);
                    Some(m)
                })
                .collect();
            pos_map.retain(|_, idx| {
                if let Some(Some(new_idx)) = remap.get(*idx).copied() {
                    *idx = new_idx;
                    true
                } else {
                    false
                }
            });
            warnings.push(json!({
                "code": "questions_archived_at_cap",
                "kept": MAX_QUESTIONS,
                "archived_defaults": need_drop,
            }));
        }
    }

    // Resolve answer targets before any store mutation.
    let mut resolved_answers: Vec<(usize, String)> = Vec::with_capacity(in_answers.len());
    let mut seen_target: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for (round_pos, ans_text) in &in_answers {
        let final_idx = if existed && in_qs_opt.is_some() {
            *pos_map
                .get(round_pos)
                .ok_or_else(|| fail("invalid_input", "answers", json!({"question": round_pos})))?
        } else {
            round_pos - 1
        };
        if final_idx >= merged_qs.len() || !seen_target.insert(final_idx) {
            return Err(fail(
                "invalid_input",
                "answers",
                json!({"question": round_pos}),
            ));
        }
        resolved_answers.push((final_idx + 1, ans_text.clone()));
    }

    // Pre-check host-path `design` before any store apply when absent or `objective` (BLK-05, R25).
    if let Some(ref design_path) = design_in
        && design_path.starts_with('/')
    {
        let needs_check = !existed || objective(s, store, intent_key)?;
        if needs_check {
            let (_, dw) = design_checked_with_warnings(s, design_path)?;
            warnings.extend(dw);
        }
    }

    let mut last_outcome = "already_applied".to_owned();
    let mut added_keys: Vec<String> = vec![];

    // Step 1: Substance (`draft_intent` if absent, `amend_intent` only when substance differs).
    let mut drafted_dir: Option<&str> = None;
    let mut drafted_em: Option<&str> = None;
    if !existed {
        let mut draft_p = Map::from_iter([
            ("intent".to_owned(), id("intent", intent_key)),
            (
                "origin".to_owned(),
                id("request", origin_key.unwrap_or_default()),
            ),
        ]);
        for (k, v) in &subst_in {
            draft_p.insert(k.clone(), v.clone());
        }
        if let Some(ref d) = dir_in {
            draft_p.insert("directory".into(), json!(d));
            drafted_dir = Some(d.as_str());
        }
        if let Some(ref m) = em_in {
            draft_p.insert("entry_mode".into(), json!(m));
            drafted_em = Some(m.as_str());
        }
        if !merged_qs.is_empty() {
            draft_p.insert("questions".into(), Value::from(merged_qs.clone()));
        }
        if !merged_rounds.is_empty() {
            draft_p.insert("clarify_rounds".into(), Value::from(merged_rounds.clone()));
        }
        let draft_plan = Plan::on(
            Act::Plain(store::draft_intent),
            "draft_intent",
            "draft",
            draft_p.into(),
            intent_key,
        );
        match step(
            s,
            store,
            &actor,
            (rid, "draft".to_owned()),
            &draft_plan,
            None,
            done,
        ) {
            Ok((_, out, _)) => last_outcome = out,
            Err(f) if done.after.is_none() && store::code(&f) == "revision_conflict" => {
                return Err(fail("intent_exists", "intent", f.detail));
            }
            Err(f) => return Err(f),
        }
    } else if !amend_diff.is_empty() {
        let mut amend_p = Map::from_iter([("intent".to_owned(), id("intent", intent_key))]);
        for (k, v) in amend_diff {
            amend_p.insert(k, v);
        }
        let amend_plan = Plan::on(
            Act::Plain(store::amend_intent),
            "amend_intent",
            "amend",
            amend_p.into(),
            intent_key,
        );
        let (_, out, _) = step(
            s,
            store,
            &actor,
            (rid, "amend".to_owned()),
            &amend_plan,
            None,
            done,
        )?;
        last_outcome = out;
    }

    // Step 2: Metadata diff (`amend_intent_metadata`) and `notes` (`note_intent`).
    let mut meta_p = Map::new();
    if let Some(ref d) = dir_in {
        let matches = if existed {
            stored_intent.as_ref().and_then(|i| i["directory"].as_str()) == Some(d.as_str())
        } else {
            drafted_dir == Some(d.as_str())
        };
        if !matches {
            meta_p.insert("directory".into(), json!(d));
        }
    }
    if let Some(ref m) = em_in {
        let matches = if existed {
            stored_intent
                .as_ref()
                .and_then(|i| i["entry_mode"].as_str())
                == Some(m.as_str())
        } else {
            drafted_em == Some(m.as_str())
        };
        if !matches {
            meta_p.insert("entry_mode".into(), json!(m));
        }
    }
    if let Some(ref design_path) = design_in {
        let matches = existed
            && stored_intent.as_ref().and_then(|i| i["design"].as_str())
                == Some(design_path.as_str());
        if !matches {
            meta_p.insert("design".into(), json!(design_path));
        }
    }
    if let Some(pr) = priority_in {
        let matches =
            existed && stored_intent.as_ref().and_then(|i| i["priority"].as_i64()) == Some(pr);
        if !matches {
            meta_p.insert("priority".into(), json!(pr));
        }
    }
    if !meta_p.is_empty() {
        meta_p.insert("intent".into(), id("intent", intent_key));
        let meta_plan = Plan::on(
            Act::Plain(store::amend_intent_metadata),
            "amend_intent_metadata",
            "meta",
            meta_p.into(),
            intent_key,
        );
        let (_, out, _) = step(
            s,
            store,
            &actor,
            (rid, "meta".to_owned()),
            &meta_plan,
            None,
            done,
        )?;
        last_outcome = out;
    }
    if let Some(ref n) = notes_in {
        let matches =
            existed && stored_intent.as_ref().and_then(|i| i["notes"].as_str()) == Some(n.as_str());
        if !matches {
            let note_plan = Plan::on(
                Act::Plain(store::note_intent),
                "note_intent",
                "note",
                json!({"intent": id("intent", intent_key), "notes": n}),
                intent_key,
            );
            let (_, out, _) = step(
                s,
                store,
                &actor,
                (rid, "note".to_owned()),
                &note_plan,
                None,
                done,
            )?;
            last_outcome = out;
        }
    }

    // Step 3: Multi-round `clarify_intent` when `questions` or `clarify_rounds` changed on existing intent.
    if existed && in_qs_opt.is_some() && (merged_qs != stored_qs || merged_rounds != stored_rounds)
    {
        let mut clarify_p = json!({"intent": id("intent", intent_key), "questions": merged_qs});
        if !merged_rounds.is_empty() || !stored_rounds.is_empty() {
            clarify_p["clarify_rounds"] = Value::from(merged_rounds.clone());
        }
        let clarify_plan = Plan::on(
            Act::Plain(store::clarify_intent),
            "clarify_intent",
            "clarify",
            clarify_p,
            intent_key,
        );
        let (_, out, _) = step(
            s,
            store,
            &actor,
            (rid, "clarify".to_owned()),
            &clarify_plan,
            None,
            done,
        )?;
        last_outcome = out;
    }

    // Step 4: Auto-route `by` (only when `current` + `unrouted`) + `answer_questions`.
    let answers_len = resolved_answers.len();
    if let Some(by_k) = by_key {
        if let Some(req) = at(store::get(s, store, "request", by_k), "request")?
            && req["status"] == "current"
            && req["route"] == "unrouted"
        {
            let subj = store::subject_of("intent", intent_key).ok_or_else(|| bad("intent"))?;
            at(
                store::route_request(s, store, &actor, format!("{rid}-route-by"), (by_k, subj)),
                "route-by",
            )?;
            done.after = Some("route-by".into());
        }
        for (pos, ans_text) in &resolved_answers {
            merged_qs[pos - 1]["answer"] = json!(ans_text);
        }
        let answer_plan = Plan::on(
            Act::Plain(store::answer_questions),
            "answer_questions",
            "answer",
            json!({"intent": id("intent", intent_key), "questions": merged_qs, "by": id("request", by_k)}),
            intent_key,
        );
        let (_, out, _) = step(
            s,
            store,
            &actor,
            (rid, "answer".to_owned()),
            &answer_plan,
            None,
            done,
        )?;
        last_outcome = out;
    }

    // Step 5: Content-hashed idempotent criteria diff without intermediate `ont get` read-backs (HIGH-03A/C).
    let mut seen: std::collections::HashSet<String> = existing_criteria
        .iter()
        .filter(|(_, c)| c["state"] != "waived")
        .filter_map(|(_, c)| c["statement"].as_str().map(|t| t.trim().to_owned()))
        .collect();
    let mut has_first_use = existing_criteria
        .iter()
        .any(|(_, c)| c["state"] != "waived" && about_first_use(c));
    let mut to_add: Vec<Value> = vec![];
    for c in in_criteria {
        let stmt = c["statement"].as_str().unwrap_or_default().trim();
        if seen.insert(stmt.to_owned()) {
            if about_first_use(&c) {
                has_first_use = true;
            }
            to_add.push(c);
        }
    }
    let effective_first_user = subst_in
        .get("first_user")
        .and_then(Value::as_str)
        .or_else(|| {
            stored_intent
                .as_ref()
                .and_then(|i| i["first_user"].as_str())
        });
    if !has_first_use
        && let Some(fu) = effective_first_user
        && let Some(fu_c) = first_use(&json!({"first_user": fu}), intent_key, &[])
    {
        let stmt = fu_c["statement"].as_str().unwrap_or_default().trim();
        if seen.insert(stmt.to_owned()) {
            to_add.push(fu_c);
        }
    }
    for c in to_add {
        let stmt = c["statement"].as_str().unwrap_or_default().trim();
        let hash12 = &crate::host::digest(stmt.as_bytes())[..12];
        let sub_name = format!("c-{hash12}");
        let sub_rid = format!("{rid}-{sub_name}");
        let applied = at(
            store::add_criterion(s, store, &actor, sub_rid, c),
            &sub_name,
        )?;
        let ckey = applied
            .made("criterion")
            .and_then(|i| i["native_key"].as_str())
            .ok_or_else(|| error("store_answer_unreadable", "criterion"))?
            .to_owned();
        done.after = Some(sub_name);
        done.criteria.push(ckey.clone());
        added_keys.push(ckey);
        last_outcome = applied.outcome;
    }

    // One final read-back.
    let back = at(store::get(s, store, "intent", intent_key), "intent")?
        .ok_or_else(|| error("store_answer_unreadable", "intent"))?;
    let mut out = json!({
        "intent": intent_key,
        "outcome": last_outcome,
        "status": back["status"],
        "criteria": added_keys,
        "answered": answers_len,
    });
    if !warnings.is_empty() {
        out["warnings"] = Value::from(warnings);
    }
    Ok(out)
}
fn run<S: System>(
    s: &mut S,
    store: Option<&str>,
    r: &Value,
    done: &mut Done,
) -> Result<Value, Failure> {
    if !r.is_object() {
        return Err(bad("stdin"));
    }
    if r.get("op").is_none() && r.get("sync").is_some() {
        only(r, "sync diagnostics", "")?;
        if let Some(d) = r.get("diagnostics")
            && !d.is_object()
            && !d.is_null()
        {
            return Err(bad("diagnostics"));
        }
        let inner = &r["sync"];
        if !inner.is_object() {
            return Err(bad("sync"));
        }
        if inner["op"].as_str() != Some("sync") {
            return Err(bad("op"));
        }
        return sync(s, store, inner, done);
    }
    match r["op"].as_str() {
        Some("show") => show(s, store, r),
        Some("readiness") => readiness(s, store, r, done),
        Some("sync") => sync(s, store, r, done),
        Some(op) => write(s, store, r, op, done),
        None => Err(bad("op")),
    }
}
fn refusal(f: Failure, mut done: Done) -> Box<Refusal> {
    // A refusal of the member `intent` itself carries no intent: the value is the refused one.
    if f.code == "invalid_input" && f.field == "intent" {
        done.intent = None;
    }
    Box::new(Refusal {
        code: store::code(&f),
        field: f.field,
        detail: f.detail,
        after: done.after,
        intent: done.intent,
        criteria: done.criteria,
    })
}
/// The call: the answer, or the refusal with how far the call went.
pub fn execute(s: &mut impl System, store: Option<&str>, r: &Value) -> Result<Value, Box<Refusal>> {
    let mut done = Done::default();
    run(s, store, r, &mut done).map_err(|f| refusal(f, done))
}
pub fn cli(argv: &[OsString]) -> ExitCode {
    if argv.first().is_some_and(|v| v == "check-design") {
        let (v, status) = match check_design(&argv[1..]) {
            Ok(v) => (v, 0),
            Err(f) => (
                json!({"status": f.code, "field": f.field, "detail": f.detail}),
                2,
            ),
        };
        return crate::host::print_json(&v, true, status);
    }
    let called = store::input(argv, "show").map_err(|f| refusal(f, Done::default()));
    let result = called.and_then(|(store, text, r)| {
        let v = execute(&mut Host, store.as_deref(), &r)?;
        Ok(if text { text_of(&v) } else { format!("{v}\n") })
    });
    let (written, status) = match result {
        Ok(out) => (std::io::stdout().write_all(out.as_bytes()), 0),
        Err(e) => {
            let v = json!({"error": {"code": e.code, "field": e.field, "detail": e.detail, "after": e.after,
                "intent": e.intent, "criteria": e.criteria}});
            (crate::host::say_refusal(v), 2)
        }
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}
