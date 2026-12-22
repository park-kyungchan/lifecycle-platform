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
/// The design file at `path` read through the port, then its section `## Ontology` (R25): a path that is not
/// a host path, or a file that cannot be read, is `design_unreadable`.
fn design_checked(s: &impl System, path: &str) -> Result<(&'static str, usize), Failure> {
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
    ontology(&bytes)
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
const CITATION_PREFIXES: [&str; 3] = ["palantir/docs/", "palantir/writing/", "palantir/talks/"];
const OTHER_CORPUS_PREFIXES: [&str; 3] = ["anthropic/", "youtube/", "official/"];
const CORPUS_PREFIXES: [&str; 2] = [
    "/root/workspace/external/reference-docs/",
    "external/reference-docs/",
];
fn is_path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-')
}
fn is_citation_tail_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'-')
}
fn is_list_item(line: &str) -> bool {
    let s = line.trim_start_matches([' ', '\t']);
    if s.starts_with("- ") || s.starts_with("* ") {
        return true;
    }
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0
        && s.as_bytes().get(digits) == Some(&b'.')
        && s.as_bytes().get(digits + 1) == Some(&b' ')
}
fn parse_line_range(line: &str, start: usize) -> Option<(&str, Option<&str>, usize)> {
    let bytes = line.as_bytes();
    let mut a_end = start;
    while a_end < bytes.len() && bytes[a_end].is_ascii_digit() {
        a_end += 1;
    }
    if a_end == start {
        return None;
    }
    let (mut end, mut b_str) = (a_end, None);
    if bytes.get(a_end) == Some(&b'-') {
        let b_start = a_end + 1;
        let mut b_end = b_start;
        while b_end < bytes.len() && bytes[b_end].is_ascii_digit() {
            b_end += 1;
        }
        if b_end > b_start {
            end = b_end;
            b_str = Some(&line[b_start..b_end]);
        }
    }
    if bytes.get(end).is_some_and(|&b| is_citation_tail_byte(b)) {
        return None;
    }
    Some((&line[start..a_end], b_str, end))
}
fn match_prefixed_citation<'a>(
    line: &'a str,
    pos: usize,
    prefix: &str,
    require_md: bool,
) -> Option<(&'a str, &'a str, Option<&'a str>, usize)> {
    if !line[pos..].starts_with(prefix) {
        return None;
    }
    let before = &line[..pos];
    let prefix_ok = CORPUS_PREFIXES.iter().any(|cp| {
        before
            .strip_suffix(cp)
            .is_some_and(|p| p.as_bytes().last().is_none_or(|&b| !is_path_byte(b)))
    });
    let left_ok = prefix_ok || before.as_bytes().last().is_none_or(|&b| !is_path_byte(b));
    if !left_ok {
        return None;
    }
    let bytes = line.as_bytes();
    let path_start = pos + prefix.len();
    let mut path_end = path_start;
    while path_end < bytes.len() && is_path_byte(bytes[path_end]) {
        path_end += 1;
    }
    if bytes.get(path_end) != Some(&b':') || path_end == path_start {
        return None;
    }
    let rel = &line[pos..path_end];
    if require_md && !rel.ends_with(".md") {
        return None;
    }
    let (a_str, b_str, end) = parse_line_range(line, path_end + 1)?;
    Some((rel, a_str, b_str, end))
}
fn consume_comma_continuations<'a>(
    line: &'a str,
    pos: &mut usize,
    rel: &'a str,
    found: &mut Vec<(&'a str, &'a str, Option<&'a str>)>,
) {
    let bytes = line.as_bytes();
    while bytes.get(*pos) == Some(&b',') {
        let Some((ca, cb, cend)) = parse_line_range(line, *pos + 1) else {
            break;
        };
        found.push((rel, ca, cb));
        *pos = cend;
    }
}
/// Counts lines in a regular file using the same rule as `ci/check-citations.py`.
fn file_line_count(path: &std::path::Path) -> Option<usize> {
    use std::io::Read;
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 8192];
    let (mut newlines, mut total, mut last) = (0usize, 0usize, 0u8);
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        newlines += buf[..n].iter().filter(|&&b| b == b'\n').count();
        total += n;
        last = buf[n - 1];
    }
    Some(if total == 0 {
        0
    } else {
        newlines + usize::from(last != b'\n')
    })
}
/// Extracts `palantir/<path>:<a>[-<b>]` citations and R30 continuations from one non-fenced line,
/// tracking `current_path` across paragraph lines and resetting it at paragraph boundaries.
fn line_citations<'a>(
    line: &'a str,
    current_path: &mut Option<&'a str>,
) -> Vec<(&'a str, &'a str, Option<&'a str>)> {
    if line.trim().is_empty() {
        *current_path = None;
        return vec![];
    }
    let is_table = line.trim_start_matches([' ', '\t']).starts_with('|');
    if is_table || is_list_item(line) {
        *current_path = None;
    }
    let bytes = line.as_bytes();
    let mut found = vec![];
    let mut pos = 0;
    while pos < bytes.len() {
        match bytes[pos] {
            b')' => {
                *current_path = None;
                pos += 1;
            }
            b'p' => {
                if let Some((rel, a_str, b_str, end)) =
                    match_prefixed_citation(line, pos, "palantir/", false)
                {
                    *current_path = Some(rel);
                    found.push((rel, a_str, b_str));
                    pos = end;
                    consume_comma_continuations(line, &mut pos, rel, &mut found);
                } else {
                    pos += 1;
                }
            }
            b'a' | b'y' | b'o' => {
                if let Some((_, _, _, end)) = OTHER_CORPUS_PREFIXES
                    .iter()
                    .find_map(|p| match_prefixed_citation(line, pos, p, true))
                {
                    *current_path = None;
                    pos = end;
                } else {
                    pos += 1;
                }
            }
            b':' | b'`' => {
                let range_start = if bytes[pos] == b':' {
                    Some(pos + 1)
                } else if bytes.get(pos + 1) == Some(&b':') {
                    Some(pos + 2)
                } else {
                    None
                };
                let prev_ok = pos == 0 || matches!(bytes[pos - 1], b',' | b' ' | b'\t');
                if let (true, Some(rel), Some(start)) = (prev_ok, *current_path, range_start) {
                    if let Some((a_str, b_str, end)) = parse_line_range(line, start) {
                        found.push((rel, a_str, b_str));
                        pos = end;
                        consume_comma_continuations(line, &mut pos, rel, &mut found);
                    } else {
                        pos += 1;
                    }
                } else {
                    pos += 1;
                }
            }
            _ => pos += 1,
        }
    }
    if is_table {
        *current_path = None;
    }
    found
}
/// Resolves every `palantir/<path>:<a>[-<b>]` citation and R30 continuation outside fenced code
/// blocks under `corpus`, and requires at least one when `## Ontology` is a table (R26).
fn citations(bytes: &[u8], ontology_form: &str, corpus: &std::path::Path) -> Result<(), Failure> {
    let text = String::from_utf8_lossy(bytes);
    let mut fence: Option<(u8, usize)> = None;
    let mut current_path: Option<&str> = None;
    let mut counts = std::collections::BTreeMap::new();
    let mut seen = 0usize;
    for (idx, raw) in text.split('\n').enumerate() {
        let line = raw.trim_end_matches('\r');
        if advance_fence(&mut fence, line) {
            current_path = None;
            continue;
        }
        for (rel, a_str, b_str) in line_citations(line, &mut current_path) {
            seen += 1;
            let cite = match b_str {
                Some(b) => format!("{rel}:{a_str}-{b}"),
                None => format!("{rel}:{a_str}"),
            };
            let broken = |reason: &str| {
                fail(
                    "design_citation_broken",
                    "design",
                    json!({"line": idx + 1, "citation": cite, "reason": reason}),
                )
            };
            let safe_rel = CITATION_PREFIXES.iter().any(|p| rel.starts_with(p))
                && !rel
                    .split('/')
                    .any(|c| c.is_empty() || c == "." || c == "..");
            if !safe_rel {
                return Err(broken("not_a_copy"));
            }
            let lc = *counts
                .entry(rel.to_owned())
                .or_insert_with(|| file_line_count(&corpus.join(rel)));
            let Some(lc) = lc else {
                return Err(broken("missing_file"));
            };
            let Ok(a) = a_str.parse::<usize>() else {
                return Err(broken("range"));
            };
            let b = match b_str {
                Some(s) => match s.parse::<usize>() {
                    Ok(v) => v,
                    Err(_) => return Err(broken("range")),
                },
                None => a,
            };
            if a == 0 || b < a || b > lc {
                return Err(broken("range"));
            }
        }
    }
    if ontology_form == "table" && seen == 0 {
        return Err(error("design_citation_missing", "design"));
    }
    Ok(())
}
/// `ap intent check-design [--strict] <absolute path>` (R26): the verdict of `ontology`,
/// `citations` and `null_hypothesis` on that one file, by its arguments alone: no standard input,
/// no store, no write.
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
    citations(&bytes, form, &Host.external_root().join("reference-docs"))?;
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
                let has_meta_only = ["directory", "entry_mode", "notes", "design"]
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
            "intent outcome first_user why not_included constraints directory entry_mode notes design questions"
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
    let applied = at(applied, &name)?;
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
        "draft" => criteria(r, plan.key.as_deref().unwrap_or_default())?,
        _ => vec![],
    };
    let given = match op {
        "answer" => answers(r)?,
        _ => vec![],
    };
    let lead = lead_check(s, store, &plan, &actor)?;
    if op == "design" && objective(s, store, plan.key.as_deref().unwrap_or_default())? {
        design_checked(s, plan.p["design"].as_str().unwrap_or_default())?;
    }
    if op == "answer" {
        plan.p["questions"] = answered(s, store, plan.key.as_deref().unwrap_or_default(), &given)?;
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
    let applied = step(s, store, &actor, (rid, name), &plan, lead.as_ref(), done);
    let (key, outcome, back) = match applied {
        Err(f)
            if op == "draft" && done.after.is_none() && store::code(&f) == "revision_conflict" =>
        {
            return Err(fail("intent_exists", "intent", f.detail));
        }
        other => other?,
    };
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
) -> Result<Vec<Value>, Failure> {
    let mut advisories = vec![];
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
        let shown = match store::intent_shown(s, store, k, intent) {
            Ok(v) => Some(v),
            Err(f) if is_readiness_blocker(&f) => None,
            Err(f) => return Err(f),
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
    if !stopped && target_op == "design" {
        match objective(s, store, k) {
            Ok(true) => match design_checked(s, plan.p["design"].as_str().unwrap_or_default()) {
                Ok(_) => {}
                Err(f) if is_readiness_blocker(&f) => blockers.push(ap_blocker(f)),
                Err(f) => return Err(f),
            },
            Ok(false) => {}
            Err(f) if is_readiness_blocker(&f) => {
                blockers.push(ap_blocker(f));
                stopped = true;
            }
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
    let advisories = readiness_advisories(s, store, k, target_op)?;
    Ok(json!({
        "intent": k,
        "for": target_op,
        "ready": blockers.is_empty(),
        "blockers": blockers,
        "advisories": advisories,
    }))
}
/// `show`: the intent as the store holds it, with its criteria and the requests routed to it.
fn show(s: &mut impl System, store: Option<&str>, r: &Value) -> Result<Value, Failure> {
    only(r, "op intent", "")?;
    let key = key(r, "intent")?;
    let intent = at(store::get(s, store, "intent", key), "intent")?;
    let v = intent.ok_or_else(|| error("unknown_intent", "intent"))?;
    let mut v = store::intent_shown(s, store, key, v)?;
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
    let place = |c: &Value| logged.iter().position(|k| c["criterion"] == *k);
    if let Some(list) = v["criteria"].as_array_mut() {
        // Stable: a criterion the log does not hold keeps its place, ahead of the logged ones.
        list.sort_by_key(place);
    }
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
fn run<S: System>(
    s: &mut S,
    store: Option<&str>,
    r: &Value,
    done: &mut Done,
) -> Result<Value, Failure> {
    match r["op"].as_str() {
        _ if !r.is_object() => Err(bad("stdin")),
        Some("show") => show(s, store, r),
        Some("readiness") => readiness(s, store, r, done),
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
