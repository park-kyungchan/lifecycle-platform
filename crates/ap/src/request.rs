//! `ap request`: one message of the user recorded as a `request` of the store with its words, routed,
//! and the current requests of a topic listed (README "One request", `specs/ap/request.md`).
use crate::host::{Failure, Host, LIMIT, System, digest, error, fail, id};
use crate::store::{self, Actor, Applied, Found, at, bad, only, shaped, sized};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs::{DirBuilder, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant},
};

const SEEN_CACHE_DEFAULT: &str = "/var/lib/agent-platform/request-hook/seen.json";
const SEEN_CACHE_ENV: &str = "AP_REQUEST_SEEN_FILE";
const SEEN_CACHE_CAP: usize = 512;
const SEEN_LOCK_BUDGET: Duration = Duration::from_millis(100);
const PROMPT_SETTLE_BUDGET: Duration = Duration::from_secs(5);
const STOP_SETTLE_BUDGET: Duration = Duration::from_secs(5);
const STOP_SETTLE_MAX_RECORDS: usize = 5;
const STOP_STORE_TIMEOUT_MS: u64 = 5_000;
const AGY_TAIL_BYTES: u64 = 256 * 1024;
const STANDING_RULES_DEFAULT: &str = "/root/.agents/STANDING-RULES.md";
const STANDING_RULES_ENV: &str = "AP_STANDING_RULES_FILE";
const STANDING_RULES_MAX_BYTES: usize = 16 * 1024;

fn standing_rules_path(s: &impl System) -> Option<PathBuf> {
    if let Some((_, v)) = s
        .environment()
        .into_iter()
        .rev()
        .find(|(k, _)| k == STANDING_RULES_ENV)
    {
        return (!v.is_empty()).then(|| PathBuf::from(v));
    }
    Some(PathBuf::from(STANDING_RULES_DEFAULT))
}

/// Reads the owner's standing rules file without following a symbolic link or blocking on a FIFO,
/// bounded to `STANDING_RULES_MAX_BYTES`, non-empty valid UTF-8 (R36).
fn read_standing_rules(path: &Path) -> Result<String, &'static str> {
    use std::io::Read;
    let flags = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32;
    let file = match OpenOptions::new().read(true).custom_flags(flags).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err("missing"),
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
            return Err("symlink");
        }
        Err(_) => return Err("unreadable"),
    };
    let meta = file.metadata().map_err(|_| "unreadable")?;
    if !meta.is_file() {
        return Err("not_regular_file");
    }
    let mut bytes = Vec::new();
    file.take(STANDING_RULES_MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "unreadable")?;
    if bytes.len() > STANDING_RULES_MAX_BYTES {
        return Err("too_large");
    }
    let text = String::from_utf8(bytes).map_err(|_| "not_utf8")?;
    if text.trim().is_empty() {
        return Err("empty");
    }
    Ok(text)
}

/// The first non-empty line of the standing rules that is not a bare `---` divider: for
/// `content/STANDING-RULES.md`, `[STANDING RULES: apply to the request above]`. Matching line 1
/// (`---`) directly would suppress the rules whenever a prompt contains a Markdown rule.
fn rules_header(rules: &str) -> Option<&str> {
    rules
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && *l != "---")
}

/// Returns `(Some(text_to_append), None)` when rules should follow the hook's recorded line,
/// `(None, None)` when disabled or already present in `prompt`, or `(None, Some(stderr_line))`
/// when the rules file cannot be used (R36).
fn standing_rules_for(s: &impl System, prompt: &str) -> (Option<String>, Option<String>) {
    let Some(path) = standing_rules_path(s) else {
        return (None, None);
    };
    match read_standing_rules(&path) {
        Ok(rules) => {
            if rules_header(&rules).is_some_and(|h| prompt.contains(h)) {
                (None, None)
            } else {
                let body = rules.strip_suffix('\n').unwrap_or(&rules).to_owned();
                (Some(body), None)
            }
        }
        Err(reason) => (
            None,
            Some(format!(
                "ap request: standing rules missing ({reason}): {}",
                path.display()
            )),
        ),
    }
}

fn seen_cache_path(s: &impl System) -> Option<PathBuf> {
    if let Some((_, v)) = s
        .environment()
        .into_iter()
        .rev()
        .find(|(k, _)| k == SEEN_CACHE_ENV)
    {
        return (!v.is_empty()).then(|| PathBuf::from(v));
    }
    Some(PathBuf::from(SEEN_CACHE_DEFAULT))
}

fn load_seen_entries(path: &Path) -> Vec<(String, String)> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    v["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let rid = e["rid"].as_str()?.to_owned();
            let seen_at = e["seen_at"].as_str().unwrap_or_default().to_owned();
            Some((rid, seen_at))
        })
        .collect()
}

fn seen_cache_contains(path: &Path, rid: &str) -> bool {
    load_seen_entries(path).iter().any(|(k, _)| k == rid)
}

/// Persists a verified `apply_rid` into `<state_dir>/request-hook/seen.json` (M6: NEVER sets
/// `0o700` on shared parent `state_dir`; creates missing parent with default umask and creates
/// ONLY the leaf `request-hook/` dir with `0o700`, rejecting symlinks, lock/temp files `0o600`).
/// Fails open if lock acquisition exceeds `100ms` or any I/O fails.
#[cfg(test)]
fn seen_cache_record(path: &Path, rid: &str, seen_at: &str) {
    seen_cache_record_many(path, &[(rid, seen_at)]);
}

fn seen_cache_record_many(path: &Path, items: &[(&str, &str)]) {
    if items.is_empty() {
        return;
    }
    let Some(dir) = path.parent() else {
        return;
    };
    if !dir.exists() {
        // Create any missing parent directory WITHOUT mode 0o700 so shared state_dir keeps umask.
        if let Some(parent) = dir.parent()
            && !parent.exists()
            && std::fs::create_dir_all(parent).is_err()
        {
            return;
        }
        let mut b = DirBuilder::new();
        if dir.file_name().and_then(|n| n.to_str()) == Some("request-hook") {
            b.mode(0o700);
        }
        if b.create(dir).is_err() && !dir.is_dir() {
            return;
        }
    }
    // Reject symlinks on the leaf directory and never chmod a shared parent directory.
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return;
        }
        if dir.file_name().and_then(|n| n.to_str()) == Some("request-hook") {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    } else {
        return;
    }
    let lock_path = path.with_extension("json.lock");
    let Ok(lock_file) = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&lock_path)
    else {
        return;
    };
    let deadline = Instant::now() + SEEN_LOCK_BUDGET;
    loop {
        match rustix::fs::flock(
            &lock_file,
            rustix::fs::FlockOperation::NonBlockingLockExclusive,
        ) {
            Ok(()) => break,
            Err(_) => {
                if Instant::now() >= deadline {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    let mut entries = load_seen_entries(path);
    for (rid, seen_at) in items {
        entries.retain(|(k, _)| k != *rid);
        entries.push(((*rid).to_owned(), (*seen_at).to_owned()));
    }
    if entries.len() > SEEN_CACHE_CAP {
        let drop_n = entries.len() - SEEN_CACHE_CAP;
        entries.drain(..drop_n);
    }
    let json_entries: Vec<Value> = entries
        .into_iter()
        .map(|(k, t)| json!({"rid": k, "seen_at": t}))
        .collect();
    let payload = json!({"entries": json_entries}).to_string();
    let tmp_path = path.with_extension(format!("json.tmp.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp_path);
    let wrote = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&tmp_path)
        .and_then(|mut f| {
            f.write_all(payload.as_bytes())?;
            f.sync_all()
        })
        .is_ok();
    if wrote {
        let _ = std::fs::rename(&tmp_path, path);
    } else {
        let _ = std::fs::remove_file(&tmp_path);
    }
    let _ = rustix::fs::flock(&lock_file, rustix::fs::FlockOperation::Unlock);
}

/// The usage text of `ap request` (`ap request --help` and `ap request help` print it).
pub const HELP: &str = "Usage: ap request [--store <path>] [--text] < request.json\nRecords a message of the user as a request of the store with its words, routes it, sets requests aside, or lists the current requests of a topic; one JSON answer.\n";
const INVALID_INPUT_HINT: &str = "Accepted ops: record {request_id, agent, session, [runtime], topic, kind (order|decision|preference|correction|stop|answer|delegation), reading, (words|words_file)+said_at | words_from {record, at}, [route: {intent|aside|unit|finding}]}; supersede {request, ...record}; route {request_id, agent, session, request, intent|aside|unit|finding}; list {[topic]}; aside {requests (1..200), reason, agent, session, request_id}";

fn usage_line() -> &'static str {
    HELP.split_once('\n').map_or(HELP, |(first, _)| first)
}

fn refusal_hint(code: &str) -> Option<&'static str> {
    match code {
        "usage" => Some(usage_line()),
        "invalid_input" => Some(INVALID_INPUT_HINT),
        _ => None,
    }
}

/// The serialized error JSON of a refusal (`specs/ap/request.md` R4).
pub fn refusal_json(e: &Refusal) -> Value {
    let mut err = json!({
        "code": e.code,
        "field": e.field,
        "detail": e.detail,
        "after": e.after,
        "request": e.request,
    });
    if let Some(hint) = refusal_hint(&e.code) {
        err["hint"] = json!(hint);
    }
    json!({"error": err})
}

/// A refusal of the call: `after` is `record` once this call recorded the request, `request` its key.
pub struct Refusal {
    pub code: String,
    pub field: String,
    pub detail: Value,
    pub after: Option<&'static str>,
    pub request: Option<String>,
}
const RECORD: &str = "op request_id agent session runtime topic kind reading words words_file words_from said_at route";
const KINDS: [&str; 7] = [
    "order",
    "decision",
    "preference",
    "correction",
    "stop",
    "answer",
    "delegation",
];
/// Words over these bounds (bytes, and bytes of their JSON string form) are stored as their first `CUT` bytes.
const MAX_WORDS: usize = 24_000;
const MAX_JSON: usize = 48_000;
const CUT: usize = 4_000;
/// `YYYY-MM-DDTHH:MM:SS`, with a final `Z` when `z`.
fn utc(t: &str, z: bool) -> bool {
    let form = &"dddd-dd-ddTdd:dd:ddZ"[..19 + z as usize];
    t.len() == form.len()
        && form.bytes().zip(t.bytes()).all(|(f, c)| {
            if f == b'd' {
                c.is_ascii_digit()
            } else {
                f == c
            }
        })
}
struct Words {
    text: String,
    verified: bool,
    truncated: bool,
    record: Option<String>,
    said_at: String,
}
/// A message of another agent session, and the harness's notice on one sent to it (R34): never the
/// user's, whatever its line says.
const PEER: [&str; 2] = ["<cross-session-message", "[Cross-session delivery notice]"];
/// The prefixes of a harness or channel envelope (R7 (b)): a message that begins with one is no human's.
const ENVELOPES: [&str; 8] = [
    "<event>",
    "<event ",
    "<task-notification>",
    "<task-notification ",
    "<agent-message>",
    "<agent-message ",
    "<command-message>",
    "<local-command-",
];
fn peer(text: &str) -> bool {
    PEER.iter().any(|p| text.starts_with(p))
}
fn envelope(text: &str) -> bool {
    peer(text) || ENVELOPES.iter().any(|p| text.starts_with(p))
}
/// A message of the general Lead (R27 (b)): `ORCH` followed by the end or a byte that is not an ASCII
/// letter, digit or `_`. The hook skips it as an envelope; `words_from` still reads it (R7 (b)).
fn lead_message(text: &str) -> bool {
    text.strip_prefix("ORCH").is_some_and(|rest| {
        !rest
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}
/// Strips an outer Antigravity `<USER_REQUEST>` envelope (and any trailing outer
/// `<ADDITIONAL_METADATA>...</ADDITIONAL_METADATA>` or `<USER_SETTINGS_CHANGE>...</USER_SETTINGS_CHANGE>`
/// blocks) from a `USER_INPUT` line's `content` without trimming or normalizing the inner user words
/// (R7 (d), R10, R37). Uses the rightmost closing `</USER_REQUEST>` after stripping trailing envelopes
/// so any literal `</USER_REQUEST>` inside the user's prompt stays intact.
fn unwrap_agy_user_request(content: &str) -> &str {
    let (inner, has_nl) = if let Some(rest) = content.strip_prefix("<USER_REQUEST>\n") {
        (rest, true)
    } else if let Some(rest) = content.strip_prefix("<USER_REQUEST>") {
        (rest, false)
    } else {
        return content;
    };
    let mut tail = inner;
    loop {
        let trimmed = tail.trim_end_matches(|c: char| c.is_ascii_whitespace());
        let mut stripped = None;
        for (open, close) in [
            ("<ADDITIONAL_METADATA>", "</ADDITIONAL_METADATA>"),
            ("<USER_SETTINGS_CHANGE>", "</USER_SETTINGS_CHANGE>"),
        ] {
            if let Some(before_close) = trimmed.strip_suffix(close)
                && let Some((prefix, _)) = before_close.rsplit_once(open)
            {
                stripped = Some(prefix.trim_end_matches(|c: char| c.is_ascii_whitespace()));
                break;
            }
        }
        match stripped {
            Some(prefix) => tail = prefix,
            None => break,
        }
    }
    if has_nl {
        tail.strip_suffix("\n</USER_REQUEST>")
            .or_else(|| tail.strip_suffix("</USER_REQUEST>"))
            .unwrap_or(content)
    } else {
        tail.strip_suffix("</USER_REQUEST>").unwrap_or(content)
    }
}
/// True when a transcript line's `truncated_fields` array includes `"content"` (R37).
fn is_content_truncated(v: &Value) -> bool {
    v["truncated_fields"]
        .as_array()
        .is_some_and(|a| a.iter().any(|f| f.as_str() == Some("content")))
}
/// Admitted non-symlink `transcript_full.jsonl` sibling path for a `transcript.jsonl` path (R37).
fn admitted_sibling_full(s: &impl System, path: &str) -> Option<String> {
    let parent = path.strip_suffix("/transcript.jsonl")?;
    let sibling = format!("{parent}/transcript_full.jsonl");
    if !admitted(s, &sibling) {
        return None;
    }
    if std::fs::symlink_metadata(&sibling)
        .ok()
        .is_some_and(|m| m.file_type().is_symlink())
    {
        return None;
    }
    Some(sibling)
}
/// Drops a potentially torn leading line when `is_full` is `false` (R38).
fn complete_tail_slice(bytes: &[u8], is_full: bool) -> &[u8] {
    if is_full {
        bytes
    } else {
        bytes
            .iter()
            .position(|&b| b == b'\n')
            .map_or(&[], |i| &bytes[i + 1..])
    }
}
/// True when `bytes` holds a `USER_INPUT` line at `at` whose `content` is truncated (R37).
fn has_truncated_user_input_at(bytes: &[u8], at: &str) -> bool {
    bytes.split(|b| *b == b'\n').any(|line| {
        serde_json::from_slice::<Value>(line).is_ok_and(|v| {
            v["type"] == "USER_INPUT"
                && (v["source"].is_null() || v["source"] == "USER_EXPLICIT")
                && is_content_truncated(&v)
                && v["created_at"].as_str().is_some_and(|t| t.starts_with(at))
        })
    })
}
/// The name of a command and the user's words (R33) in the `content` of a line of type `user`: only the
/// mark `<command-name>` makes it a command, with the words of `<command-args>`, empty without them;
/// any other line is the words whole, without a name.
fn line_said(content: &str) -> (Option<&str>, &str) {
    let name = content
        .strip_prefix("<command-message>")
        .and_then(|c| c.split_once("<command-name>"))
        .and_then(|(_, c)| c.split_once("</command-name>"));
    let Some((name, rest)) = name else {
        return (None, content);
    };
    let args = rest
        .split_once("<command-args>")
        .and_then(|(_, a)| a.rsplit_once("</command-args>"));
    (Some(name), args.map_or("", |(a, _)| a.trim()))
}
/// The command's name and the user's words in the `content` of a line `by_user` (R7 (a), or (d) when
/// `agy`) or of a queued one (R7 (b), (c)). `None` when the line itself is another session's message
/// (R34) or, queued, an envelope, and for a command without words (R33).
fn user_said(content: &str, by_user: bool, agy: bool) -> Option<(Option<&str>, &str)> {
    let line = if agy {
        unwrap_agy_user_request(content)
    } else {
        content
    };
    if peer(line) || (!by_user && envelope(line)) {
        return None;
    }
    let (name, words) = if by_user && !agy {
        line_said(line)
    } else {
        (None, line)
    };
    (name.is_none() || !words.is_empty()).then_some((name, words))
}
/// The text of a JSON string, or (when `allow_list`) of a content block list holding exactly one
/// object of type `text` (with a string `text`) and no item of any other type than `image`.
fn said_text(said: &Value, allow_list: bool) -> Option<&str> {
    if let Some(s) = said.as_str() {
        return Some(s);
    }
    if !allow_list {
        return None;
    }
    let mut text = None;
    for item in said.as_array()? {
        match item["type"].as_str() {
            Some("text") if text.is_none() => text = Some(item["text"].as_str()?),
            Some("image") => {}
            _ => return None,
        }
    }
    text
}
/// The words of a session record at the second `at`: the strings of the user's lines of that second
/// (`specs/ap/request.md` R7 (a) to (d)), byte-equal ones counted once and a queued copy of a marked
/// command giving no string of its own; exactly one is the words.
fn from_record(bytes: &[u8], at: &str) -> Result<String, Failure> {
    let mut commands: Vec<(String, String)> = vec![];
    let mut entries: Vec<(bool, String)> = vec![];
    for line in bytes.split(|b| *b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if ["isMeta", "isCompactSummary", "isSidechain"]
            .iter()
            .any(|k| v[*k] == true)
        {
            continue;
        }
        let (time, said, by_user, agy_user, allow_list) = match v["type"].as_str() {
            Some("user") => {
                let origin_human = v["origin"]["kind"] == "human";
                let human = v["origin"].is_null() || origin_human;
                let row = v["rowSource"].as_str();
                if !human || matches!(row, Some("harness" | "local" | "hook")) {
                    continue;
                }
                (
                    &v["timestamp"],
                    &v["message"]["content"],
                    true,
                    false,
                    origin_human,
                )
            }
            Some("queue-operation") if v["operation"] == "enqueue" => {
                (&v["timestamp"], &v["content"], false, false, false)
            }
            Some("attachment")
                if v["attachment"]["type"] == "queued_command"
                    && v["attachment"]["origin"]["kind"] == "human" =>
            {
                (
                    &v["timestamp"],
                    &v["attachment"]["prompt"],
                    false,
                    false,
                    true,
                )
            }
            Some("USER_INPUT") if v["source"].is_null() || v["source"] == "USER_EXPLICIT" => {
                if is_content_truncated(&v) {
                    continue;
                }
                (&v["created_at"], &v["content"], true, true, false)
            }
            _ => continue,
        };
        let (Some(time), Some(w)) = (time.as_str(), said_text(said, allow_list)) else {
            continue;
        };
        let Some((name, w)) = user_said(w, by_user, agy_user) else {
            continue;
        };
        if time.starts_with(at) {
            if let Some(n) = name {
                commands.push((n.to_owned(), w.to_owned()));
            }
            entries.push((name.is_none() && !by_user, w.to_owned()));
        }
    }
    let mut found: Vec<String> = vec![];
    for (queued, w) in entries {
        if queued
            && slash_command(&w)
                .is_some_and(|(n, args)| commands.iter().any(|(cn, cw)| cn == n && cw == args))
        {
            continue;
        }
        if !found.iter().any(|f| f == &w) {
            found.push(w);
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(fail("words_not_found", "words_from", json!(0))),
        n => Err(fail("words_ambiguous", "words_from", json!(n))),
    }
}
/// Length of one slash (`/` or percent-encoded `%2F`/`%2f`) at `pos`, or `None`.
fn one_slash(bytes: &[u8], pos: usize) -> Option<usize> {
    let rest = bytes.get(pos..)?;
    if rest.starts_with(b"/") {
        Some(1)
    } else if rest.len() >= 3
        && rest[0] == b'%'
        && rest[1] == b'2'
        && (rest[2] == b'F' || rest[2] == b'f')
    {
        Some(3)
    } else {
        None
    }
}
/// Length of one or two slashes (`/` or percent-encoded `%2F`/`%2f`) at `at`, or `None`.
fn slash_len(bytes: &[u8], at: usize) -> Option<usize> {
    let first = one_slash(bytes, at)?;
    let second = one_slash(bytes, at + first).unwrap_or(0);
    Some(first + second)
}
fn is_code_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}
fn has_digit_and_letter(bytes: &[u8]) -> bool {
    bytes.iter().any(u8::is_ascii_digit) && bytes.iter().any(u8::is_ascii_alphabetic)
}
/// Exclusive end offset of a bare or slash-encoded Google authorization code (`4/0...`) or
/// refresh token (`1//0...`, each with `/` or `%2F`/`%2f` slashes) starting at `i`: at least 21
/// bytes of `A-Z a-z 0-9 _ -` beginning with `0` and holding a letter, standing apart from
/// identifier and base64 bytes on both sides.
fn google_code_end(bytes: &[u8], i: usize) -> Option<usize> {
    let before = |b: u8| is_code_byte(b) || b == b'+' || b == b'/';
    let after = |b: u8| is_code_byte(b) || b"+/=".contains(&b);
    if i > 0 && before(bytes[i - 1]) {
        return None;
    }
    let sl = match bytes[i] {
        b'4' => one_slash(bytes, i + 1)?,
        b'1' => {
            let s1 = one_slash(bytes, i + 1)?;
            s1 + one_slash(bytes, i + 1 + s1)?
        }
        _ => return None,
    };
    let start = i + 1 + sl;
    if bytes.get(start) != Some(&b'0') {
        return None;
    }
    let n = bytes[start..]
        .iter()
        .take_while(|b| is_code_byte(**b))
        .count();
    let tok = &bytes[start..start + n];
    (n >= 21 && has_digit_and_letter(tok) && bytes.get(start + n).is_none_or(|b| !after(*b)))
        .then_some(start + n)
}
/// Strips trailing `=` or percent-encoded `%3D`/`%3d` padding bytes from a query value slice.
fn strip_url_padding(mut s: &[u8]) -> &[u8] {
    loop {
        if let Some(rest) = s.strip_suffix(b"=") {
            s = rest;
        } else if s.len() >= 3
            && s[s.len() - 3] == b'%'
            && s[s.len() - 2] == b'3'
            && (s[s.len() - 1] == b'D' || s[s.len() - 1] == b'd')
        {
            s = &s[..s.len() - 3];
        } else {
            return s;
        }
    }
}
/// Whether byte `i` lies inside an `http://` or `https://` token delimited by whitespace or URL
/// framing characters.
fn in_http_url(bytes: &[u8], i: usize) -> bool {
    let mut start = i;
    while start > 0 && !b" \t\r\n\"'<>()[],;".contains(&bytes[start - 1]) {
        start -= 1;
    }
    let prefix = &bytes[start..i];
    (prefix.len() >= 7 && prefix[..7].eq_ignore_ascii_case(b"http://"))
        || (prefix.len() >= 8 && prefix[..8].eq_ignore_ascii_case(b"https://"))
}
/// Span `(start, end, priority, label)` of a `?code=` or `&code=` query parameter value at `i`.
fn url_code_span(bytes: &[u8], i: usize) -> Option<(usize, usize, u8, &'static str)> {
    let rest = bytes.get(i..)?;
    if rest.len() < 6
        || (rest[0] != b'?' && rest[0] != b'&')
        || !rest[1..5].eq_ignore_ascii_case(b"code")
        || rest[5] != b'='
    {
        return None;
    }
    let val_start = i + 6;
    let mut end = val_start;
    while end < bytes.len() {
        let b = bytes[end];
        if is_code_byte(b) || b"/+=".contains(&b) {
            end += 1;
        } else if b == b'%'
            && end + 2 < bytes.len()
            && matches!(
                (bytes[end + 1], bytes[end + 2].to_ascii_uppercase()),
                (b'2', b'F' | b'B') | (b'3', b'D')
            )
        {
            end += 3;
        } else {
            break;
        }
    }
    if bytes
        .get(end)
        .is_some_and(|b| b.is_ascii() && !b"& \t\r\n#\"'>)],.;".contains(b))
    {
        return None;
    }
    let val = &bytes[val_start..end];
    if val.first().is_some_and(u8::is_ascii_digit)
        && let Some(sl) = slash_len(val, 1)
    {
        let core = strip_url_padding(&val[1 + sl..]);
        if core.len() >= 21 && has_digit_and_letter(core) {
            return Some((val_start, end, 4, "google sign-in code"));
        }
    }
    if in_http_url(bytes, i) {
        let core = strip_url_padding(val);
        if core.len() >= 20 && has_digit_and_letter(core) {
            return Some((val_start, end, 5, "sign-in code"));
        }
    }
    None
}
/// Masks Google authorization codes (bare and in redirect URLs) and every secret shape recognised
/// by `scan` and `watch::record_scan`, replacing each span with `[removed: <kind>]` (R32).
pub fn mask_secrets(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut found: Vec<(usize, usize, u8, &'static str)> = crate::scan::spans(bytes)
        .into_iter()
        .map(|s| {
            let (prio, label) = match s.form {
                "private_key" => (0, "private key"),
                "github_token" => (1, "github token"),
                "model_key" => (2, "model key"),
                "tailnet_key" => (3, "tailnet key"),
                _ => (7, "secret value"),
            };
            (s.start, s.end, prio, label)
        })
        .collect();
    for i in 0..bytes.len() {
        if let Some(end) = google_code_end(bytes, i) {
            found.push((i, end, 4, "google sign-in code"));
        }
        if let Some(span) = url_code_span(bytes, i) {
            found.push(span);
        }
        if let Some(mut end) = crate::watch::record_scan::encoded_token_end(bytes, i) {
            for _ in 0..2 {
                if bytes.get(end) == Some(&b'=') {
                    end += 1;
                }
            }
            found.push((i, end, 6, "encoded token"));
        }
    }
    if found.is_empty() {
        return text.to_owned();
    }
    found.sort_by_key(|&(start, end, prio, _)| (start, prio, std::cmp::Reverse(end)));
    let mut merged: Vec<(usize, usize, &'static str)> = Vec::with_capacity(found.len());
    for (start, end, _, label) in found {
        if let Some(last) = merged.last_mut()
            && start < last.1
        {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end, label));
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, label) in merged {
        out.push_str(&text[cursor..start]);
        out.push_str("[removed: ");
        out.push_str(label);
        out.push(']');
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}
/// Masks secrets (R32), then keeps words within the bound whole; over it their first `CUT` bytes,
/// cut back to a character boundary (R11).
fn bound(text: String) -> (String, bool) {
    let text = mask_secrets(&text);
    let json = serde_json::to_string(&text).map_or(usize::MAX, |j| j.len() - 2);
    if text.len() <= MAX_WORDS && json <= MAX_JSON {
        return (text, false);
    }
    let mut n = CUT;
    while !text.is_char_boundary(n) {
        n -= 1;
    }
    (text[..n].to_owned(), true)
}
/// Exactly one of `words_from`, `words` and `words_file`, never changed but by the bound.
fn words(s: &impl System, r: &Value) -> Result<Words, Failure> {
    let given: Vec<_> = ["words", "words_file", "words_from"]
        .into_iter()
        .filter(|k| r.get(*k).is_some())
        .collect();
    let [way] = given[..] else {
        return Err(bad(given.last().unwrap_or(&"words")));
    };
    let typed_at = || {
        let t = r["said_at"].as_str().filter(|t| utc(t, true));
        t.map(str::to_owned).ok_or_else(|| bad("said_at"))
    };
    let (text, record, said_at) = match way {
        "words" => (
            r[way].as_str().ok_or_else(|| bad(way))?.to_owned(),
            None,
            typed_at()?,
        ),
        "words_file" => {
            let path = r[way].as_str().filter(|p| p.starts_with('/'));
            let bytes = path.and_then(|p| s.read(p).ok()).ok_or_else(|| bad(way))?;
            if bytes.len() as u64 > LIMIT {
                return Err(error("input_too_large", way));
            }
            let text = String::from_utf8(bytes).map_err(|_| error("words_not_utf8", way))?;
            (text, None, typed_at()?)
        }
        _ => {
            let w = &r[way];
            only(w, "record at", "words_from.")?;
            require_none(r, "said_at")?;
            let record = w["record"].as_str().filter(|p| admitted(s, p));
            let record = record.ok_or_else(|| bad("words_from.record"))?;
            let at = w["at"]
                .as_str()
                .filter(|a| utc(a, false))
                .ok_or_else(|| bad("words_from.at"))?;
            let bytes = s.read(record).map_err(|_| bad("words_from.record"))?;
            let (text, used_record) = match from_record(&bytes, at) {
                Ok(t) => (t, record.to_owned()),
                Err(f)
                    if f.code == "words_not_found"
                        && has_truncated_user_input_at(&bytes, at)
                        && let Some(sib) = admitted_sibling_full(s, record)
                        && let Ok(full_bytes) = s.read(&sib) =>
                {
                    (from_record(&full_bytes, at)?, sib)
                }
                Err(f) => return Err(f),
            };
            (text, Some(used_record), format!("{at}Z"))
        }
    };
    if text.is_empty() {
        return Err(error("words_empty", way));
    }
    let (text, truncated) = bound(text);
    let verified = record.is_some();
    Ok(Words {
        text,
        verified,
        truncated,
        record,
        said_at,
    })
}
/// The admitted session-record prefixes under `<home>` (R25): Claude Code projects and Antigravity
/// brain transcripts (never `.gemini/antigravity-cli/antigravity-oauth-token` or `.gemini/config`).
const ADMITTED_PREFIXES: [&str; 4] = [
    ".claude/projects/",
    ".gemini/antigravity-cli/brain/",
    ".gemini/antigravity/brain/",
    ".gemini/antigravity-ide/brain/",
];
const AGY_BRAIN_PREFIXES: [&str; 3] = [
    ".gemini/antigravity-cli/brain/",
    ".gemini/antigravity/brain/",
    ".gemini/antigravity-ide/brain/",
];
fn valid_rest(rest: &str) -> bool {
    !rest.is_empty()
        && rest
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
}
/// A session record whose words count as verified (R25): `<home>/.claude/projects/`,
/// `<home>/.gemini/antigravity{,-cli,-ide}/brain/`, or
/// `<home>/.agy-accounts/<account>/.gemini/antigravity{,-cli,-ide}/brain/` (one account component
/// of ASCII `[A-Za-z0-9._-]`, neither `.` nor `..`), followed by one or more components, none
/// empty, `.` or `..`, no control character, at most 400 bytes. `<home>` is the port's (the passwd
/// entry of the effective user), not `HOME` or `CLAUDE_CONFIG_DIR`; the string is compared, no
/// link is resolved; without a home nothing is admitted.
fn admitted(s: &impl System, path: &str) -> bool {
    let Some(home) = s.home() else {
        return false;
    };
    let Some(home) = home.to_str() else {
        return false;
    };
    if path.len() > 400 || path.chars().any(char::is_control) {
        return false;
    }
    let home = home.trim_end_matches('/');
    if ADMITTED_PREFIXES.iter().any(|rel| {
        let dir = format!("{home}/{rel}");
        path.strip_prefix(&dir).is_some_and(valid_rest)
    }) {
        return true;
    }
    let agy_accounts = format!("{home}/.agy-accounts/");
    let Some(after_accounts) = path.strip_prefix(&agy_accounts) else {
        return false;
    };
    let Some((account, under_account)) = after_accounts.split_once('/') else {
        return false;
    };
    if account.is_empty()
        || account == "."
        || account == ".."
        || !account
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    AGY_BRAIN_PREFIXES
        .iter()
        .any(|rel| under_account.strip_prefix(rel).is_some_and(valid_rest))
}
fn require_none(r: &Value, k: &str) -> Result<(), Failure> {
    r.get(k).map_or(Ok(()), |_| Err(bad(k)))
}
/// A route: aside with its reason, or to the subject of type `kind` (`intent`, `unit`, `finding`, or `host` as an
/// inherited route) with native key `key`.
enum Route {
    To { kind: &'static str, key: String },
    Aside(String),
}
/// Exactly one of `intent` (an intent's key), `aside` (a reason of 1 to 600 bytes), `unit` (a unit's
/// key) and `finding` (a finding's native key) of `v`.
fn route_of(v: &Value, at: &str) -> Result<Route, Failure> {
    let given: Vec<_> = ["intent", "aside", "unit", "finding"]
        .into_iter()
        .filter(|k| v.get(*k).is_some())
        .collect();
    let [way] = given[..] else {
        return Err(bad("route"));
    };
    let max = if way == "aside" { 600 } else { 512 };
    let value = sized(&v[way], &format!("{at}{way}"), max)?.to_owned();
    Ok(match way {
        "aside" => Route::Aside(value),
        "intent" => Route::To {
            kind: "intent",
            key: value,
        },
        "unit" => Route::To {
            kind: "unit",
            key: value,
        },
        _ => Route::To {
            kind: "finding",
            key: value,
        },
    })
}
/// The intent a route names exists and is open (R12; R17 for an inherited route).
fn check(s: &mut impl System, store: Option<&str>, route: &Route, f: &str) -> Result<(), Failure> {
    let Route::To {
        kind: "intent",
        key,
    } = route
    else {
        return Ok(());
    };
    let intent =
        at(store::get(s, store, "intent", key), f)?.ok_or_else(|| error("unknown_intent", f))?;
    match intent["status"].as_str() {
        Some("met" | "retired") => Err(error("intent_closed", f)),
        _ => Ok(()),
    }
}
fn apply_route(
    s: &mut impl System,
    store: Option<&str>,
    actor: &Actor,
    rid: &str,
    key: &str,
    route: &Route,
) -> Result<Applied, Failure> {
    let rid = format!("{rid}-route");
    at(
        match route {
            Route::To { kind, key: to } => {
                let subject =
                    store::subject_of(kind, to).ok_or_else(|| error("route_unknown", "route"))?;
                store::route_request(s, store, actor, rid, (key, subject))
            }
            Route::Aside(why) => store::set_request_aside(s, store, actor, rid, (key, why)),
        },
        "route",
    )
}
fn actor(r: &Value) -> Result<Actor<'_>, Failure> {
    let agent = shaped(r, "agent", 64, "._:-")?;
    let session = shaped(r, "session", 64, "._:-")?;
    Ok(Actor {
        agent,
        session,
        role: "lead",
    })
}
/// The route a request had: to its subject (a route written before version 24 names its intent, unit or
/// finding), aside with its reason, or none.
fn inherited(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
) -> Result<Option<Route>, Failure> {
    // The head only: `ont get` answers every observation of the request, which passes 1 MiB for a
    // request routed often.
    let superseded = vec![json!({"eq": ["status", "superseded"]})];
    let rows = at(store::search(s, store, "request", superseded), "supersedes")?;
    let old = rows.into_iter().find(|(k, _)| k == key);
    let (_, old) = old.ok_or_else(|| error("store_answer_unreadable", "supersedes"))?;
    let text = |k: &str| {
        old[k]
            .as_str()
            .or(old[k]["native_key"].as_str())
            .map(str::to_owned)
    };
    let held = |k: &str| text(k).ok_or_else(|| error("store_answer_unreadable", "supersedes"));
    let to = |kind: &'static str| held(kind).map(|key| Some(Route::To { kind, key }));
    Ok(match old["route"].as_str() {
        Some("unrouted") => None,
        Some("intent") => to("intent")?,
        Some("aside") => Some(Route::Aside(held("route_reason")?)),
        Some("unit") => to("unit")?,
        Some("finding") => to("finding")?,
        Some("subject") => {
            let kind = old["subject"]["object_type"].as_str().unwrap_or_default();
            let key = old["subject"]["native_key"].as_str().unwrap_or_default();
            let kind = ["intent", "unit", "finding", "host"]
                .into_iter()
                .find(|k| *k == kind);
            let kind = kind.ok_or_else(|| error("store_answer_unreadable", "supersedes"))?;
            Some(Route::To {
                kind,
                key: key.to_owned(),
            })
        }
        // Never read as unrouted (R24).
        _ => return Err(fail("route_unknown", "supersedes", old["route"].clone())),
    })
}
/// The head of the request `key` this call created, from `ont search` of the requests of its
/// `topic` and `said_at` (the head only: `ont get` answers every observation of an object, which
/// passes 1 MiB for a request routed often); no such row is `store_answer_unreadable`. Not filtered
/// by `session`: it is optional, and the engine answers a search filtered on an optional property
/// `qualified: false` once a scanned request lacks it.
fn read_back(
    s: &mut impl System,
    store: Option<&str>,
    (topic, said_at): (&str, &str),
    key: &str,
) -> Result<Value, Failure> {
    let eq = |k: &str, v: &str| json!({"eq": [k, v]});
    let all = vec![eq("topic", topic), eq("said_at", said_at)];
    let rows = at(store::search(s, store, "request", all), "request")?;
    let row = rows.into_iter().find(|(k, _)| k == key);
    Ok(row
        .ok_or_else(|| error("store_answer_unreadable", "request"))?
        .1)
}
/// The parameters of `record_request` and `supersede_request` but `request`.
fn params(
    w: &Words,
    (reading, kind, topic): (&str, &str, &str),
    session: &str,
    runtime: Option<&str>,
) -> Value {
    let mut p = json!({"words": w.text, "words_verified": w.verified, "truncated": w.truncated, "reading": reading,
        "kind": kind, "topic": topic, "said_at": w.said_at, "session": session});
    if let Some(record) = &w.record {
        p["record"] = json!(record);
    }
    if let Some(runtime) = runtime {
        p["runtime"] = json!(runtime);
    }
    p
}
/// `record`, and `supersede` of the current request `request`.
fn record(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
    done: &mut Option<String>,
) -> Result<Value, Failure> {
    let supersede = r["op"] == "supersede";
    only(
        r,
        &[RECORD, " request"][..1 + supersede as usize].concat(),
        "",
    )?;
    let rid = shaped(r, "request_id", 50, "._-")?;
    let actor = actor(r)?;
    let runtime = r
        .get("runtime")
        .map(|_| shaped(r, "runtime", 40, "._-"))
        .transpose()?;
    let topic = shaped(r, "topic", 120, "._:/-")?;
    let kind = r["kind"]
        .as_str()
        .filter(|k| KINDS.contains(k))
        .ok_or_else(|| bad("kind"))?;
    let reading = sized(&r["reading"], "reading", 1000)?;
    let old = supersede
        .then(|| sized(&r["request"], "request", 512))
        .transpose()?;
    let route = r
        .get("route")
        .map(|v| only(v, "intent aside unit finding", "route.").and_then(|_| route_of(v, "route.")))
        .transpose()?;
    let w = words(s, r)?;
    if let Some(route) = &route {
        check(s, store, route, "route.intent")?;
    }
    let mut p = params(&w, (reading, kind, topic), actor.session, runtime);
    let applied = match old {
        Some(old) => {
            p["request"] = id("request", old);
            at(
                store::supersede_request(s, store, &actor, format!("{rid}-supersede"), p),
                "supersede",
            )
            .map_err(|mut f| {
                store::note_superseded_current(s, store, &mut f, Some(old));
                f
            })?
        }
        None => at(
            store::record_request(s, store, &actor, format!("{rid}-record"), p),
            "record",
        )?,
    };
    let key = applied.created().and_then(|i| i["native_key"].as_str());
    let key = key
        .ok_or_else(|| error("store_answer_unreadable", "record"))?
        .to_owned();
    *done = Some(key.clone());
    let back = read_back(s, store, (topic, &w.said_at), &key)?;
    if back["words"].as_str() != Some(w.text.as_str()) {
        return Err(error("readback_differs", "words"));
    }
    let route = match (route, old) {
        (None, Some(old)) => {
            let route = inherited(s, store, old)?;
            // R17: the intent an inherited route names is checked as R12 does, after the supersede.
            if let Some(route) = &route {
                check(s, store, route, "route")?;
            }
            route
        }
        (route, _) => route,
    };
    let routed = match route {
        Some(route) => Some(apply_route(s, store, &actor, rid, &key, &route)?.outcome),
        None => None,
    };
    let mut answer = json!({"request": key, "record": applied.outcome, "route": routed,
        "words_bytes": w.text.len(), "words_verified": w.verified, "truncated": w.truncated});
    if let Some(old) = old {
        answer["supersedes"] = json!(old);
    }
    Ok(answer)
}
/// `route`: the request `request` to an intent or aside.
fn route(s: &mut impl System, store: Option<&str>, r: &Value) -> Result<Value, Failure> {
    only(
        r,
        "op request_id agent session request intent aside unit finding",
        "",
    )?;
    let rid = shaped(r, "request_id", 50, "._-")?;
    let actor = actor(r)?;
    let key = sized(&r["request"], "request", 512)?;
    let route = route_of(r, "")?;
    check(s, store, &route, "intent")?;
    let applied = apply_route(s, store, &actor, rid, key, &route).map_err(|mut f| {
        store::note_superseded_current(s, store, &mut f, Some(key));
        f
    })?;
    Ok(json!({"request": key, "route": applied.outcome}))
}
/// `aside`: set 1 to 200 current requests aside with one reason, continuing on per-key refusals.
fn bulk_aside(s: &mut impl System, store: Option<&str>, r: &Value) -> Result<(Value, u8), Failure> {
    only(r, "op request_id agent session requests reason", "")?;
    let rid = shaped(r, "request_id", 50, "._-")?;
    let actor = actor(r)?;
    let reason = sized(&r["reason"], "reason", 600)?;
    let raw = r["requests"].as_array().ok_or_else(|| bad("requests"))?;
    if raw.is_empty() {
        return Err(bad("requests"));
    }
    if raw.len() > 200 {
        return Err(fail(
            "invalid_input",
            "requests",
            json!({"count": raw.len(), "limit": 200}),
        ));
    }
    let mut keys = Vec::with_capacity(raw.len());
    for (i, item) in raw.iter().enumerate() {
        keys.push(sized(item, &format!("requests.{i}"), 512)?);
    }
    let mut results = Vec::with_capacity(keys.len());
    let mut status = 0u8;
    for (i, key) in keys.into_iter().enumerate() {
        let item_rid = format!("{rid}-{}", i + 1);
        let outcome = match store::set_request_aside(s, store, &actor, item_rid, (key, reason)) {
            Ok(applied) => {
                if applied.outcome != "applied" && applied.outcome != "already_applied" {
                    status = 2;
                }
                applied.outcome
            }
            Err(_) => {
                status = 2;
                "refused".to_owned()
            }
        };
        results.push(json!({"request": key, "outcome": outcome}));
    }
    Ok((json!({"results": results}), status))
}
/// `list`: the current requests of a topic, newest first, or the unrouted ones, oldest first.
fn list(s: &mut impl System, store: Option<&str>, r: &Value) -> Result<Value, Failure> {
    only(r, "op topic", "")?;
    let topic = r
        .get("topic")
        .map(|_| shaped(r, "topic", 120, "._:/-"))
        .transpose()?;
    let eq = |k: &str, v: &str| json!({"eq": [k, v]});
    let all = match topic {
        Some(t) => vec![eq("topic", t), eq("status", "current")],
        None => vec![eq("route", "unrouted"), eq("status", "current")],
    };
    let mut found = at(store::search(s, store, "request", all), "list")?;
    let order = |o: &Found| {
        (
            o.1["said_at"].as_str().unwrap_or_default().to_owned(),
            o.0.clone(),
        )
    };
    found.sort_by_key(order);
    if topic.is_some() {
        found.reverse();
    }
    let row = |(key, f): Found| {
        let aside = f["route"] == "aside";
        // A stored route `subject` is listed as the subject's type, its key in the member of that name.
        let subject = (f["route"] == "subject")
            .then(|| {
                (
                    f["subject"]["object_type"].as_str(),
                    &f["subject"]["native_key"],
                )
            })
            .and_then(|(t, k)| t.map(|t| (t, k)));
        let named = |member: &str| match subject {
            Some((t, k)) if t == member => k.clone(),
            Some(_) => Value::Null,
            None => f[member]["native_key"].clone(),
        };
        let route = subject.map_or_else(|| f["route"].clone(), |(t, _)| json!(t));
        json!({"request": key, "topic": f["topic"], "kind": f["kind"], "said_at": f["said_at"],
            "words_verified": f["words_verified"], "truncated": f["truncated"] == true, "route": route,
            "intent": named("intent"), "unit": named("unit"), "finding": named("finding"), "host": named("host"),
            "route_reason": if aside { f["route_reason"].clone() } else { Value::Null },
            "reading": f["reading"], "words": f["words"]})
    };
    Ok(json!({"requests": found.into_iter().map(row).collect::<Vec<_>>()}))
}
/// The lines of `list --text`: per request its first line, its reading and its words, then an empty line.
pub fn text(v: &Value) -> String {
    let mut out = String::new();
    for q in v["requests"].as_array().into_iter().flatten() {
        let g = |k: &str| q[k].as_str().unwrap_or_default();
        out.push_str(&format!("{} {} {}", g("said_at"), g("kind"), g("topic")));
        if q["words_verified"] != true {
            out.push_str(" [not verified]");
        }
        if q["truncated"] == true {
            out.push_str(" [truncated]");
        }
        out.push_str(&match g("route") {
            way @ ("intent" | "unit" | "finding" | "host") => format!(" -> {way} {}", g(way)),
            "aside" => format!(" -> aside ({})", g("route_reason")),
            other => format!(" -> {other}"),
        });
        out.push_str(&format!("\n{}\n{}\n\n", g("reading"), g("words")));
    }
    out
}
/// The actor of a hook apply: `agent` `hook`, `session`, claiming `lead`.
fn hook_actor(session: &str) -> Actor<'_> {
    Actor {
        agent: "hook",
        session,
        role: "lead",
    }
}
/// The reading the hook stores: no agent has read the message yet.
const HOOK_READING: &str =
    "Recorded by the hook of the CLI; kind and reading are not yet an agent's.";
/// The hook reading, with the masked name of the command that the record's line is marked with (R33).
fn hook_reading(command: Option<&str>) -> String {
    let Some(name) = command else {
        return HOOK_READING.to_owned();
    };
    let masked = mask_secrets(name);
    let mut n = masked.len().min(80);
    while !masked.is_char_boundary(n) {
        n -= 1;
    }
    let name = &masked[..n];
    format!("{HOOK_READING} Command: {name}.")
}
/// The sentence of the hook's line when `prompt`, or the text after its first token when it has the
/// form of a slash command, begins with a stop (R35), else empty: a hint for the agent, which reads the
/// whole message; the stored kind stays `order`.
fn stop_hint(prompt: &str) -> &'static str {
    let words = slash_command(prompt)
        .map_or(prompt, |(_, w)| w)
        .trim_start();
    let korean = ["멈춰", "중단", "중지", "그만", "스톱"]
        .iter()
        .any(|w| words.starts_with(w))
        && !["중단원", "그만큼"].iter().any(|w| words.starts_with(w));
    let english = words
        .get(..4)
        .is_some_and(|w| w.eq_ignore_ascii_case("stop") || w.eq_ignore_ascii_case("halt"))
        && !words[4..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if korean || english {
        " Its words begin with a stop: if it is one, end the effects first and supersede it with kind stop."
    } else {
        ""
    }
}
/// A hook's input (R26): one object with a string `hook_event_name` (Claude Code) or
/// `hookEventName` (Antigravity) and no `op`.
pub fn is_hook(r: &Value) -> bool {
    r.get("op").is_none()
        && (r.get("hook_event_name").is_some_and(Value::is_string)
            || r.get("hookEventName").is_some_and(Value::is_string))
}
/// The hook form (R26 to R31, R36): `(stdout, stderr)`. It never ends as a refusal.
pub fn hook_with_notice(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
) -> (Option<String>, Option<String>) {
    if s.environment()
        .iter()
        .any(|(k, v)| k == "AP_REQUEST_SKIP" && v == "1")
    {
        return (None, None);
    }
    if let Some(event) = r["hook_event_name"].as_str() {
        return match event {
            "UserPromptSubmit" => prompt_hook(s, store, r),
            "Stop" => (stop_hook(s, store, r), None),
            _ => (None, None),
        };
    }
    let Some(event) = r["hookEventName"].as_str() else {
        return (None, None);
    };
    let out = match event {
        "PreInvocation" => Some(agy_prompt_hook(s, store, r)),
        "Stop" => Some(agy_stop_hook(s, store, r)),
        _ => None,
    };
    (out, None)
}
/// The hook form (R26 to R31): the stdout text it prints, or none. It never ends as a refusal.
pub fn hook(s: &mut impl System, store: Option<&str>, r: &Value) -> Option<String> {
    hook_with_notice(s, store, r).0
}
/// Wraps a notice string into Antigravity's `PreInvocation` `injectSteps` JSON output.
fn agy_inject_notice(message: &str) -> String {
    json!({"injectSteps": [{"systemMessage": {"systemMessage": message}}]}).to_string()
}
/// Antigravity `PreInvocation` (R30): records `lastUserInput` once per `(conversationId, lastUserInput)`
/// (or per verified `(conversationId, at, lastUserInput)`), returning `{}` on skip or deduplication.
fn agy_prompt_hook(s: &mut impl System, store: Option<&str>, r: &Value) -> String {
    let path = r["transcriptPath"].as_str().filter(|p| admitted(s, p));
    let stop = stop_hint(r["lastUserInput"].as_str().unwrap_or_default());
    match agy_prompt_recorded(s, store, r, path) {
        Ok(None) => "{}".to_owned(),
        Ok(Some((key, Some(at)))) => {
            let path_json = serde_json::to_string(path.unwrap_or_default()).unwrap_or_default();
            agy_inject_notice(&format!(
                "ap request: recorded {key} (verified, unrouted) by the hook. Do not record this message again: \
                 route it (op route, request {key}), or supersede it with your kind and reading and \
                 \"words_from\":{{\"record\":{path_json},\"at\":\"{at}\"}}.{stop}"
            ))
        }
        Ok(Some((key, None))) => agy_inject_notice(&format!(
            "ap request: recorded {key} (unverified, unrouted) by the hook. Do not record this message again: \
             route it (op route, request {key}), or supersede it with your kind and reading.{stop}"
        )),
        Err(code) => {
            let record = path.map_or(String::new(), |p| format!("; its session record is {p}"));
            agy_inject_notice(&format!(
                "ap request: not recorded by the hook ({code}). If this message is the user's, record it \
                 with ap request{record}."
            ))
        }
    }
}
/// Records an Antigravity `PreInvocation` user input: `Ok(None)` when skipped or deduplicated,
/// `Ok(Some((key, verified_at)))` when newly recorded, `Err(code)` on failure.
/// Tail-reads at most `256 KiB` first (`R38`), checks `<at>`-scoped `seen.json` before `from_record`
/// or `store::action_applied`, falls back to sibling `transcript_full.jsonl` when truncated (`R37`),
/// and skips full read only when tail has zero `USER_INPUT` lines and the active-turn hint matches.
fn agy_prompt_recorded(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
    path: Option<&str>,
) -> Result<Option<(String, Option<String>)>, String> {
    let Some(prompt) = r["lastUserInput"].as_str().filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    let bare = slash_command(prompt).is_some_and(|(_, words)| words.is_empty());
    if envelope(prompt) || lead_message(prompt) || bare {
        return Ok(None);
    }
    let session =
        shaped(r, "conversationId", 64, "._:-").map_err(|_| "invalid_input".to_owned())?;
    let store_scope = &digest(store.unwrap_or("default").as_bytes())[..12];
    let cache_path = seen_cache_path(s);
    let turn_hint_key = format!(
        "{store_scope}:turn:{session}:{}",
        &digest(prompt.as_bytes())[..16]
    );

    enum Match {
        CacheHit,
        Verified { at: String, record: String },
        Unverified,
    }

    let matched = match path {
        None => Match::Unverified,
        Some(p) => {
            let mut result: Option<Match> = None;
            let (tail_res, mut try_full) = match s.read_tail(p, AGY_TAIL_BYTES) {
                Ok((tail_bytes, is_full)) => (Some((tail_bytes, is_full)), !is_full),
                Err(_) => (None, false),
            };
            let mut saw_truncated = false;
            let mut trunc_after_match = false;
            let mut fallback_untrunc: Option<(String, String)> = None;
            if let Some((tail_bytes, is_full)) = tail_res {
                let slice = complete_tail_slice(&tail_bytes, is_full);
                let scan = agy_prompt_line_scan(slice, prompt);
                saw_truncated = scan.saw_truncated;
                trunc_after_match = scan.trunc_after_match;
                if let Some(at) = scan.found_at {
                    if !scan.trunc_after_match && (is_full || scan.has_older_line) {
                        let rid = format!(
                            "hook-{}",
                            &digest(format!("agy\n{session}\n{at}\n{prompt}").as_bytes())[..40]
                        );
                        let cache_key = format!("{store_scope}:{rid}-record");
                        if let Some(ref cp) = cache_path
                            && seen_cache_contains(cp, &cache_key)
                        {
                            result = Some(Match::CacheHit);
                        } else {
                            match from_record(slice, &at) {
                                Ok(w) if w == prompt => {
                                    result = Some(Match::Verified {
                                        at,
                                        record: p.to_owned(),
                                    });
                                }
                                Ok(_) if is_full => return Err("words_not_found".to_owned()),
                                Err(f) if is_full => return Err(f.code.to_owned()),
                                _ => {
                                    try_full = true;
                                }
                            }
                        }
                    } else if scan.trunc_after_match {
                        // A newer USER_INPUT in the tail had truncated content: check
                        // transcript_full.jsonl first, keeping this match only if sibling misses.
                        fallback_untrunc = Some((at, p.to_owned()));
                    } else {
                        try_full = true;
                    }
                } else if !is_full
                    && !slice.is_empty()
                    && !scan.saw_truncated
                    && scan.ui_count == 0
                    && let Some(ref cp) = cache_path
                    && seen_cache_contains(cp, &turn_hint_key)
                {
                    result = Some(Match::CacheHit);
                }
            }
            if result.is_none()
                && try_full
                && !trunc_after_match
                && let Ok(full_bytes) = s.read(p)
            {
                let scan = agy_prompt_line_scan(&full_bytes, prompt);
                saw_truncated |= scan.saw_truncated;
                trunc_after_match = scan.trunc_after_match;
                if let Some(at) = scan.found_at {
                    if !scan.trunc_after_match {
                        let rid = format!(
                            "hook-{}",
                            &digest(format!("agy\n{session}\n{at}\n{prompt}").as_bytes())[..40]
                        );
                        let cache_key = format!("{store_scope}:{rid}-record");
                        if let Some(ref cp) = cache_path
                            && seen_cache_contains(cp, &cache_key)
                        {
                            result = Some(Match::CacheHit);
                        } else {
                            match from_record(&full_bytes, &at) {
                                Ok(w) if w == prompt => {
                                    result = Some(Match::Verified {
                                        at,
                                        record: p.to_owned(),
                                    });
                                }
                                Ok(_) => return Err("words_not_found".to_owned()),
                                Err(f) => return Err(f.code.to_owned()),
                            }
                        }
                    } else {
                        fallback_untrunc = Some((at, p.to_owned()));
                    }
                }
            }
            if result.is_none()
                && saw_truncated
                && let Some(sib) = admitted_sibling_full(s, p)
            {
                let sib_match = match s.read_tail(&sib, AGY_TAIL_BYTES) {
                    Ok((sb, s_full)) => {
                        let s_slice = complete_tail_slice(&sb, s_full);
                        let s_scan = agy_prompt_line_scan(s_slice, prompt);
                        match s_scan.found_at {
                            Some(at) if s_full || s_scan.has_older_line => {
                                Some((s_slice.to_vec(), at))
                            }
                            _ if !s_full => s.read(&sib).ok().and_then(|fb| {
                                let fs = agy_prompt_line_scan(&fb, prompt);
                                fs.found_at.map(|a| (fb, a))
                            }),
                            _ => None,
                        }
                    }
                    Err(_) => None,
                };
                if let Some((sib_bytes, at)) = sib_match {
                    let rid = format!(
                        "hook-{}",
                        &digest(format!("agy\n{session}\n{at}\n{prompt}").as_bytes())[..40]
                    );
                    let cache_key = format!("{store_scope}:{rid}-record");
                    if let Some(ref cp) = cache_path
                        && seen_cache_contains(cp, &cache_key)
                    {
                        result = Some(Match::CacheHit);
                    } else {
                        match from_record(&sib_bytes, &at) {
                            Ok(w) if w == prompt => {
                                result = Some(Match::Verified { at, record: sib });
                            }
                            Ok(_) => return Err("words_not_found".to_owned()),
                            Err(f) => return Err(f.code.to_owned()),
                        }
                    }
                }
            }
            if result.is_none()
                && trunc_after_match
                && let Some((at, rec)) = fallback_untrunc
            {
                let rid = format!(
                    "hook-{}",
                    &digest(format!("agy\n{session}\n{at}\n{prompt}").as_bytes())[..40]
                );
                let cache_key = format!("{store_scope}:{rid}-record");
                if let Some(ref cp) = cache_path
                    && seen_cache_contains(cp, &cache_key)
                {
                    result = Some(Match::CacheHit);
                } else {
                    result = Some(Match::Verified { at, record: rec });
                }
            }
            result.unwrap_or(Match::Unverified)
        }
    };

    let (verified, at, rid, record_path) = match matched {
        Match::CacheHit => return Ok(None),
        Match::Verified { at, record } => {
            let rid = format!(
                "hook-{}",
                &digest(format!("agy\n{session}\n{at}\n{prompt}").as_bytes())[..40]
            );
            (true, at, rid, Some(record))
        }
        Match::Unverified => {
            let secs = s
                .wall()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let at = crate::watch::utc(secs)[..19].to_owned();
            let rid = format!(
                "hook-{}",
                &digest(format!("agy\n{session}\n{prompt}").as_bytes())[..40]
            );
            (false, at, rid, None)
        }
    };
    let (text, truncated) = bound(prompt.to_owned());
    let w = Words {
        text,
        verified,
        truncated,
        record: record_path,
        said_at: format!("{at}Z"),
    };
    let topic = agy_hook_topic(s, r);
    let p = params(&w, (HOOK_READING, "order", &topic), session, Some("agy"));
    let actor = Actor {
        agent: "hook",
        session,
        role: "lead",
    };
    let apply_rid = format!("{rid}-record");
    let cache_key = format!("{store_scope}:{apply_rid}");
    let record_seen = |cp: &Path, said_at: &str| {
        seen_cache_record_many(cp, &[(&cache_key, said_at), (&turn_hint_key, said_at)]);
    };
    // PreInvocation-only verified `rid` fast-path BEFORE `store::action_applied`
    // (avoids PG17 seq scan on repeated fires). Unverified `rid`s are NEVER cached.
    if verified
        && let Some(ref cp) = cache_path
        && seen_cache_contains(cp, &cache_key)
    {
        return Ok(None);
    }
    // Check action_log before calling record_request so repeated PreInvocation fires for the same
    // (conversationId, lastUserInput) do not emit request_id_reused refusals when said_at advances.
    if matches!(
        store::action_applied(s, store, "ap", actor.agent, &apply_rid, "record_request"),
        Ok(true)
    ) {
        if verified && let Some(ref cp) = cache_path {
            record_seen(cp, &w.said_at);
        }
        return Ok(None);
    }
    let applied = match store::record_request(s, store, &actor, apply_rid.clone(), p) {
        Ok(a) => a,
        Err(f) => {
            let code = store::code(&f);
            // Concurrent race: same (conversationId, lastUserInput) committed after the log check.
            if code == "request_id_reused" {
                if verified && let Some(ref cp) = cache_path {
                    record_seen(cp, &w.said_at);
                }
                return Ok(None);
            }
            return Err(code);
        }
    };
    if verified
        && matches!(applied.outcome.as_str(), "applied" | "already_applied")
        && let Some(ref cp) = cache_path
    {
        record_seen(cp, &w.said_at);
    }
    if applied.outcome != "applied" {
        // Deduplicated: already recorded on an earlier invocation of this turn.
        return Ok(None);
    }
    let key = applied
        .created()
        .and_then(|i| i["native_key"].as_str())
        .ok_or_else(|| "store_answer_unreadable".to_owned())?
        .to_owned();
    let back = read_back(s, store, (&topic, &w.said_at), &key).map_err(|f| store::code(&f))?;
    if back["words"].as_str() != Some(w.text.as_str()) {
        return Err("readback_differs".to_owned());
    }
    Ok(Some((key, verified.then_some(at))))
}
struct AgyTailScan {
    found_at: Option<String>,
    saw_truncated: bool,
    trunc_after_match: bool,
    ui_count: usize,
    has_older_line: bool,
}
/// Scans `bytes` for Antigravity `USER_INPUT` lines (`R37`, `R38`). Lines whose
/// `truncated_fields` contains `"content"` are never matched and flag `trunc_after_match` when
/// they appear after the last untruncated match so `transcript_full.jsonl` is checked first.
fn agy_prompt_line_scan(bytes: &[u8], prompt: &str) -> AgyTailScan {
    let mut found = None;
    let mut saw_truncated = false;
    let mut trunc_after_match = false;
    let mut ui_count = 0usize;
    let mut has_older_line = false;
    let mut seen_complete_line = false;
    for line in bytes.split(|b| *b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if v["type"] == "USER_INPUT" && (v["source"].is_null() || v["source"] == "USER_EXPLICIT") {
            ui_count += 1;
            if is_content_truncated(&v) {
                saw_truncated = true;
                trunc_after_match = true;
                seen_complete_line = true;
                continue;
            }
            if v["content"].as_str().map(unwrap_agy_user_request) == Some(prompt) {
                found = Some(v["created_at"].clone());
                trunc_after_match = false;
                has_older_line = seen_complete_line;
            }
        }
        seen_complete_line = true;
    }
    let found_at = found.and_then(|time| {
        let s = time.as_str()?.as_bytes().get(..19)?;
        std::str::from_utf8(s)
            .ok()
            .filter(|a| utc(a, false))
            .map(str::to_owned)
    });
    AgyTailScan {
        found_at,
        saw_truncated,
        trunc_after_match,
        ui_count,
        has_older_line,
    }
}
/// The second (`YYYY-MM-DDTHH:MM:SS`) of the last `USER_INPUT` line in an Antigravity
/// `transcript.jsonl` whose `content` equals `prompt` and is not truncated (`R37`).
#[cfg(test)]
fn agy_prompt_line(bytes: &[u8], prompt: &str) -> Option<String> {
    agy_prompt_line_scan(bytes, prompt).found_at
}
/// The topic of an Antigravity hook request: `cwd`, else first entry of `workspacePaths`, else `hook`.
fn agy_hook_topic(s: &impl System, r: &Value) -> String {
    if r["cwd"].as_str().is_some() {
        return hook_topic(s, r);
    }
    if let Some(ws) = r["workspacePaths"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(Value::as_str)
    {
        return hook_topic(s, &json!({"cwd": ws}));
    }
    "hook".to_owned()
}
/// Hook request search via `store::search_every_filtered` (one 5 s attempt per page, up to 1,000).
/// Callers put `eq("session", ...)` first in `all` because the engine narrows candidates by the
/// first equality leaf only (`engine/crates/ont/src/search.rs`, `candidate_condition`); putting
/// `session` last scans every session's heads and refuses with `result_too_large` at 10,000.
/// Unqualified answers stay accepted so an unknown value still does not stop settling across
/// sessions (an absent optional `session` on Ontology-owned `request` is null, not unqualified,
/// per `engine/specs/ont/read-sql.md` R11); a request missing from one waits for the next call.
fn hook_search(
    s: &mut impl System,
    store: Option<&str>,
    all: Vec<Value>,
) -> Result<Vec<Found>, Failure> {
    store::search_every_filtered(s, store, "request", Some(json!({"all": all})), None)
        .map(|(rows, _)| rows)
}
/// Antigravity `Stop` (R30): upgrades current unverified hook records of `conversationId` when
/// their `USER_INPUT` line is now in `transcriptPath`, then advises with
/// `{"decision":"allow","reason":...}` when unrouted requests exist; `{}` when `continuationActive`
/// is true, none exist, or on error.
fn agy_stop_hook(s: &mut impl System, store: Option<&str>, r: &Value) -> String {
    if r["continuationActive"] == true {
        return "{}".to_owned();
    }
    let Some(session) = r["conversationId"].as_str().filter(|id| !id.is_empty()) else {
        return "{}".to_owned();
    };
    let Ok((replaced, broke_busy)) = upgrade_unverified_hook_records(
        s,
        store,
        Settle {
            session,
            path: r["transcriptPath"].as_str(),
            claude: false,
            skip: None,
            limit: Some(STOP_SETTLE_BUDGET),
            max_records: Some(STOP_SETTLE_MAX_RECORDS),
            stop_mode: true,
            preloaded: None,
        },
    ) else {
        return "{}".to_owned();
    };
    let lost: Vec<&str> = replaced
        .iter()
        .filter(|x| x.route_lost)
        .map(|x| x.new.as_str())
        .collect();
    if broke_busy {
        if lost.is_empty() {
            return "{}".to_owned();
        }
        let reason = format!(
            "ap request: route lost on {} during Stop settle: route it again.",
            lost.join(", ")
        );
        return json!({"decision": "allow", "reason": reason}).to_string();
    }
    let eq = |k: &str, v: &str| json!({"eq": [k, v]});
    let all = vec![
        eq("session", session),
        eq("route", "unrouted"),
        eq("status", "current"),
    ];
    let mut found = match hook_search(s, store, all) {
        Ok(rows) => rows,
        Err(_) if lost.is_empty() => return "{}".to_owned(),
        Err(_) => vec![],
    };
    found.retain(|(_, f)| f["session"] == session);
    if found.is_empty() && lost.is_empty() {
        return "{}".to_owned();
    }
    let mut parts = vec![];
    if !found.is_empty() {
        found.sort_by_key(|o| {
            (
                o.1["said_at"].as_str().unwrap_or_default().to_owned(),
                o.0.clone(),
            )
        });
        let keys: Vec<&str> = found.iter().take(5).map(|o| o.0.as_str()).collect();
        parts.push(format!(
            "ap request: {} unrouted request(s) of this session: {}. Route each (op route) or set it aside.",
            found.len(),
            keys.join(", ")
        ));
    }
    if !lost.is_empty() {
        parts.push(format!(
            "ap request: route lost on {} during Stop settle: route it again.",
            lost.join(", ")
        ));
    }
    json!({"decision": "allow", "reason": parts.join(" ")}).to_string()
}
/// `UserPromptSubmit` (R27, R36): the prompt recorded, verified or not, followed by the owner's
/// standing rules when present and not already pasted (R36), nothing for an envelope prompt or a
/// message of the general Lead (`ORCH`), or why it is not recorded.
fn prompt_hook(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
) -> (Option<String>, Option<String>) {
    let path = r["transcript_path"].as_str().filter(|p| admitted(s, p));
    let prompt = r["prompt"].as_str().unwrap_or_default();
    let stop = stop_hint(prompt);
    match prompt_recorded(s, store, r, path) {
        Ok(None) => (None, None),
        Ok(Some((key, at, settled))) => {
            let mut line = match at {
                Some(at) => {
                    let path = serde_json::to_string(path.unwrap_or_default()).unwrap_or_default();
                    format!(
                        "ap request: recorded {key} (verified, unrouted) by the hook. Do not record this message again: \
                         route it (op route, request {key}), or supersede it with your kind and reading and \
                         \"words_from\":{{\"record\":{path},\"at\":\"{at}\"}}.{stop}"
                    )
                }
                None => format!(
                    "ap request: recorded {key} (unverified, unrouted) by the hook. Do not record this message again: \
                     route it (op route, request {key}), or supersede it with your kind and reading.{stop}"
                ),
            };
            if !settled.is_empty() {
                let pairs: Vec<String> = settled
                    .into_iter()
                    .map(|s| {
                        if s.route_lost {
                            format!("{} -> {} (route lost: route it again)", s.old, s.new)
                        } else {
                            format!("{} -> {}", s.old, s.new)
                        }
                    })
                    .collect();
                line.push_str(&format!("\nap request: settled {}.", pairs.join(", ")));
            }
            match standing_rules_for(s, prompt) {
                (Some(rules), warn) => (Some(format!("{line}\n{rules}")), warn),
                (None, warn) => (Some(line), warn),
            }
        }
        Err(code) => {
            let record = path.map_or(String::new(), |p| format!("; its session record is {p}"));
            (
                Some(format!(
                    "ap request: not recorded by the hook ({code}). If this message is the user's, record it \
                     with ap request{record}."
                )),
                None,
            )
        }
    }
}
/// The first token and the rest of a prompt that has the form of a slash command, which a path of one
/// component has too (R33): the token (up to the first ASCII whitespace byte) is `/` and one or more
/// bytes of ASCII letters, digits, `_`, `:` or `-`; the rest is without the whitespace at both ends.
fn slash_command(prompt: &str) -> Option<(&str, &str)> {
    let end = prompt
        .bytes()
        .position(|b| b.is_ascii_whitespace())
        .unwrap_or(prompt.len());
    let (name, words) = prompt.split_at(end);
    let token = name.as_bytes();
    (token.len() > 1
        && token[0] == b'/'
        && token[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"_:-".contains(b)))
    .then(|| (name, words.trim()))
}
/// `Ok(None)` for a silent envelope skip, `Ok(Some((key, verified_at, settled)))` when recorded (None:
/// unverified at the port's wall second), or `Err(code)` for `not recorded`.
#[allow(
    clippy::type_complexity,
    reason = "internal return carries (key, optional verified timestamp, settled replacements)"
)]
fn prompt_recorded(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
    path: Option<&str>,
) -> Result<Option<(String, Option<String>, Vec<Settled>)>, String> {
    let invalid = || "invalid_input".to_owned();
    let session = shaped(r, "session_id", 64, "._:-").map_err(|_| invalid())?;
    let path = path.ok_or_else(invalid)?;
    let prompt = r["prompt"]
        .as_str()
        .filter(|p| !p.is_empty())
        .ok_or_else(invalid)?;
    let not_found = || "words_not_found".to_owned();
    // The skip rules come before any file read or call to the store.
    if envelope(prompt) || lead_message(prompt) {
        return Ok(None);
    }
    let command = slash_command(prompt);
    let bare = command.is_some_and(|(_, words)| words.is_empty());
    if r.get("agent_id").is_some_and(|a| !a.is_null()) || bare {
        return Err(not_found());
    }
    let (bytes, line, verified_words) = match s.read(path) {
        Ok(bytes) => {
            let (line, words_res) = prompt_line_and_verify(&bytes, prompt);
            (Some(bytes), line, words_res)
        }
        Err(_) => (None, None, None),
    };
    // Only a line marked as a command takes the name off the words (R33).
    let marked = matches!(line, Some((_, true)));
    let (name, words) = match command {
        Some((name, words)) if marked => (Some(name), words),
        _ => (None, prompt),
    };
    let (verified, at) = match (line, verified_words) {
        (Some((at, _)), Some(Ok(w))) if w == words => (true, at),
        (Some((_, _)), Some(Ok(_))) => return Err(not_found()),
        (Some((_, _)), Some(Err(f))) => return Err(f.code.to_owned()),
        (Some((at, _)), None) => {
            if let Some(bytes) = bytes.as_deref() {
                match from_record(bytes, &at) {
                    Ok(w) if w == words => {}
                    Ok(_) => return Err(not_found()),
                    Err(f) => return Err(f.code.to_owned()),
                }
            }
            (true, at)
        }
        _ => {
            let secs = s
                .wall()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            (false, crate::watch::utc(secs)[..19].to_owned())
        }
    };
    let (text, truncated) = bound(words.to_owned());
    let w = Words {
        text,
        verified,
        truncated,
        record: verified.then(|| path.to_owned()),
        said_at: format!("{at}Z"),
    };
    let topic = hook_topic(s, r);
    let reading = hook_reading(name);
    let p = params(&w, (&reading, "order", &topic), session, Some("claude"));
    let rid = format!(
        "hook-{}",
        &digest(format!("{session}\n{at}").as_bytes())[..40]
    );
    let actor = hook_actor(session);
    let failed = |f: Failure| store::code(&f);
    let applied =
        store::record_request(s, store, &actor, format!("{rid}-record"), p).map_err(failed)?;
    if applied.outcome != "applied" {
        // A request that already exists is an earlier message's with the same text (or, unverified, a
        // second prompt of the same words in the same second).
        return Err(not_found());
    }
    let key = applied.created().and_then(|i| i["native_key"].as_str());
    let key = key
        .ok_or_else(|| "store_answer_unreadable".to_owned())?
        .to_owned();
    let back = read_back(s, store, (&topic, &w.said_at), &key).map_err(failed)?;
    if back["words"].as_str() != Some(w.text.as_str()) {
        return Err("readback_differs".to_owned());
    }
    let settled = upgrade_unverified_hook_records(
        s,
        store,
        Settle {
            session,
            path: Some(path),
            claude: true,
            skip: Some(&key),
            limit: Some(PROMPT_SETTLE_BUDGET),
            max_records: None,
            stop_mode: false,
            preloaded: bytes.as_deref(),
        },
    )
    .map(|(v, _)| v)
    .unwrap_or_default();
    Ok(Some((key, verified.then_some(at), settled)))
}
/// Single-pass scan for Claude `UserPromptSubmit` (`R38`): locates the prompt's line (matching
/// `prompt_line`) AND collects the R7 (a)-(c) entries in the same pass so `from_record` does not
/// re-parse the transcript a second time.
#[allow(
    clippy::type_complexity,
    reason = "single-pass scan returns optional matched line alongside optional verified words"
)]
fn prompt_line_and_verify(
    bytes: &[u8],
    prompt: &str,
) -> (Option<(String, bool)>, Option<Result<String, Failure>>) {
    let command = slash_command(prompt);
    let is_prompt = |(name, words): (Option<&str>, &str)| match name {
        Some(name) => command == Some((name, words)),
        None => words == prompt,
    };
    let mut found: Option<(Value, bool)> = None;
    let mut answered = false;
    let mut commands: Vec<(String, String, String)> = vec![];
    let mut entries: Vec<(String, bool, String)> = vec![];
    for line in bytes.split(|b| *b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let flagged = |k: &str| v[k] == true;
        if v["type"].as_str() == Some("assistant") && !flagged("isSidechain") {
            answered = true;
            continue;
        }
        if ["isMeta", "isCompactSummary", "isSidechain"]
            .into_iter()
            .any(flagged)
        {
            continue;
        }
        let (time_val, said, by_user, agy_user, allow_list) = match v["type"].as_str() {
            Some("user") => {
                let origin_human = v["origin"]["kind"] == "human";
                if origin_human
                    && let Some(said) = v["message"]["content"].as_str().map(line_said)
                    && is_prompt(said)
                {
                    found = Some((v["timestamp"].clone(), said.0.is_some()));
                    answered = false;
                }
                let human = v["origin"].is_null() || origin_human;
                let row = v["rowSource"].as_str();
                if !human || matches!(row, Some("harness" | "local" | "hook")) {
                    continue;
                }
                (
                    &v["timestamp"],
                    &v["message"]["content"],
                    true,
                    false,
                    origin_human,
                )
            }
            Some("queue-operation") if v["operation"] == "enqueue" => {
                (&v["timestamp"], &v["content"], false, false, false)
            }
            Some("attachment")
                if v["attachment"]["type"] == "queued_command"
                    && v["attachment"]["origin"]["kind"] == "human" =>
            {
                (
                    &v["timestamp"],
                    &v["attachment"]["prompt"],
                    false,
                    false,
                    true,
                )
            }
            Some("USER_INPUT") if v["source"].is_null() || v["source"] == "USER_EXPLICIT" => {
                if is_content_truncated(&v) {
                    continue;
                }
                (&v["created_at"], &v["content"], true, true, false)
            }
            _ => continue,
        };
        let (Some(time), Some(w)) = (time_val.as_str(), said_text(said, allow_list)) else {
            continue;
        };
        let Some((name, w)) = user_said(w, by_user, agy_user) else {
            continue;
        };
        if let Some(n) = name {
            commands.push((time.to_owned(), n.to_owned(), w.to_owned()));
        }
        entries.push((time.to_owned(), name.is_none() && !by_user, w.to_owned()));
    }
    let Some((time, marked)) = found.filter(|_| !answered) else {
        return (None, None);
    };
    let Some(at) = time
        .as_str()
        .and_then(|s| s.as_bytes().get(..19))
        .and_then(|b| std::str::from_utf8(b).ok())
        .filter(|a| utc(a, false))
    else {
        return (None, None);
    };
    let matched_cmds: Vec<(&str, &str)> = commands
        .iter()
        .filter(|(t, _, _)| t.starts_with(at))
        .map(|(_, n, w)| (n.as_str(), w.as_str()))
        .collect();
    let mut distinct: Vec<String> = vec![];
    for (t, queued, w) in entries {
        if !t.starts_with(at) {
            continue;
        }
        if queued
            && slash_command(&w).is_some_and(|(n, args)| {
                matched_cmds.iter().any(|(cn, cw)| *cn == n && *cw == args)
            })
        {
            continue;
        }
        if !distinct.iter().any(|f| f == &w) {
            distinct.push(w);
        }
    }
    let verified = match distinct.len() {
        1 => Ok(distinct.remove(0)),
        0 => Err(fail("words_not_found", "words_from", json!(0))),
        n => Err(fail("words_ambiguous", "words_from", json!(n))),
    };
    (Some((at.to_owned(), marked)), Some(verified))
}
/// The topic of a hook's request: the first component of `cwd` below the work root, else its last
/// component, each byte outside the topic set as `-`, at most 120 bytes; `hook` when that is empty.
fn hook_topic(s: &impl System, r: &Value) -> String {
    let Some(cwd) = r["cwd"].as_str().map(std::path::Path::new) else {
        return "hook".to_owned();
    };
    let root = s.work_root();
    let below = cwd
        .strip_prefix(&root)
        .ok()
        .and_then(|rest| match rest.components().next()? {
            std::path::Component::Normal(c) => Some(c),
            _ => None,
        });
    let name = below.or_else(|| cwd.file_name()).unwrap_or_default();
    let keep = |c: u8| c.is_ascii_alphanumeric() || b"._:/-".contains(&c);
    let mut topic: String = (name.as_encoded_bytes().iter())
        .map(|c| if keep(*c) { *c as char } else { '-' })
        .collect();
    topic.truncate(120);
    if topic.is_empty() {
        "hook".to_owned()
    } else {
        topic
    }
}
/// Extracts the route of an existing request head so a Stop upgrade can carry it over.
/// Returns `Err(())` for an unknown or malformed route so the caller skips superseding it.
fn route_from_fields(old: &Value) -> Result<Option<Route>, ()> {
    let text = |k: &str| {
        old[k]
            .as_str()
            .or(old[k]["native_key"].as_str())
            .map(str::to_owned)
    };
    match old["route"].as_str() {
        Some("unrouted") => Ok(None),
        Some("intent") => text("intent")
            .map(|key| {
                Some(Route::To {
                    kind: "intent",
                    key,
                })
            })
            .ok_or(()),
        Some("aside") => text("route_reason")
            .map(|why| Some(Route::Aside(why)))
            .ok_or(()),
        Some("unit") => text("unit")
            .map(|key| Some(Route::To { kind: "unit", key }))
            .ok_or(()),
        Some("finding") => text("finding")
            .map(|key| {
                Some(Route::To {
                    kind: "finding",
                    key,
                })
            })
            .ok_or(()),
        Some("subject") => {
            let kind = old["subject"]["object_type"].as_str().unwrap_or_default();
            let key = old["subject"]["native_key"].as_str().unwrap_or_default();
            let kind = ["intent", "unit", "finding", "host"]
                .into_iter()
                .find(|k| *k == kind)
                .ok_or(())?;
            if key.is_empty() {
                return Err(());
            }
            Ok(Some(Route::To {
                kind,
                key: key.to_owned(),
            }))
        }
        _ => Err(()),
    }
}
/// Whether the stored prompt `(stored, truncated)`, masked and bounded, is the command `name` with
/// `words`: its name, whitespace and the words (R28, R33).
fn is_command(stored: &str, truncated: bool, name: &str, words: &str) -> bool {
    let (name, words) = (mask_secrets(name), mask_secrets(words));
    let Some(after) = stored
        .strip_prefix(&name)
        .filter(|r| r.starts_with(|c: char| c.is_ascii_whitespace()))
    else {
        return false;
    };
    let rest = after.trim_start();
    let ws = &after[..after.len() - rest.len()];
    let same = if truncated {
        !rest.is_empty() && words.starts_with(rest)
    } else {
        rest.trim_end() == words
    };
    same && bound(format!("{name}{ws}{words}")).1 == truncated
}
/// Reason written when settling sets an unverified hook request aside as a session timer prompt.
const TIMER_ASIDE_REASON: &str = "a timer of the session, not the user";
/// The first 19 bytes of `time` as Unix seconds when formatted `YYYY-MM-DDTHH:MM:SS...`.
fn record_epoch(time: &Value) -> Option<u64> {
    let at = time
        .as_str()?
        .as_bytes()
        .get(..19)
        .and_then(|b| std::str::from_utf8(b).ok())?;
    if utc(at, false) {
        crate::watch::epoch(&format!("{at}Z"))
    } else {
        None
    }
}
struct ParsedRecord {
    owner: Vec<(Option<String>, String)>,
    timers: Vec<(u64, String)>,
    saw_truncated: bool,
}
/// Whether a timer line (`type` `user`, `isMeta` true, not `isSidechain`, `origin` absent, null or
/// not `human`, `turnOrigin` `scheduled`, not a peer envelope) at or after `said_at` less 5 seconds
/// equals `(words, truncated)` once bounded (R11).
fn is_timer(timers: &[(u64, String)], words: &str, truncated: bool, said_at: &str) -> bool {
    let Some(req_secs) = crate::watch::epoch(said_at) else {
        return false;
    };
    let earliest = req_secs.saturating_sub(5);
    timers.iter().any(|(line_secs, w)| {
        *line_secs >= earliest && {
            let (text, cut) = bound(w.clone());
            text == words && cut == truncated
        }
    })
}
/// User lines of a session record (R7 (a) to (c) for Claude Code, else (d)) and, for Claude Code,
/// timer lines (`type` `user`, `isMeta` true, not `isSidechain`, `origin` absent, null or not
/// `human`, `turnOrigin` `scheduled`) with valid timestamps,
/// parsed once per settling so each unverified request checks them without re-parsing the file.
fn parsed_record_lines(bytes: &[u8], claude: bool) -> ParsedRecord {
    let mut owner = vec![];
    let mut timers = vec![];
    let mut saw_truncated = false;
    for line in bytes.split(|b| *b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if claude
            && v["type"] == "user"
            && v["turnOrigin"] == "scheduled"
            && v["isMeta"] == true
            && v["origin"]["kind"] != "human"
        {
            if v["isSidechain"] != true
                && let Some(w) = v["message"]["content"].as_str()
                && !peer(w)
                && let Some(secs) = record_epoch(&v["timestamp"])
            {
                timers.push((secs, w.to_owned()));
            }
            continue;
        }
        if ["isMeta", "isCompactSummary", "isSidechain"]
            .iter()
            .any(|k| v[*k] == true)
        {
            continue;
        }
        let (time, said, by_user, allow_list) = if claude {
            match v["type"].as_str() {
                Some("user") => {
                    let origin_human = v["origin"]["kind"] == "human";
                    let human = v["origin"].is_null() || origin_human;
                    let row = v["rowSource"].as_str();
                    if !human || matches!(row, Some("harness" | "local" | "hook")) {
                        continue;
                    }
                    (
                        &v["timestamp"],
                        &v["message"]["content"],
                        true,
                        origin_human,
                    )
                }
                Some("queue-operation") if v["operation"] == "enqueue" => {
                    (&v["timestamp"], &v["content"], false, false)
                }
                Some("attachment")
                    if v["attachment"]["type"] == "queued_command"
                        && v["attachment"]["origin"]["kind"] == "human" =>
                {
                    (&v["timestamp"], &v["attachment"]["prompt"], false, true)
                }
                _ => continue,
            }
        } else {
            match v["type"].as_str() {
                Some("USER_INPUT") if v["source"].is_null() || v["source"] == "USER_EXPLICIT" => {
                    if is_content_truncated(&v) {
                        saw_truncated = true;
                        continue;
                    }
                    (&v["created_at"], &v["content"], true, false)
                }
                _ => continue,
            }
        };
        let (Some(w), Some(_)) = (said_text(said, allow_list), record_epoch(time)) else {
            continue;
        };
        let Some((name, w)) = user_said(w, by_user, !claude) else {
            continue;
        };
        owner.push((name.map(str::to_owned), w.to_owned()));
    }
    ParsedRecord {
        owner,
        timers,
        saw_truncated,
    }
}
/// What `Stop` stores for the unverified prompt `(words, truncated)` when the parsed session
/// record lines hold its line (R28): the words and whether they are cut, and the name when a line
/// is marked as that command, which goes before any other line.
fn settled(
    lines: &[(Option<String>, String)],
    words: &str,
    truncated: bool,
) -> Option<(String, bool, Option<String>)> {
    let mut whole: Option<(String, bool, &str)> = None;
    for (name, w) in lines {
        if let Some(name) = name {
            if is_command(words, truncated, name, w) {
                let (text, cut) = bound(w.clone());
                return Some((text, cut, Some(name.clone())));
            }
        } else if whole.is_none() {
            let (text, cut) = bound(w.clone());
            if text == words && cut == truncated {
                whole = Some((text, cut, w));
            }
        }
    }
    if let Some((_, _, raw)) = whole {
        // When a prompt was cut only by trailing whitespace, the unmarked copy still holds it.
        for (name, w) in lines {
            if let Some(name) = name
                && let Some(after) = raw.strip_prefix(name.as_str())
                && after.starts_with(|c: char| c.is_ascii_whitespace())
                && after.trim() == w
            {
                let (text, cut) = bound(w.clone());
                return Some((text, cut, Some(name.clone())));
            }
        }
    }
    whole.map(|(text, cut, _)| (text, cut, None))
}
struct Settled {
    old: String,
    new: String,
    route_lost: bool,
}
struct Settle<'a> {
    session: &'a str,
    path: Option<&'a str>,
    claude: bool,
    skip: Option<&'a str>,
    limit: Option<Duration>,
    max_records: Option<usize>,
    stop_mode: bool,
    preloaded: Option<&'a [u8]>,
}
/// True when `f` is `store_busy` or a call timeout (`R39` immediate fail-open break).
fn is_busy_or_timeout(f: &Failure) -> bool {
    store::code(f) == "store_busy" || (f.code == "process_failed" && f.detail["cause"] == "timeout")
}
/// Single-attempt short-timeout apply for `Stop` hook settling (`R39`).
fn apply_short(
    s: &mut impl System,
    store: Option<&str>,
    actor: &Actor<'_>,
    action: &str,
    request_id: String,
    parameters: Value,
) -> Result<Applied, Failure> {
    let body = store::body(actor, action, request_id, parameters);
    let v = store::call_in(
        s,
        store,
        &["action", "apply", "--client", "ap"],
        &body,
        (0, STOP_STORE_TIMEOUT_MS),
    )?;
    let r = &v["result"];
    let outcome = r["outcome"]
        .as_str()
        .filter(|o| matches!(*o, "applied" | "already_applied"))
        .ok_or_else(|| error("store_answer_unreadable", "apply"))?;
    let edits = r["edits"].as_array().cloned().unwrap_or_default();
    Ok(Applied {
        outcome: outcome.to_owned(),
        edits,
    })
}
/// Single-attempt short-timeout read-back for `Stop` hook settling (`R39`).
fn read_back_short(
    s: &mut impl System,
    store: Option<&str>,
    (topic, said_at): (&str, &str),
    key: &str,
) -> Result<Value, Failure> {
    let eq = |k: &str, v: &str| json!({"eq": [k, v]});
    let q = json!({
        "object_type": "request",
        "where": {"all": [eq("topic", topic), eq("said_at", said_at)]},
        "limit": store::BULK_PAGE,
    });
    let v = store::call_in(s, store, &["search"], &q, (0, STOP_STORE_TIMEOUT_MS))?;
    let r = &v["result"];
    if r["basis"]["qualified"] != true {
        return Err(fail(
            "store_answer_unqualified",
            "request",
            r["basis"].clone(),
        ));
    }
    for o in r["objects"]
        .as_array()
        .ok_or_else(|| error("store_answer_unreadable", "request"))?
    {
        if o["id"]["native_key"].as_str() == Some(key)
            && let Some(fields) = o["head"]["fields"].as_object()
        {
            return Ok(store::values(fields));
        }
    }
    Err(error("store_answer_unreadable", "request"))
}
/// Re-reads the admitted session record (unless `preloaded`) and supersedes each current
/// unverified hook record of `session` (except `skip`, if given) whose user line is now present
/// in the record with a verified one (the words that line settles, same `said_at`, carrying over
/// any existing route). Returns `(replaced, broke_busy_or_timeout)`.
fn upgrade_unverified_hook_records(
    s: &mut impl System,
    store: Option<&str>,
    cfg: Settle<'_>,
) -> Result<(Vec<Settled>, bool), ()> {
    let Settle {
        session,
        path,
        claude,
        skip,
        limit,
        max_records,
        stop_mode,
        preloaded,
    } = cfg;
    let Some(path) = path.filter(|p| admitted(s, p)) else {
        return Ok((vec![], false));
    };
    let started = limit.map(|_| s.now());
    let all = vec![
        json!({"eq": ["session", session]}),
        json!({"eq": ["status", "current"]}),
        json!({"eq": ["words_verified", false]}),
    ];
    let mut unverified = hook_search(s, store, all).map_err(|_| ())?;
    unverified.retain(|(k, f)| {
        f["session"] == session && f["reading"] == HOOK_READING && Some(k.as_str()) != skip
    });
    if unverified.is_empty() {
        return Ok((vec![], false));
    }
    let parsed = match preloaded {
        Some(bytes) => parsed_record_lines(bytes, claude),
        None => {
            let Ok(bytes) = s.read(path) else {
                return Ok((vec![], false));
            };
            parsed_record_lines(&bytes, claude)
        }
    };
    let mut sibling_cache: Option<Option<(String, ParsedRecord)>> = None;
    unverified.sort_by_key(|o| {
        (
            o.1["said_at"].as_str().unwrap_or_default().to_owned(),
            o.0.clone(),
        )
    });
    let actor = hook_actor(session);
    let mut replaced = vec![];
    let mut processed = 0usize;
    let mut broke_busy = false;
    for (old_key, f) in unverified {
        if let Some(cap) = max_records
            && processed >= cap
        {
            break;
        }
        if let (Some(started), Some(limit)) = (started, limit)
            && s.now().saturating_duration_since(started) >= limit
        {
            break;
        }
        let (Some(words), Some(said_at), Some(topic), Some(kind)) = (
            f["words"].as_str().filter(|w| !w.is_empty()),
            f["said_at"].as_str().filter(|t| utc(t, true)),
            f["topic"].as_str().filter(|t| !t.is_empty()),
            f["kind"].as_str().filter(|k| KINDS.contains(k)),
        ) else {
            continue;
        };
        let truncated = f["truncated"] == true;
        let Ok(route) = route_from_fields(&f) else {
            continue;
        };
        let rid_base = format!(
            "hook-v-{}",
            &digest(format!("{session}\n{old_key}").as_bytes())[..32]
        );
        let (matched, used_record) = match settled(&parsed.owner, words, truncated) {
            Some(m) => (Some(m), path.to_owned()),
            None if !claude && parsed.saw_truncated => {
                let sib = sibling_cache.get_or_insert_with(|| {
                    let sib_path = admitted_sibling_full(s, path)?;
                    let sib_bytes = s.read(&sib_path).ok()?;
                    Some((sib_path, parsed_record_lines(&sib_bytes, false)))
                });
                match sib {
                    Some((sib_path, sib_parsed)) => (
                        settled(&sib_parsed.owner, words, truncated),
                        sib_path.clone(),
                    ),
                    None => (None, path.to_owned()),
                }
            }
            None => (None, path.to_owned()),
        };
        let Some((text, truncated, command)) = matched else {
            if claude && route.is_none() && is_timer(&parsed.timers, words, truncated, said_at) {
                processed += 1;
                let res = if stop_mode {
                    apply_short(
                        s,
                        store,
                        &actor,
                        "set_request_aside",
                        format!("{rid_base}-aside"),
                        json!({"request": id("request", &old_key), "reason": TIMER_ASIDE_REASON}),
                    )
                } else {
                    store::set_request_aside(
                        s,
                        store,
                        &actor,
                        format!("{rid_base}-aside"),
                        (&old_key, TIMER_ASIDE_REASON),
                    )
                };
                if let Err(ref err) = res
                    && stop_mode
                    && is_busy_or_timeout(err)
                {
                    broke_busy = true;
                    break;
                }
            }
            continue;
        };
        let w = Words {
            text,
            verified: true,
            truncated,
            record: Some(used_record),
            said_at: said_at.to_owned(),
        };
        let runtime = f["runtime"].as_str();
        let reading = hook_reading(command.as_deref());
        let mut p = params(&w, (&reading, kind, topic), session, runtime);
        p["request"] = id("request", &old_key);
        processed += 1;
        let sup_res = if stop_mode {
            apply_short(
                s,
                store,
                &actor,
                "supersede_request",
                format!("{rid_base}-sup"),
                p,
            )
        } else {
            store::supersede_request(s, store, &actor, format!("{rid_base}-sup"), p)
        };
        let applied = match sup_res {
            Ok(a) => a,
            Err(ref err) if stop_mode && is_busy_or_timeout(err) => {
                broke_busy = true;
                break;
            }
            Err(_) => continue,
        };
        let Some(new_key) = applied
            .created()
            .and_then(|i| i["native_key"].as_str())
            .map(str::to_owned)
        else {
            continue;
        };
        let mut route_lost = route.is_some();
        let back_res = if stop_mode {
            read_back_short(s, store, (topic, said_at), &new_key)
        } else {
            read_back(s, store, (topic, said_at), &new_key)
        };
        if stop_mode
            && let Err(ref err) = back_res
            && is_busy_or_timeout(err)
        {
            if applied.outcome == "applied" {
                replaced.push(Settled {
                    old: old_key,
                    new: new_key,
                    route_lost: route.is_some(),
                });
            }
            broke_busy = true;
            break;
        }
        if let Ok(back) = back_res
            && back["words"].as_str() == Some(w.text.as_str())
        {
            let over_budget = stop_mode
                && matches!((started, limit), (Some(st), Some(lim)) if s.now().saturating_duration_since(st) >= lim);
            route_lost = match route {
                Some(_) if over_budget => true,
                Some(route) if stop_mode => {
                    let r_res = match &route {
                        Route::To { kind, key: to } => match store::subject_of(kind, to) {
                            Some(_) => apply_short(
                                s,
                                store,
                                &actor,
                                "route_request",
                                format!("{rid_base}-route"),
                                json!({"request": id("request", &new_key), "subject": id(kind, to)}),
                            ),
                            None => Err(error("route_unknown", "route")),
                        },
                        Route::Aside(why) => apply_short(
                            s,
                            store,
                            &actor,
                            "set_request_aside",
                            format!("{rid_base}-route"),
                            json!({"request": id("request", &new_key), "reason": why}),
                        ),
                    };
                    if let Err(ref err) = r_res
                        && is_busy_or_timeout(err)
                    {
                        if applied.outcome == "applied" {
                            replaced.push(Settled {
                                old: old_key,
                                new: new_key,
                                route_lost: true,
                            });
                        }
                        broke_busy = true;
                        break;
                    }
                    r_res.is_err()
                }
                Some(route) => apply_route(s, store, &actor, &rid_base, &new_key, &route).is_err(),
                None => false,
            };
        }
        if applied.outcome == "applied" {
            replaced.push(Settled {
                old: old_key,
                new: new_key,
                route_lost,
            });
        }
    }
    Ok((replaced, broke_busy))
}
/// `Stop` (R28, R39): upgrades up to 5 current unverified hook records of the session within 5s,
/// then advises without blocking on any current unrouted requests; nothing on failure or busy.
fn stop_hook(s: &mut impl System, store: Option<&str>, r: &Value) -> Option<String> {
    if r["stop_hook_active"] == true {
        return None;
    }
    let session = r["session_id"].as_str()?;
    let (replaced, broke_busy) = upgrade_unverified_hook_records(
        s,
        store,
        Settle {
            session,
            path: r["transcript_path"].as_str(),
            claude: true,
            skip: None,
            limit: Some(STOP_SETTLE_BUDGET),
            max_records: Some(STOP_SETTLE_MAX_RECORDS),
            stop_mode: true,
            preloaded: None,
        },
    )
    .ok()?;
    let lost: Vec<&str> = replaced
        .iter()
        .filter(|x| x.route_lost)
        .map(|x| x.new.as_str())
        .collect();
    if broke_busy {
        return (!lost.is_empty()).then(|| {
            json!({
                "systemMessage": format!(
                    "ap request: route lost on {} during Stop settle: route it again.",
                    lost.join(", ")
                )
            })
            .to_string()
        });
    }
    let eq = |k: &str, v: &str| json!({"eq": [k, v]});
    let all = vec![
        eq("session", session),
        eq("route", "unrouted"),
        eq("status", "current"),
    ];
    let mut found: Vec<Found> = match hook_search(s, store, all) {
        Ok(rows) => rows,
        Err(_) if lost.is_empty() => return None,
        Err(_) => vec![],
    };
    found.retain(|(_, f)| f["session"] == session);
    if found.is_empty() && lost.is_empty() {
        return None;
    }
    let mut parts = vec![];
    if !found.is_empty() {
        found.sort_by_key(|o| {
            (
                o.1["said_at"].as_str().unwrap_or_default().to_owned(),
                o.0.clone(),
            )
        });
        let keys: Vec<&str> = found.iter().take(5).map(|o| o.0.as_str()).collect();
        parts.push(format!(
            "ap request: {} unrouted request(s) of this session: {}. Route each (op route) or set it aside.",
            found.len(),
            keys.join(", ")
        ));
    }
    if !lost.is_empty() {
        parts.push(format!(
            "ap request: route lost on {} during Stop settle: route it again.",
            lost.join(", ")
        ));
    }
    Some(json!({"systemMessage": parts.join(" ")}).to_string())
}
fn run(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
    done: &mut Option<String>,
) -> Result<(Value, u8), Failure> {
    if !r.is_object() {
        return Err(bad("stdin"));
    }
    match r["op"].as_str() {
        Some("record" | "supersede") => record(s, store, r, done).map(|v| (v, 0)),
        Some("route") => route(s, store, r).map(|v| (v, 0)),
        Some("list") => list(s, store, r).map(|v| (v, 0)),
        Some("aside") => bulk_aside(s, store, r),
        _ => Err(bad("op")),
    }
}
fn refusal(f: Failure, done: Option<String>) -> Refusal {
    let code = store::code(&f);
    let after = done.as_ref().map(|_| match code.as_str() {
        "route_unknown" => "supersede",
        _ => "record",
    });
    Refusal {
        code,
        field: f.field,
        detail: f.detail,
        after,
        request: done,
    }
}
/// The call: the answer with its exit status, or the refusal with how far the call went.
pub fn execute_status(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
) -> Result<(Value, u8), Refusal> {
    let mut done = None;
    run(s, store, r, &mut done).map_err(|f| refusal(f, done))
}
/// The call: the answer, or the refusal with how far the call went.
pub fn execute(s: &mut impl System, store: Option<&str>, r: &Value) -> Result<Value, Refusal> {
    execute_status(s, store, r).map(|(v, _)| v)
}
pub fn cli(argv: &[OsString]) -> ExitCode {
    let called = store::input(argv, "list").map_err(|f| refusal(f, None));
    // The hook form (R29, R36): status 0, nothing on standard error except R36's missing-rules line.
    if let Ok((store, _, r)) = &called
        && is_hook(r)
    {
        let (line, warning) = hook_with_notice(&mut Host, store.as_deref(), r);
        if let Some(w) = warning {
            let _ = writeln!(std::io::stderr(), "{w}");
        }
        let written = line.map_or(Ok(()), |l| writeln!(std::io::stdout(), "{l}"));
        return ExitCode::from(if written.is_ok() { 0 } else { 4 });
    }
    let result = called.and_then(|(store, text, r)| {
        let (v, status) = execute_status(&mut Host, store.as_deref(), &r)?;
        let out = if text {
            self::text(&v)
        } else {
            format!("{v}\n")
        };
        Ok((out, status))
    });
    let (written, status) = match result {
        Ok((out, status)) => (std::io::stdout().write_all(out.as_bytes()), status),
        Err(e) => {
            let v = refusal_json(&e);
            (crate::host::say_refusal(v), 2)
        }
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}

#[cfg(test)]
mod w16_seen_cache_tests {
    use super::*;
    use crate::host::{Answer, Reply};

    #[test]
    fn seen_cache_permissions_dedupe_and_fifo_cap_512() {
        let base = std::env::temp_dir().join(format!("w16-seen-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).unwrap();
        let hook_dir = base.join("request-hook");
        let cache = hook_dir.join("seen.json");

        for i in 1..=513 {
            seen_cache_record(
                &cache,
                &format!("hook-rid-{i}-record"),
                "2026-12-20T04:00:00Z",
            );
        }
        // Shared parent dir permissions MUST stay untouched (M6).
        let base_mode = std::fs::metadata(&base).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            base_mode, 0o755,
            "parent state_dir mode must not be modified"
        );
        let hook_mode = std::fs::metadata(&hook_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(hook_mode, 0o700, "request-hook subdir must be 0o700");
        let file_mode = std::fs::metadata(&cache).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "seen.json must be 0o600");
        let lock_mode = std::fs::metadata(cache.with_extension("json.lock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(lock_mode, 0o600, "seen.json.lock must be 0o600");

        let entries = load_seen_entries(&cache);
        assert_eq!(entries.len(), SEEN_CACHE_CAP);
        assert!(
            !seen_cache_contains(&cache, "hook-rid-1-record"),
            "oldest entry must be evicted"
        );
        assert!(seen_cache_contains(&cache, "hook-rid-2-record"));
        assert!(seen_cache_contains(&cache, "hook-rid-513-record"));

        // Re-inserting an existing rid deduplicates without growing beyond 512.
        seen_cache_record(&cache, "hook-rid-513-record", "2026-12-20T04:01:00Z");
        assert_eq!(load_seen_entries(&cache).len(), SEEN_CACHE_CAP);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn seen_cache_contended_lock_fails_open() {
        let base = std::env::temp_dir().join(format!("w16-seen-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let hook_dir = base.join("request-hook");
        std::fs::create_dir_all(&hook_dir).unwrap();
        let cache = hook_dir.join("seen.json");
        let lock_path = cache.with_extension("json.lock");
        let lock_file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&lock_path)
            .unwrap();
        rustix::fs::flock(&lock_file, rustix::fs::FlockOperation::LockExclusive).unwrap();
        let t0 = Instant::now();
        seen_cache_record(&cache, "hook-contended-record", "2026-12-20T04:00:00Z");
        assert!(t0.elapsed() >= SEEN_LOCK_BUDGET);
        assert!(!seen_cache_contains(&cache, "hook-contended-record"));
        let _ = rustix::fs::flock(&lock_file, rustix::fs::FlockOperation::Unlock);
        let _ = std::fs::remove_dir_all(&base);
    }

    struct HookFake {
        cache: PathBuf,
        transcript: PathBuf,
        home: PathBuf,
        store_calls: Vec<Vec<String>>,
    }

    impl System for HookFake {
        fn call(&mut self, _program: &str, args: &[String], _input: &Value, _ms: u64) -> Answer {
            self.store_calls.push(args.to_vec());
            let body = if args.first().map(String::as_str) == Some("log") {
                json!({"status": "ok", "result": {"entries": [], "basis": {"qualified": true}}})
            } else {
                json!({
                    "status": "ok",
                    "result": {
                        "outcome": "applied",
                        "edits": [{"kind": "create", "object": {"object_type": "request", "native_key": "act-rq-1"}}]
                    }
                })
            };
            let bytes = serde_json::to_vec(&body).unwrap();
            Ok(Reply {
                success: true,
                exit: Some(0),
                stdout: bytes.clone(),
                bytes,
            })
        }
        fn environment(&self) -> Vec<(String, String)> {
            vec![(SEEN_CACHE_ENV.to_owned(), self.cache.display().to_string())]
        }
        fn home(&self) -> Option<PathBuf> {
            Some(self.home.clone())
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            if path == self.transcript.to_str().unwrap_or_default() {
                return std::fs::read(&self.transcript);
            }
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        }
    }

    #[test]
    fn verified_pre_invocation_short_circuits_and_repeated_prompt_gets_distinct_rids() {
        let base = std::env::temp_dir().join(format!("w16-seen-hook-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let tdir = home.join(".gemini/antigravity-cli/brain/s1/.system_generated/logs");
        std::fs::create_dir_all(&tdir).unwrap();
        let transcript = tdir.join("transcript.jsonl");
        let cache = base.join("request-hook/seen.json");

        // Turn 1: "계속" at T1
        let line1 = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","content":"<USER_REQUEST>\n계속\n</USER_REQUEST>","created_at":"2026-12-20T04:00:01Z"});
        std::fs::write(&transcript, format!("{line1}\n")).unwrap();
        let mut f = HookFake {
            cache: cache.clone(),
            transcript: transcript.clone(),
            home: home.clone(),
            store_calls: vec![],
        };
        let req = json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv-1",
            "lastUserInput": "계속",
            "transcriptPath": transcript.to_str().unwrap(),
            "cwd": "/tmp",
        });
        let rid1 = format!(
            "hook-{}-record",
            &digest(b"agy\nconv-1\n2026-12-20T04:00:01\n\xea\xb3\x84\xec\x86\x8d")[..40]
        );
        // Simulate verified cache hit for turn 1 (store-scoped key) -> zero store calls, byte-identical "{}"
        let scope = &digest(b"default")[..12];
        seen_cache_record(&cache, &format!("{scope}:{rid1}"), "2026-12-20T04:00:01Z");
        let out_hit = hook(&mut f, None, &req);
        assert_eq!(out_hit.as_deref(), Some("{}"));
        assert!(
            f.store_calls.is_empty(),
            "cache hit must not call store: {:?}",
            f.store_calls
        );

        // Missing parent dir test (M6): parent must NOT get mode 0o700; only leaf `request-hook` does.
        let fresh_parent = base.join("fresh-state-dir");
        let fresh_cache = fresh_parent.join("request-hook/seen.json");
        seen_cache_record(&fresh_cache, "k-fresh", "2026-12-20T04:00:00Z");
        let p_mode = std::fs::metadata(&fresh_parent)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_ne!(
            p_mode, 0o700,
            "newly created parent state_dir must NOT be forced to 0o700"
        );
        let l_mode = std::fs::metadata(fresh_parent.join("request-hook"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(l_mode, 0o700, "leaf request-hook subdir must be 0o700");

        // Turn 2: identical prompt "계속" at T2 yields a DISTINCT verified rid -> calls store!
        let line2 = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","content":"<USER_REQUEST>\n계속\n</USER_REQUEST>","created_at":"2026-12-20T04:02:00Z"});
        std::fs::write(&transcript, format!("{line1}\n{line2}\n")).unwrap();
        let rid2 = format!(
            "hook-{}-record",
            &digest(b"agy\nconv-1\n2026-12-20T04:02:00\n\xea\xb3\x84\xec\x86\x8d")[..40]
        );
        assert_ne!(rid1, rid2);
        let _ = hook(&mut f, None, &req);
        assert!(
            !f.store_calls.is_empty(),
            "repeated prompt with newer USER_INPUT timestamp must NOT be short-circuited"
        );
        // Positive test: verified `applied` turn 2 MUST now be stored under `<scope>:<rid2>`.
        assert!(
            seen_cache_contains(&cache, &format!("{scope}:{rid2}")),
            "verified applied rid2 must be recorded in seen cache"
        );
        let entries_before_unv = load_seen_entries(&cache).len();

        // Unverified request (missing transcript line) is NEVER cached (checked WITH store scope!).
        let unverified_rid = format!(
            "hook-{}-record",
            &digest(b"agy\nconv-1\nunseen-prompt")[..40]
        );
        f.store_calls.clear();
        let req_unv = json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv-1",
            "lastUserInput": "unseen-prompt",
            "transcriptPath": transcript.to_str().unwrap(),
            "cwd": "/tmp",
        });
        let _ = hook(&mut f, None, &req_unv);
        assert!(
            !seen_cache_contains(&cache, &format!("{scope}:{unverified_rid}")),
            "unverified PreInvocation rid must NEVER be cached"
        );
        assert_eq!(
            load_seen_entries(&cache).len(),
            entries_before_unv,
            "unverified PreInvocation must not add any entry to seen cache"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    fn wrap_fields(v: Value) -> Value {
        let Value::Object(map) = v else { return v };
        Value::Object(
            map.into_iter()
                .map(|(k, val)| (k, json!({"kind": "value", "value": val})))
                .collect(),
        )
    }

    // spec: specs/ap/request.md#R37
    #[test]
    fn r37_unwrap_trailing_metadata_preserves_inner_closing_tag_and_rejects_truncated() {
        // (a) Trailing ADDITIONAL_METADATA and USER_SETTINGS_CHANGE unwrap cleanly.
        let with_meta = "<USER_REQUEST>\n진행해\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\n<SKILL>x</SKILL>\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\ny\n</USER_SETTINGS_CHANGE>";
        assert_eq!(unwrap_agy_user_request(with_meta), "진행해");

        // (b) Literal </USER_REQUEST> inside user body stays intact (rightmost strip).
        let nested = "<USER_REQUEST>\nexplain </USER_REQUEST> here\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\ntime\n</ADDITIONAL_METADATA>";
        assert_eq!(
            unwrap_agy_user_request(nested),
            "explain </USER_REQUEST> here"
        );

        // (c) truncated_fields: ["content"] rejected in all 3 readers, falls back to sibling transcript_full.jsonl.
        let base = std::env::temp_dir().join(format!("r37-trunc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let tdir = home.join(".gemini/antigravity-cli/brain/s37/.system_generated/logs");
        std::fs::create_dir_all(&tdir).unwrap();
        let transcript = tdir.join("transcript.jsonl");
        let full = tdir.join("transcript_full.jsonl");
        let cache = base.join("request-hook/seen.json");
        let trunc_line = json!({
            "type": "USER_INPUT",
            "source": "USER_EXPLICIT",
            "content": "<USER_REQUEST>\nlong prompt\n</USER_REQUEST>\n<ADDITIONAL_METADATA>m</ADDITIONAL_METADATA>",
            "created_at": "2026-12-29T01:00:00Z",
            "truncated_fields": ["content"]
        });
        let full_line = json!({
            "type": "USER_INPUT",
            "source": "USER_EXPLICIT",
            "content": "<USER_REQUEST>\nlong prompt\n</USER_REQUEST>\n<ADDITIONAL_METADATA>m</ADDITIONAL_METADATA>",
            "created_at": "2026-12-29T01:00:00Z"
        });
        std::fs::write(&transcript, format!("{trunc_line}\n")).unwrap();
        std::fs::write(&full, format!("{full_line}\n")).unwrap();

        assert_eq!(
            agy_prompt_line(&std::fs::read(&transcript).unwrap(), "long prompt"),
            None
        );
        assert!(from_record(&std::fs::read(&transcript).unwrap(), "2026-12-29T01:00:00").is_err());
        assert!(
            parsed_record_lines(&std::fs::read(&transcript).unwrap(), false)
                .owner
                .is_empty()
        );

        struct FullFake {
            cache: PathBuf,
            home: PathBuf,
            recorded: Vec<Value>,
        }
        impl System for FullFake {
            fn call(&mut self, _program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
                let body = if args.first().map(String::as_str) == Some("log") {
                    json!({"status":"ok","result":{"rows":[],"withheld":0,"continuation":null}})
                } else if args.first().map(String::as_str) == Some("search") {
                    let obj = wrap_fields(self.recorded.last().cloned().unwrap_or(json!({})));
                    json!({"status":"ok","result":{"basis":{"qualified":true},"continuation":null,"objects":[{"id":{"object_type":"request","native_key":"act-rq-37"},"head":{"fields":obj}}]}})
                } else {
                    self.recorded.push(input["parameters"].clone());
                    json!({"status":"ok","result":{"outcome":"applied","edits":[{"change":"initial","id":{"object_type":"request","native_key":"act-rq-37"}}]}})
                };
                let bytes = serde_json::to_vec(&body).unwrap();
                Ok(Reply {
                    success: true,
                    exit: Some(0),
                    stdout: bytes.clone(),
                    bytes,
                })
            }
            fn environment(&self) -> Vec<(String, String)> {
                vec![(SEEN_CACHE_ENV.to_owned(), self.cache.display().to_string())]
            }
            fn home(&self) -> Option<PathBuf> {
                Some(self.home.clone())
            }
        }
        let mut fake = FullFake {
            cache,
            home: home.clone(),
            recorded: vec![],
        };
        let req = json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv-37",
            "lastUserInput": "long prompt",
            "transcriptPath": transcript.to_str().unwrap(),
            "cwd": "/tmp",
        });
        let out = hook(&mut fake, None, &req).unwrap();
        assert!(out.contains("(verified, unrouted)"), "{out}");
        assert_eq!(fake.recorded[0]["record"], full.to_str().unwrap());

        // (d) Symlinked sibling degrades cleanly without following it.
        let _ = std::fs::remove_file(&full);
        let outside = base.join("outside.jsonl");
        std::fs::write(&outside, format!("{full_line}\n")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &full).unwrap();
        fake.recorded.clear();
        let req_sym = json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv-37-sym",
            "lastUserInput": "long prompt",
            "transcriptPath": transcript.to_str().unwrap(),
            "cwd": "/tmp",
        });
        let out_sym = hook(&mut fake, None, &req_sym).unwrap();
        assert!(out_sym.contains("(unverified, unrouted)"), "{out_sym}");

        // (e) Newer truncated Turn-2 after untruncated Turn-1 checks transcript_full.jsonl first.
        let _ = std::fs::remove_file(&full);
        let t1 = json!({
            "type": "USER_INPUT",
            "source": "USER_EXPLICIT",
            "content": "<USER_REQUEST>\ncontinue\n</USER_REQUEST>\n<ADDITIONAL_METADATA>m</ADDITIONAL_METADATA>",
            "created_at": "2026-12-29T01:00:01Z"
        });
        let t2_trunc = json!({
            "type": "USER_INPUT",
            "source": "USER_EXPLICIT",
            "content": "<USER_REQUEST>\ncontinue\n</USER_REQUEST>\n<ADDITIONAL_METADATA>m</ADDITIONAL_METADATA>",
            "created_at": "2026-12-29T01:05:00Z",
            "truncated_fields": ["content"]
        });
        let t2_full = json!({
            "type": "USER_INPUT",
            "source": "USER_EXPLICIT",
            "content": "<USER_REQUEST>\ncontinue\n</USER_REQUEST>\n<ADDITIONAL_METADATA>m</ADDITIONAL_METADATA>",
            "created_at": "2026-12-29T01:05:00Z"
        });
        std::fs::write(&transcript, format!("{t1}\n{t2_trunc}\n")).unwrap();
        std::fs::write(&full, format!("{t1}\n{t2_full}\n")).unwrap();
        fake.recorded.clear();
        let req_t2 = json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv-37-t2",
            "lastUserInput": "continue",
            "transcriptPath": transcript.to_str().unwrap(),
            "cwd": "/tmp",
        });
        let out_t2 = hook(&mut fake, None, &req_t2).unwrap();
        assert!(out_t2.contains("(verified, unrouted)"), "{out_t2}");
        assert_eq!(fake.recorded[0]["said_at"], "2026-12-29T01:05:00Z");
        assert_eq!(fake.recorded[0]["record"], full.to_str().unwrap());
        let _ = std::fs::remove_dir_all(&base);
    }

    // spec: specs/ap/request.md#R38
    #[test]
    fn r38_tail_read_skips_full_read_and_never_drops_turn2_repeat() {
        let base = std::env::temp_dir().join(format!("r38-tail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let tdir = home.join(".gemini/antigravity-cli/brain/s38/.system_generated/logs");
        std::fs::create_dir_all(&tdir).unwrap();
        let transcript = tdir.join("transcript.jsonl");
        let cache = base.join("request-hook/seen.json");

        // Write > 512 KiB filler + matching USER_INPUT in the last 4 KiB.
        let filler_line = format!(
            "{}\n",
            json!({"type":"PLANNER_RESPONSE","content":"x".repeat(2048),"created_at":"2026-12-29T00:00:00Z"})
        );
        let mut buf = filler_line.repeat(300); // ~630 KiB
        let turn1 = json!({
            "type": "USER_INPUT",
            "source": "USER_EXPLICIT",
            "content": "<USER_REQUEST>\n진행해\n</USER_REQUEST>\n<ADDITIONAL_METADATA>m</ADDITIONAL_METADATA>",
            "created_at": "2026-12-29T01:00:01Z"
        });
        buf.push_str(&format!("{turn1}\n"));
        std::fs::write(&transcript, &buf).unwrap();

        struct TailFake {
            cache: PathBuf,
            home: PathBuf,
            full_reads: std::cell::Cell<usize>,
            tail_reads: std::cell::Cell<usize>,
            log_calls: usize,
            apply_calls: usize,
            last_params: Value,
        }
        impl System for TailFake {
            fn call(&mut self, _program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
                let body = match args.first().map(String::as_str) {
                    Some("log") => {
                        self.log_calls += 1;
                        json!({"status":"ok","result":{"rows":[],"withheld":0,"continuation":null}})
                    }
                    Some("search") => {
                        json!({"status":"ok","result":{"basis":{"qualified":true},"continuation":null,"objects":[{"id":{"object_type":"request","native_key":"act-rq-38"},"head":{"fields":wrap_fields(self.last_params.clone())}}]}})
                    }
                    _ => {
                        self.apply_calls += 1;
                        self.last_params = input["parameters"].clone();
                        json!({"status":"ok","result":{"outcome":"applied","edits":[{"change":"initial","id":{"object_type":"request","native_key":"act-rq-38"}}]}})
                    }
                };
                let bytes = serde_json::to_vec(&body).unwrap();
                Ok(Reply {
                    success: true,
                    exit: Some(0),
                    stdout: bytes.clone(),
                    bytes,
                })
            }
            fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
                self.full_reads.set(self.full_reads.get() + 1);
                std::fs::read(path)
            }
            fn read_tail(&self, path: &str, max_bytes: u64) -> std::io::Result<(Vec<u8>, bool)> {
                use std::io::{Read, Seek};
                self.tail_reads.set(self.tail_reads.get() + 1);
                let mut f = std::fs::File::open(path)?;
                let len = f.seek(std::io::SeekFrom::End(0))?;
                let take = max_bytes.min(len);
                let start = len - take;
                f.seek(std::io::SeekFrom::Start(start))?;
                let mut out = Vec::with_capacity(take as usize);
                f.take(take).read_to_end(&mut out)?;
                Ok((out, start == 0))
            }
            fn environment(&self) -> Vec<(String, String)> {
                vec![(SEEN_CACHE_ENV.to_owned(), self.cache.display().to_string())]
            }
            fn home(&self) -> Option<PathBuf> {
                Some(self.home.clone())
            }
        }
        let mut fake = TailFake {
            cache: cache.clone(),
            home: home.clone(),
            full_reads: std::cell::Cell::new(0),
            tail_reads: std::cell::Cell::new(0),
            log_calls: 0,
            apply_calls: 0,
            last_params: Value::Null,
        };
        let req = json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv-38",
            "lastUserInput": "진행해",
            "transcriptPath": transcript.to_str().unwrap(),
            "cwd": "/tmp",
        });

        // (a) Turn 1 succeeds via read_tail with ZERO full reads.
        let out1 = hook(&mut fake, None, &req).unwrap();
        assert!(out1.contains("(verified, unrouted)"), "{out1}");
        assert_eq!(
            fake.full_reads.get(),
            0,
            "must not full-read when match is in tail"
        );
        assert_eq!(fake.tail_reads.get(), 1);
        assert_eq!(fake.apply_calls, 1);

        // (c) Repeat PreInvocation with same <at> hits seen.json with 0 ont log calls.
        fake.log_calls = 0;
        let out1_rep = hook(&mut fake, None, &req).unwrap();
        assert_eq!(out1_rep, "{}");
        assert_eq!(fake.log_calls, 0, "seen.json hit must skip ont log");
        assert_eq!(fake.apply_calls, 1);
        assert_eq!(fake.full_reads.get(), 0);

        // (d) >256 KiB of tool output after Turn 1 -> 0 USER_INPUT in tail + active-turn hint skips full read.
        buf.push_str(&filler_line.repeat(200)); // ~420 KiB more
        std::fs::write(&transcript, &buf).unwrap();
        fake.log_calls = 0;
        let out_mid = hook(&mut fake, None, &req).unwrap();
        assert_eq!(out_mid, "{}");
        assert_eq!(
            fake.full_reads.get(),
            0,
            "active-turn hint must skip full read"
        );
        assert_eq!(fake.log_calls, 0);

        // (b) Turn-2 identical "진행해" with newer <at> is NOT suppressed!
        let turn2 = json!({
            "type": "USER_INPUT",
            "source": "USER_EXPLICIT",
            "content": "<USER_REQUEST>\n진행해\n</USER_REQUEST>\n<ADDITIONAL_METADATA>m</ADDITIONAL_METADATA>",
            "created_at": "2026-12-29T01:05:00Z"
        });
        buf.push_str(&format!("{turn2}\n"));
        std::fs::write(&transcript, &buf).unwrap();
        let out2 = hook(&mut fake, None, &req).unwrap();
        assert!(
            out2.contains("(verified, unrouted)"),
            "Turn 2 must be recorded: {out2}"
        );
        assert_eq!(
            fake.apply_calls, 2,
            "Turn-2 identical prompt must record a second request"
        );
        assert_eq!(fake.full_reads.get(), 0);

        // (e) Torn leading line / 0 B file handled safely.
        let empty = tdir.join("empty.jsonl");
        std::fs::write(&empty, b"").unwrap();
        let req_empty = json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv-38-empty",
            "lastUserInput": "hi",
            "transcriptPath": empty.to_str().unwrap(),
            "cwd": "/tmp",
        });
        let out_e = hook(&mut fake, None, &req_empty).unwrap();
        assert!(out_e.contains("(unverified, unrouted)"), "{out_e}");
        let _ = std::fs::remove_dir_all(&base);
    }

    // spec: specs/ap/request.md#R39
    #[test]
    fn r39_both_stop_hooks_cap_settle_at_five_records_and_break_on_store_busy() {
        let base = std::env::temp_dir().join(format!("r39-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let cdir = home.join(".claude/projects/p");
        let adir = home.join(".gemini/antigravity-cli/brain/s39/.system_generated/logs");
        std::fs::create_dir_all(&cdir).unwrap();
        std::fs::create_dir_all(&adir).unwrap();
        let c_transcript = cdir.join("c.jsonl");
        let a_transcript = adir.join("transcript.jsonl");
        let mut c_lines = String::new();
        let mut a_lines = String::new();
        let mut unverified_rows = Vec::new();
        for i in 0..20 {
            let at = format!("2026-12-29T01:{i:02}:00Z");
            let msg = format!("msg-{i}");
            c_lines.push_str(&format!("{}\n", json!({"type":"user","origin":{"kind":"human"},"timestamp":at,"message":{"content":msg}})));
            a_lines.push_str(&format!("{}\n", json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":at,"content":format!("<USER_REQUEST>\n{msg}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>m</ADDITIONAL_METADATA>")})));
            unverified_rows.push(json!({
                "id": {"object_type": "request", "native_key": format!("rq-{i:02}")},
                "head": {"fields": wrap_fields(json!({
                    "session": "sess-39",
                    "status": "current",
                    "words_verified": false,
                    "reading": HOOK_READING,
                    "words": msg,
                    "said_at": at,
                    "topic": "t",
                    "kind": "order",
                    "route": "unrouted",
                    "truncated": false
                }))}
            }));
        }
        std::fs::write(&c_transcript, &c_lines).unwrap();
        std::fs::write(&a_transcript, &a_lines).unwrap();

        struct StopFake {
            home: PathBuf,
            rows: Vec<Value>,
            supersedes: usize,
            unrouted_searches: usize,
            busy_on_supersede: bool,
            busy_on_read_back: bool,
            timeouts_seen: Vec<u64>,
        }
        impl System for StopFake {
            fn call(&mut self, _program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
                self.timeouts_seen.push(ms);
                let body = if args.first().map(String::as_str) == Some("search") {
                    let all = input["where"]["all"].as_array();
                    let is_unverified =
                        all.is_some_and(|a| a.iter().any(|x| x["eq"][0] == "words_verified"));
                    let is_read_back = all.is_some_and(|a| a.iter().any(|x| x["eq"][0] == "topic"));
                    let is_unrouted = all.is_some_and(|a| a.iter().any(|x| x["eq"][0] == "route"));
                    if is_unrouted {
                        self.unrouted_searches += 1;
                    }
                    if is_read_back && self.busy_on_read_back {
                        json!({"status":"refused","code":"store_busy","message":"busy"})
                    } else {
                        let objs = if is_unverified {
                            self.rows.clone()
                        } else {
                            vec![]
                        };
                        json!({"status":"ok","result":{"basis":{"qualified":true},"continuation":null,"objects":objs}})
                    }
                } else {
                    self.supersedes += 1;
                    if self.busy_on_supersede {
                        json!({"status":"refused","code":"store_busy","message":"busy"})
                    } else {
                        json!({"status":"ok","result":{"outcome":"applied","edits":[{"change":"initial","id":{"object_type":"request","native_key":format!("rq-new-{}", self.supersedes)}}]}})
                    }
                };
                let bytes = serde_json::to_vec(&body).unwrap();
                Ok(Reply {
                    success: true,
                    exit: Some(0),
                    stdout: bytes.clone(),
                    bytes,
                })
            }
            fn home(&self) -> Option<PathBuf> {
                Some(self.home.clone())
            }
        }

        // (a) Claude stop_hook caps upgrades at 5 records and uses <=5000 ms timeout.
        let mut fc = StopFake {
            home: home.clone(),
            rows: unverified_rows.clone(),
            supersedes: 0,
            unrouted_searches: 0,
            busy_on_supersede: false,
            busy_on_read_back: false,
            timeouts_seen: vec![],
        };
        let c_in = json!({"hook_event_name":"Stop","session_id":"sess-39","transcript_path":c_transcript.to_str().unwrap()});
        assert_eq!(
            hook(&mut fc, None, &c_in),
            None,
            "0 unrouted => empty Claude stdout"
        );
        assert_eq!(
            fc.supersedes, 5,
            "Claude Stop must cap at 5 records, got {}",
            fc.supersedes
        );
        assert!(
            fc.timeouts_seen.iter().all(|&t| t <= 5_000),
            "Stop timeouts must be <=5000ms: {:?}",
            fc.timeouts_seen
        );

        // (a) AGY agy_stop_hook caps upgrades at 5 records and returns "{}" when 0 unrouted.
        let mut fa = StopFake {
            home: home.clone(),
            rows: unverified_rows.clone(),
            supersedes: 0,
            unrouted_searches: 0,
            busy_on_supersede: false,
            busy_on_read_back: false,
            timeouts_seen: vec![],
        };
        let a_in = json!({"hookEventName":"Stop","conversationId":"sess-39","transcriptPath":a_transcript.to_str().unwrap()});
        assert_eq!(
            hook(&mut fa, None, &a_in).as_deref(),
            Some("{}"),
            "0 unrouted => AGY {{}}"
        );
        assert_eq!(
            fa.supersedes, 5,
            "AGY Stop must cap at 5 records, got {}",
            fa.supersedes
        );
        assert!(
            fa.timeouts_seen.iter().all(|&t| t <= 5_000),
            "AGY Stop timeouts must be <=5000ms: {:?}",
            fa.timeouts_seen
        );

        // (c) store_busy on supersede breaks immediately on first refusal without retrying 5 times.
        let mut fb = StopFake {
            home: home.clone(),
            rows: unverified_rows.clone(),
            supersedes: 0,
            unrouted_searches: 0,
            busy_on_supersede: true,
            busy_on_read_back: false,
            timeouts_seen: vec![],
        };
        let _ = hook(&mut fb, None, &c_in);
        assert_eq!(
            fb.supersedes, 1,
            "store_busy must break immediately on single attempt, got {}",
            fb.supersedes
        );

        // (c2) store_busy on read-back breaks immediately after 1 supersede, reports route lost,
        // and skips the final unrouted search.
        let routed_rows: Vec<Value> = unverified_rows
            .into_iter()
            .map(|mut row| {
                row["head"]["fields"]["route"] = json!({"kind": "value", "value": "subject"});
                row["head"]["fields"]["subject"] = json!({
                    "kind": "value",
                    "value": {"object_type": "unit", "native_key": "u1"}
                });
                row
            })
            .collect();
        let mut fbr = StopFake {
            home: home.clone(),
            rows: routed_rows,
            supersedes: 0,
            unrouted_searches: 0,
            busy_on_supersede: false,
            busy_on_read_back: true,
            timeouts_seen: vec![],
        };
        let out_br = hook(&mut fbr, None, &c_in).expect("route-lost message on busy read-back");
        assert_eq!(
            fbr.supersedes, 1,
            "busy read-back must break after 1 supersede, got {}",
            fbr.supersedes
        );
        assert_eq!(
            fbr.unrouted_searches, 0,
            "busy read-back must skip final unrouted search"
        );
        assert!(
            out_br
                .contains("ap request: route lost on rq-new-1 during Stop settle: route it again."),
            "unexpected Stop message: {out_br}"
        );

        // (b) 0 unverified records -> "" (Claude) / "{}" (AGY).
        let mut f0 = StopFake {
            home,
            rows: vec![],
            supersedes: 0,
            unrouted_searches: 0,
            busy_on_supersede: false,
            busy_on_read_back: false,
            timeouts_seen: vec![],
        };
        assert_eq!(hook(&mut f0, None, &c_in), None);
        assert_eq!(hook(&mut f0, None, &a_in).as_deref(), Some("{}"));
        let _ = std::fs::remove_dir_all(&base);
    }
}
