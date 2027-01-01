//! `ap request`: one message of the user recorded as a `request` of the store with its words, routed,
//! and the current requests of a topic listed (README "One request", `specs/ap/request.md`).
use crate::host::{Failure, Host, LIMIT, System, digest, error, fail, id};
use crate::programs::{self, Table};
use crate::store::{self, Actor, Applied, Found, at, bad, only, shaped, sized};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs::OpenOptions,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

const PROMPT_SETTLE_BUDGET: Duration = Duration::from_secs(5);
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
/// What lies in the one pasted block that is the whole prompt (R27 (b)); with a word beside it, a
/// second block or another such tag, the prompt itself: then there may be words of the user's. The bare
/// word `pasted_content` in the block is no tag.
fn pasted_whole(text: &str) -> &str {
    let inner = || {
        let block = text.trim().strip_prefix("<pasted_content")?;
        let (mark, rest) = block.split_once('>')?;
        let (inner, end) = rest.rsplit_once("</pasted_content")?;
        ((mark.is_empty() || mark.starts_with(' '))
            && end.strip_suffix('>') == Some(mark)
            && !["<pasted_content", "</pasted_content"]
                .iter()
                .any(|tag| inner.contains(tag)))
        .then(|| inner.trim())
    };
    inner().unwrap_or(text)
}
/// Whether an agent says of the prompt itself that it wrote it: another session's message (R34) or one
/// that begins with `ORCH` (R27 (b)), typed or pasted whole.
fn of_an_agent(prompt: &str) -> bool {
    let said = pasted_whole(prompt);
    peer(said) || lead_message(said)
}
/// Allowed skew when `history.jsonl` sits slightly after a line's `created_at` (R7 (d)), or when
/// an Antigravity hook request's `said_at` trails `created_at` at `Stop` (R30).
const AGY_HISTORY_CLOCK_SKEW_SECS: u64 = 60;
/// Maximum age of an Antigravity `USER_INPUT` line when `PreInvocation` creates a new verified
/// request from it (R30). Already-recorded verified requests still deduplicate regardless of age.
const AGY_HOOK_FRESH_SECS: u64 = 600;
const AGY_TRAILING_ENVELOPES: [(&str, &str); 2] = [
    ("<ADDITIONAL_METADATA>", "</ADDITIONAL_METADATA>"),
    ("<USER_SETTINGS_CHANGE>", "</USER_SETTINGS_CHANGE>"),
];
fn only_agy_envelopes(mut s: &str) -> bool {
    loop {
        s = s.trim_start();
        if s.is_empty() {
            return true;
        }
        let Some((open, close)) = AGY_TRAILING_ENVELOPES
            .iter()
            .copied()
            .find(|(o, _)| s.starts_with(o))
        else {
            return false;
        };
        let rest = &s[open.len()..];
        let Some((_, after)) = rest.split_once(close) else {
            return false;
        };
        s = after;
    }
}
/// Strips an outer Antigravity `<USER_REQUEST>` envelope from a `USER_INPUT` line's `content`
/// when only whitespace and `<ADDITIONAL_METADATA>` or `<USER_SETTINGS_CHANGE>` envelopes follow
/// the last matching `</USER_REQUEST>`, without trimming or normalizing the inner user words
/// (R7 (d), R10). Any other form is returned unchanged.
fn unwrap_agy_user_request(content: &str) -> &str {
    let Some(body) = content.strip_prefix("<USER_REQUEST>") else {
        return content;
    };
    let Some((close_at, _)) = body
        .rmatch_indices("</USER_REQUEST>")
        .find(|&(i, _)| only_agy_envelopes(&body[i + "</USER_REQUEST>".len()..]))
    else {
        return content;
    };
    let inner = &body[..close_at];
    inner
        .strip_prefix('\n')
        .and_then(|s| s.strip_suffix('\n'))
        .unwrap_or(inner)
}
struct AgyHistoryEntry {
    conversation_id: String,
    display: String,
    timestamp_secs: u64,
}
fn parse_agy_history(bytes: &[u8]) -> Vec<AgyHistoryEntry> {
    let mut entries = Vec::new();
    for line in bytes.split(|b| *b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let (Some(conversation_id), Some(display)) =
            (v["conversationId"].as_str(), v["display"].as_str())
        else {
            continue;
        };
        let Some(ms) = v["timestamp"]
            .as_u64()
            .or_else(|| v["timestamp"].as_str()?.parse::<u64>().ok())
        else {
            continue;
        };
        entries.push(AgyHistoryEntry {
            conversation_id: conversation_id.to_owned(),
            display: display.to_owned(),
            timestamp_secs: ms / 1000,
        });
    }
    entries
}
fn agy_history_matches(
    entries: &[AgyHistoryEntry],
    conv: &str,
    words: &str,
    line_secs: u64,
    nth: usize,
) -> bool {
    entries
        .iter()
        .filter(|e| {
            e.conversation_id == conv
                && e.timestamp_secs <= line_secs.saturating_add(AGY_HISTORY_CLOCK_SKEW_SECS)
                && e.display == words
        })
        .count()
        >= nth
}
fn content_truncated(v: &Value) -> bool {
    v["truncated_fields"]
        .as_array()
        .is_some_and(|a| a.iter().any(|f| f == "content"))
}
fn agy_full_path(path: &str) -> Option<String> {
    let (dir, name) = path.rsplit_once('/')?;
    (name != "transcript_full.jsonl").then(|| format!("{dir}/transcript_full.jsonl"))
}
fn parse_agy_full(bytes: &[u8]) -> std::collections::HashMap<u64, Value> {
    let mut map = std::collections::HashMap::new();
    for line in bytes.split(|b| *b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if v["type"] == "USER_INPUT"
            && let Some(step) = v["step_index"].as_u64()
        {
            map.insert(step, v);
        }
    }
    map
}
/// Lazy per-call reader for Antigravity's `history.jsonl` and `transcript_full.jsonl` sidecars,
/// reading each file at most once through the port's `read` and using only paths derived from
/// an admitted record path (R7 (d), R25).
struct AgySidecars<'a> {
    read: &'a dyn Fn(&str) -> std::io::Result<Vec<u8>>,
    record_path: &'a str,
    history_path: String,
    conversation_id: &'a str,
    history: std::cell::OnceCell<Option<Vec<AgyHistoryEntry>>>,
    full: std::cell::OnceCell<Option<std::collections::HashMap<u64, Value>>>,
}
impl<'a> AgySidecars<'a> {
    fn new(
        target: (String, &'a str),
        record_path: &'a str,
        read: &'a dyn Fn(&str) -> std::io::Result<Vec<u8>>,
    ) -> Self {
        let (history_path, conversation_id) = target;
        Self {
            read,
            record_path,
            history_path,
            conversation_id,
            history: std::cell::OnceCell::new(),
            full: std::cell::OnceCell::new(),
        }
    }
    fn resolve<'b>(&'b self, v: &'b Value) -> Option<&'b Value> {
        if !content_truncated(v) {
            return Some(v);
        }
        let step = v["step_index"].as_u64()?;
        let map = self
            .full
            .get_or_init(|| {
                let full_path = agy_full_path(self.record_path)?;
                let bytes = (self.read)(&full_path).ok()?;
                Some(parse_agy_full(&bytes))
            })
            .as_ref()?;
        map.get(&step)
    }
    fn verified(&self, words: &str, time: &Value, nth: usize) -> bool {
        let Some(line_secs) = record_epoch(time) else {
            return false;
        };
        let Some(entries) = self
            .history
            .get_or_init(|| {
                let bytes = (self.read)(&self.history_path).ok()?;
                Some(parse_agy_history(&bytes))
            })
            .as_deref()
        else {
            return false;
        };
        agy_history_matches(entries, self.conversation_id, words, line_secs, nth)
    }
}
type AgySeen = std::collections::HashMap<String, usize>;
/// Resolves an Antigravity `USER_INPUT` line (reading `transcript_full.jsonl` when `content` is
/// truncated), counts it in `seen` for its raw words regardless of `source`, validates its fields,
/// unwraps its `<USER_REQUEST>` envelope, rejects peer messages, and requires at least `k` matching
/// terminal marks in `history.jsonl` at most `AGY_HISTORY_CLOCK_SKEW_SECS` after `created_at`
/// (R7 (d)). When `at` is `Some(prefix)`, only a line whose `created_at` begins with `prefix` is
/// checked against `history.jsonl` and returned; other lines are still counted in `seen`.
fn agy_verified_line<'b>(
    agy: Option<&'b AgySidecars<'_>>,
    raw: &'b Value,
    seen: &mut AgySeen,
    at: Option<&str>,
) -> Option<(&'b str, &'b str)> {
    let agy = agy?;
    let v = agy.resolve(raw)?;
    if v["type"] != "USER_INPUT"
        || ["isMeta", "isCompactSummary", "isSidechain"]
            .iter()
            .any(|k| v[*k] == true)
    {
        return None;
    }
    let content = v["content"].as_str()?;
    let (_, words) = user_said(content, true, true)?;
    let is_owner = v["source"].is_null() || v["source"] == "USER_EXPLICIT";
    let time = v["created_at"].as_str();
    let want = is_owner && time.is_some_and(|t| at.is_none_or(|p| t.starts_with(p)));
    if !want {
        *seen.entry(words.to_owned()).or_insert(0) += 1;
        return None;
    }
    let time = time?;
    let nth = match seen.get_mut(words) {
        Some(n) => {
            *n += 1;
            *n
        }
        None => {
            seen.insert(words.to_owned(), 1);
            1
        }
    };
    if !agy.verified(words, &v["created_at"], nth) {
        return None;
    }
    Some((time, words))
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
/// Whether `req`'s record holds `words` at `said_at`'s second as plain user text (R7).
pub(crate) fn plain_record_words(s: &impl System, req: &Value, words: &str) -> Option<()> {
    let rec = req["record"].as_str().filter(|p| admitted(s, p))?;
    let at = req["said_at"].as_str()?.strip_suffix('Z')?;
    let bytes = utc(at, false).then(|| s.read(rec).ok())??;
    let read = |p: &str| s.read(p);
    let agy = agy_brain_target(s, rec).map(|t| AgySidecars::new(t, rec, &read));
    let (mut seen, mut ok) = (AgySeen::new(), false);
    let sec = |v: &Value, k| v[k].as_str().is_some_and(|t| t.starts_with(at));
    let meta = ["isMeta", "isCompactSummary", "isSidechain"];
    for v in bytes
        .split(|b| *b == b'\n')
        .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
        .filter(|v| !meta.iter().any(|k| v[*k] == true))
    {
        if let Some(a) = agy.as_ref() {
            if let Some((_, w)) = agy_verified_line(Some(a), &v, &mut seen, Some(at)) {
                (w == words).then_some(())?;
                ok = true;
            } else if let Some(r) = (v["type"] == "USER_INPUT").then(|| a.resolve(&v)).flatten() {
                let own = r["source"].is_null() || r["source"] == "USER_EXPLICIT";
                (!(own && sec(r, "created_at") && !r["content"].is_string())).then_some(())?;
            }
            continue;
        }
        if !sec(&v, "timestamp") {
            continue;
        }
        let (oh, a) = (v["origin"]["kind"] == "human", &v["attachment"]);
        let c = &v["message"]["content"];
        let usr = (v["origin"].is_null() || oh)
            && !matches!(v["rowSource"].as_str(), Some("harness" | "local" | "hook"));
        let enq = v["operation"] == "enqueue" && !v["content"].is_null();
        let qc = a["type"] == "queued_command" && a["origin"]["kind"] == "human";
        let (val, list, by_user) = match v["type"].as_str() {
            Some("user") if usr && (oh || c.is_string()) => (c, oh, true),
            Some("queue-operation") if enq => (&v["content"], false, false),
            Some("attachment") if qc => (&a["prompt"], true, false),
            _ => continue,
        };
        let one = list && val.as_array().is_some_and(|a| a.len() == 1);
        let t = (val.is_string() || one).then(|| said_text(val, list))??;
        if peer(t) || (!by_user && envelope(t)) {
            continue;
        }
        ((!by_user || line_said(t).0.is_none()) && t == words).then_some(())?;
        ok = true;
    }
    ok.then_some(())
}
/// Whether `w` has the form `/name words` matching a marked command `(name, words)`.
fn matches_command(w: &str, commands: &[(String, String)]) -> bool {
    slash_command(w).is_some_and(|(n, args)| commands.iter().any(|(cn, cw)| cn == n && cw == args))
}
/// Whether a Claude Code session-record line came from a headless run: the environment can set
/// any `entrypoint` other than `cli`; only `cli` cannot be claimed by a headless run.
fn headless(v: &Value) -> bool {
    v["entrypoint"].as_str().is_some_and(|e| e != "cli") || v["promptSource"] == "sdk"
}
/// The words of a session record at the second `at`: the strings of the user's lines of that second
/// (`specs/ap/request.md` R7 (a) to (d)), byte-equal ones counted once and a queued copy of a marked
/// command giving no string of its own; the one string counts only when the record also holds, at
/// or after the first entry's line, a line of human origin with those words or the marked command
/// line of that form (an earlier one is another message).
fn from_record(bytes: &[u8], at: &str, agy: Option<&AgySidecars<'_>>) -> Result<String, Failure> {
    let mut commands: Vec<(String, String)> = vec![];
    let mut entries: Vec<(bool, String)> = vec![];
    let mut human_words: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut human_commands: Vec<(String, String)> = vec![];
    let mut agy_seen = AgySeen::new();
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
        let (time, name, w, by_user, human_origin) = match v["type"].as_str() {
            Some("user") if agy.is_none() => {
                let origin_human = v["origin"]["kind"] == "human";
                let human = v["origin"].is_null() || origin_human;
                let row = v["rowSource"].as_str();
                if !human || matches!(row, Some("harness" | "local" | "hook")) {
                    continue;
                }
                let Some(time) = v["timestamp"].as_str() else {
                    continue;
                };
                let Some(raw) = said_text(&v["message"]["content"], origin_human) else {
                    continue;
                };
                let Some((name, w)) = user_said(raw, true, false) else {
                    continue;
                };
                (time, name, w, true, origin_human && !headless(&v))
            }
            Some("queue-operation") if agy.is_none() && v["operation"] == "enqueue" => {
                let Some(time) = v["timestamp"].as_str() else {
                    continue;
                };
                let Some(raw) = said_text(&v["content"], false) else {
                    continue;
                };
                let Some((name, w)) = user_said(raw, false, false) else {
                    continue;
                };
                (time, name, w, false, false)
            }
            Some("attachment")
                if agy.is_none()
                    && v["attachment"]["type"] == "queued_command"
                    && v["attachment"]["origin"]["kind"] == "human" =>
            {
                let Some(time) = v["timestamp"].as_str() else {
                    continue;
                };
                let Some(raw) = said_text(&v["attachment"]["prompt"], true) else {
                    continue;
                };
                let Some((name, w)) = user_said(raw, false, false) else {
                    continue;
                };
                (time, name, w, false, !headless(&v))
            }
            Some("USER_INPUT") => {
                let Some((time, w)) = agy_verified_line(agy, &v, &mut agy_seen, Some(at)) else {
                    continue;
                };
                (time, None, w, true, true)
            }
            _ => continue,
        };
        if time.starts_with(at) {
            if let Some(n) = name {
                commands.push((n.to_owned(), w.to_owned()));
            }
            entries.push((name.is_none() && !by_user, w.to_owned()));
        }
        if human_origin && !entries.is_empty() {
            if let Some(n) = name
                && !human_commands.iter().any(|(cn, cw)| cn == n && cw == w)
            {
                human_commands.push((n.to_owned(), w.to_owned()));
            }
            if !human_words.contains(w) {
                human_words.insert(w.to_owned());
            }
        }
    }
    let mut found: Vec<String> = vec![];
    for (queued, w) in entries {
        if queued && matches_command(&w, &commands) {
            continue;
        }
        if !found.iter().any(|f| f == &w) {
            found.push(w);
        }
    }
    match found.len() {
        1 if human_words.contains(&found[0]) || matches_command(&found[0], &human_commands) => {
            Ok(found.remove(0))
        }
        0 | 1 => Err(fail("words_not_found", "words_from", json!(0))),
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
        if let Some(end) = crate::watch::record_scan::google_secret_end(bytes, i) {
            found.push((i, end, 4, "google client secret"));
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
            let agy_target = agy_brain_target(s, record);
            let read = |p: &str| s.read(p);
            let agy = agy_target.map(|t| AgySidecars::new(t, record, &read));
            (
                from_record(&bytes, at, agy.as_ref())?,
                Some(record.to_owned()),
                format!("{at}Z"),
            )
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
const CLAUDE_PROJECTS_PREFIX: &str = ".claude/projects/";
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
/// For an admitted Antigravity session record path (R25), returns
/// `(<dir holding brain/>/history.jsonl, <conversationId after brain/>)`.
fn agy_brain_target<'a>(s: &impl System, path: &'a str) -> Option<(String, &'a str)> {
    let home = s.home()?;
    let home = home.to_str()?.trim_end_matches('/');
    if path.len() > 400 || path.chars().any(char::is_control) {
        return None;
    }
    for rel in AGY_BRAIN_PREFIXES {
        let dir = format!("{home}/{rel}");
        if let Some(rest) = path.strip_prefix(&dir)
            && valid_rest(rest)
        {
            let conv = rest.split('/').next().filter(|c| !c.is_empty())?;
            let cli_dir = dir.strip_suffix("brain/")?;
            return Some((format!("{cli_dir}history.jsonl"), conv));
        }
    }
    let agy_accounts = format!("{home}/.agy-accounts/");
    let after_accounts = path.strip_prefix(&agy_accounts)?;
    let (account, under_account) = after_accounts.split_once('/')?;
    if account.is_empty()
        || account == "."
        || account == ".."
        || !account
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return None;
    }
    for rel in AGY_BRAIN_PREFIXES {
        if let Some(rest) = under_account.strip_prefix(rel)
            && valid_rest(rest)
        {
            let conv = rest.split('/').next().filter(|c| !c.is_empty())?;
            let cli_dir = rel.strip_suffix("brain/")?;
            return Some((
                format!("{agy_accounts}{account}/{cli_dir}history.jsonl"),
                conv,
            ));
        }
    }
    None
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
    let claude_dir = format!("{home}/{CLAUDE_PROJECTS_PREFIX}");
    if path.strip_prefix(&claude_dir).is_some_and(valid_rest) {
        return true;
    }
    agy_brain_target(s, path).is_some()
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
            "Stop" if r["stop_hook_active"] != true => {
                settle_at_stop(s, store, &r["session_id"], &r["transcript_path"], true);
                file_at_stop(s, store, r, true);
                (None, None)
            }
            _ => (None, None),
        };
    }
    let Some(event) = r["hookEventName"].as_str() else {
        return (None, None);
    };
    let out = match event {
        "PreInvocation" => Some(agy_prompt_hook(s, store, r)),
        "Stop" => {
            if r["continuationActive"] != true {
                settle_at_stop(s, store, &r["conversationId"], &r["transcriptPath"], false);
                file_at_stop(s, store, r, false);
            }
            Some("{}".to_owned())
        }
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
    let recorded = agy_prompt_recorded(s, store, r, path);
    let brief = match &recorded {
        Ok(Some(_)) => agy_brief(s, store, r, path),
        _ => String::new(),
    };
    match recorded {
        Ok(None) => "{}".to_owned(),
        Ok(Some((key, Some(at)))) => {
            let path_json = serde_json::to_string(path.unwrap_or_default()).unwrap_or_default();
            agy_inject_notice(&format!(
                "ap request: recorded {key} (verified, unrouted) by the hook. Do not record this message again: \
                 route it (op route, request {key}), or supersede it with your kind and reading and \
                 \"words_from\":{{\"record\":{path_json},\"at\":\"{at}\"}}.{stop}{brief}"
            ))
        }
        Ok(Some((key, None))) => agy_inject_notice(&format!(
            "ap request: recorded {key} (unverified, unrouted) by the hook. Do not record this message again: \
             route it (op route, request {key}), or supersede it with your kind and reading.{stop}{brief}"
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
/// The brief of a session (`specs/ap/status.md` R63), once: at the first message of an Antigravity conversation, whose
/// record holds no answer yet. Antigravity has no hook at the start of a session.
fn agy_brief(s: &mut impl System, store: Option<&str>, r: &Value, path: Option<&str>) -> String {
    let answered = path.and_then(|p| s.read(p).ok()).is_some_and(|bytes| {
        bytes.split(|b| *b == b'\n').any(|l| {
            serde_json::from_slice::<Value>(l)
                .is_ok_and(|v| v["source"] == "MODEL" && v["isSidechain"] != true)
        })
    });
    let first = r["workspacePaths"][0].as_str();
    let Some(dir) = r["cwd"].as_str().or(first).filter(|_| !answered) else {
        return String::new();
    };
    match crate::status::front::brief(s, store, Some(dir), true, true) {
        Ok(lines) => format!("\n{}", lines.join("\n")),
        Err(_) => format!("\n{}", crate::host::STORE_DOWN),
    }
}
/// Deterministic `request_id` for a verified Antigravity `USER_INPUT` line (R30).
fn agy_verified_rid(session: &str, at: &str, prompt: &str) -> String {
    format!(
        "hook-{}",
        &digest(format!("agy\n{session}\n{at}\n{prompt}").as_bytes())[..40]
    )
}
enum LineUse {
    Unused,
    Used { matches_words: bool },
}
/// Whether any request in the store (`current` or `superseded`) already carries
/// `words_verified: true` with `(record, said_at)`. Returns `Err(())` on any store failure,
/// refusal, timeout, or unqualified/unreadable answer: never treated as unused (R30).
fn agy_line_use(
    s: &mut impl System,
    store: Option<&str>,
    record: &str,
    said_at: &str,
    words: (&str, bool),
) -> Result<LineUse, ()> {
    // Filter only on required properties (`said_at` first to narrow candidates); check optional
    // `record` and `(words, truncated)` in Rust so absent `record` on unverified rows never
    // turns the answer unqualified on any store backend.
    let all = vec![
        json!({"eq": ["said_at", said_at]}),
        json!({"eq": ["words_verified", true]}),
    ];
    let (rows, qualified) =
        store::search_every_filtered(s, store, "request", Some(json!({"all": all})), None)
            .map_err(|_| ())?;
    if !qualified {
        return Err(());
    }
    let target = agy_brain_target(s, record);
    let mut found = false;
    let mut matches_words = false;
    for (_, f) in rows {
        let same_record = f["record"].as_str().is_some_and(|r| {
            r == record
                || target
                    .as_ref()
                    .is_some_and(|t| agy_brain_target(s, r).as_ref() == Some(t))
        });
        if f["words_verified"] == true && same_record {
            found = true;
            if f["words"].as_str() == Some(words.0) && (f["truncated"] == true) == words.1 {
                matches_words = true;
            }
        }
    }
    Ok(if found {
        LineUse::Used { matches_words }
    } else {
        LineUse::Unused
    })
}
/// Records an Antigravity `PreInvocation` user input: `Ok(None)` when skipped or deduplicated,
/// `Ok(Some((key, verified_at)))` when newly recorded, `Err(code)` on failure.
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
    if envelope(prompt) || of_an_agent(prompt) || bare {
        return Ok(None);
    }
    let session =
        shaped(r, "conversationId", 64, "._:-").map_err(|_| "invalid_input".to_owned())?;
    let line = path.and_then(|p| {
        let target = agy_brain_target(s, p)?;
        if target.1 != session {
            return None;
        }
        let bytes = s.read(p).ok()?;
        let read = |q: &str| s.read(q);
        let agy = AgySidecars::new(target, p, &read);
        let (at, answered) = agy_prompt_line(&bytes, prompt, Some(&agy))?;
        let checked = from_record(&bytes, &at, Some(&agy));
        Some((at, answered, checked))
    });
    let now_secs = s
        .wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let actor = Actor {
        agent: "hook",
        session,
        role: "lead",
    };
    let (text, truncated) = bound(prompt.to_owned());
    let unverified = || {
        let at = crate::watch::utc(now_secs)[..19].to_owned();
        let rid = format!(
            "hook-{}",
            &digest(format!("agy\n{session}\n{prompt}").as_bytes())[..40]
        );
        (false, at, rid, None)
    };
    let (verified, at, rid, record) = match (path, line) {
        (Some(p), Some((at, answered, Ok(w)))) if w == prompt => {
            let said_at = format!("{at}Z");
            match agy_line_use(s, store, p, &said_at, (&text, truncated)) {
                Ok(LineUse::Used {
                    matches_words: true,
                }) => return Ok(None),
                Ok(LineUse::Used {
                    matches_words: false,
                })
                | Err(()) => unverified(),
                Ok(LineUse::Unused) => {
                    // A verified line vouches for a new request only while it is fresh and no
                    // non-sidechain `MODEL` line follows it (R30).
                    let fresh = !answered
                        && crate::watch::epoch(&said_at)
                            .and_then(|secs| now_secs.checked_sub(secs))
                            .is_some_and(|age| age <= AGY_HOOK_FRESH_SECS);
                    if fresh {
                        let vrid = agy_verified_rid(session, &at, prompt);
                        (true, at, vrid, Some(p.to_owned()))
                    } else {
                        unverified()
                    }
                }
            }
        }
        _ => unverified(),
    };
    let w = Words {
        text,
        verified,
        truncated,
        record,
        said_at: format!("{at}Z"),
    };
    let topic = agy_hook_topic(s, r);
    let p = params(&w, (HOOK_READING, "order", &topic), session, Some("agy"));
    let apply_rid = format!("{rid}-record");
    // Check action_log for unverified repeats so repeated PreInvocation fires for the same
    // (conversationId, lastUserInput) do not emit request_id_reused refusals when said_at advances.
    // Verified requests were already checked via `agy_line_use` above.
    if !verified
        && matches!(
            store::action_applied(s, store, "ap", actor.agent, &apply_rid, "record_request"),
            Ok(true)
        )
    {
        return Ok(None);
    }
    let applied = match store::record_request(s, store, &actor, apply_rid, p) {
        Ok(a) => a,
        Err(f) => {
            let code = store::code(&f);
            // Concurrent race: same request_id committed after the check.
            if code == "request_id_reused" {
                return Ok(None);
            }
            return Err(code);
        }
    };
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
/// The second (`YYYY-MM-DDTHH:MM:SS`) of the last `USER_INPUT` line in an Antigravity
/// `transcript.jsonl` when that line is verified and its unwrapped `content` equals `prompt`,
/// together with whether any non-sidechain `MODEL` line follows it (R7 (d), R30). Any non-blank
/// malformed line returns `None` rather than vouching through an earlier line or miscounting
/// earlier `USER_INPUT` lines.
fn agy_prompt_line(
    bytes: &[u8],
    prompt: &str,
    agy: Option<&AgySidecars<'_>>,
) -> Option<(String, bool)> {
    let mut found = None;
    let mut answered = false;
    let mut agy_seen = AgySeen::new();
    for line in bytes.split(|b| *b == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return None;
        };
        if v["type"] == "USER_INPUT" {
            answered = false;
            found = agy_verified_line(agy, &v, &mut agy_seen, None)
                .filter(|(_, words)| *words == prompt)
                .map(|(time, _)| time.to_owned());
        } else if v["source"] == "MODEL" && v["isSidechain"] != true {
            answered = true;
        }
    }
    let time = found?;
    Some((at_second(&time)?.to_owned(), answered))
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
/// `UserPromptSubmit` (R27, R36): the prompt recorded, verified or not, followed by the owner's
/// standing rules when present and not already pasted (R36), nothing for an envelope prompt, a
/// message of the general Lead (`ORCH`) or one pasted block that holds such a message or one of R34
/// (R27 (b)), or why it is not recorded.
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
    if envelope(prompt) || of_an_agent(prompt) {
        return Ok(None);
    }
    let command = slash_command(prompt);
    let bare = command.is_some_and(|(_, words)| words.is_empty());
    if r.get("agent_id").is_some_and(|a| !a.is_null()) || bare {
        return Err(not_found());
    }
    let (bytes, line) = match s.read(path) {
        Ok(bytes) => {
            let line = prompt_line(&bytes, prompt);
            (Some(bytes), line)
        }
        Err(_) => (None, None),
    };
    // Only a line marked as a command takes the name off the words (R33).
    let marked = matches!(line, Some((_, true)));
    let (name, words) = match command {
        Some((name, words)) if marked => (Some(name), words),
        _ => (None, prompt),
    };
    let (verified, at) = match (bytes.as_deref(), line) {
        (Some(bytes), Some((at, _))) => {
            match from_record(bytes, &at, None) {
                Ok(w) if w == words => {}
                Ok(_) => return Err(not_found()),
                Err(f) => return Err(f.code.to_owned()),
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
            preloaded: bytes.as_deref(),
        },
    )
    .unwrap_or_default();
    Ok(Some((key, verified.then_some(at), settled)))
}
/// The second (`YYYY-MM-DDTHH:MM:SS`) of the prompt's line: the last line of a typed prompt (`origin.kind`
/// `human`) that is `prompt` whole or is marked as a command with its name and words (R33; then `true`),
/// when no answer of the main thread follows it.
fn prompt_line(bytes: &[u8], prompt: &str) -> Option<(String, bool)> {
    let command = slash_command(prompt);
    let is_prompt = |(name, words): (Option<&str>, &str)| match name {
        Some(name) => command == Some((name, words)),
        None => words == prompt,
    };
    let mut found = None;
    let mut answered = false;
    for line in bytes.split(|b| *b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let flagged = |k: &str| v[k] == true;
        match v["type"].as_str() {
            Some("assistant") if !flagged("isSidechain") => answered = true,
            Some("user")
                if !["isMeta", "isCompactSummary", "isSidechain"]
                    .into_iter()
                    .any(flagged)
                    && v["origin"]["kind"] == "human"
                    && !headless(&v)
                    && let Some(said) = v["message"]["content"].as_str().map(line_said)
                    && is_prompt(said) =>
            {
                found = Some((v["timestamp"].clone(), said.0.is_some()));
                answered = false;
            }
            _ => {}
        }
    }
    let (time, marked) = found.filter(|_| !answered)?;
    let at = time.as_str()?.as_bytes().get(..19)?;
    let at = std::str::from_utf8(at).ok().filter(|a| utc(a, false))?;
    Some((at.to_owned(), marked))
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
const HEADLESS_ASIDE_REASON: &str = "the prompt of a headless run, not the user";
/// The first 19 bytes of `time` when formatted `YYYY-MM-DDTHH:MM:SS...`.
fn at_second(time: &str) -> Option<&str> {
    time.as_bytes()
        .get(..19)
        .and_then(|b| std::str::from_utf8(b).ok())
        .filter(|a| utc(a, false))
}
/// The first 19 bytes of `time` as Unix seconds when formatted `YYYY-MM-DDTHH:MM:SS...`.
fn record_epoch(time: &Value) -> Option<u64> {
    let at = at_second(time.as_str()?)?;
    crate::watch::epoch(&format!("{at}Z"))
}
struct OwnerLine {
    command: Option<String>,
    words: String,
    at: Option<String>,
    first_answer: Option<u64>,
}
struct ParsedRecord {
    owner: Vec<OwnerLine>,
    /// Prompts that no person typed: their second, their words and the reason they go aside with.
    machine: Vec<(u64, String, &'static str)>,
}
/// The reason to set `(words, truncated)` aside when a line that no person typed, a timer's or a headless run's (R28),
/// at or after `said_at` less 5 seconds holds them once bounded (R11).
fn by_machine(
    lines: &[(u64, String, &'static str)],
    words: &str,
    truncated: bool,
    said_at: &str,
) -> Option<&'static str> {
    let earliest = crate::watch::epoch(said_at)?.saturating_sub(5);
    let same = |w: &str| bound(w.to_owned()) == (words.to_owned(), truncated);
    let mut late = lines.iter().filter(|(secs, _, _)| *secs >= earliest);
    late.find(|(_, w, _)| same(w)).map(|(_, _, why)| *why)
}
/// User lines of human origin in a session record (R7 (a) with `origin.kind` `human` and (c) for
/// Claude Code, else (d)) with the time of the first answer line after each (main-thread
/// `assistant` with `timestamp` for Claude Code; `source` `MODEL` with `created_at` for
/// Antigravity, never `SYSTEM` or `SYSTEM_SDK`), and timer lines (`type` `user`, `isMeta` true,
/// not `isSidechain`, `origin` absent, null or not `human`, `turnOrigin` `scheduled`) and prompts of a
/// headless run (`promptSource` `sdk`, an `entrypoint` that begins with `sdk-`) with valid timestamps, parsed once per settling so each unverified request checks them without re-parsing
/// the file.
fn parsed_record_lines(bytes: &[u8], claude: bool, agy: Option<&AgySidecars<'_>>) -> ParsedRecord {
    let mut owner: Vec<OwnerLine> = vec![];
    let mut unanswered = 0;
    let mut machine = vec![];
    let mut agy_seen = AgySeen::new();
    for line in bytes.split(|b| *b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if claude && v["type"] == "assistant" {
            if v["isSidechain"] != true
                && let Some(secs) = record_epoch(&v["timestamp"])
            {
                for entry in &mut owner[unanswered..] {
                    entry.first_answer = Some(secs);
                }
                unanswered = owner.len();
            }
            continue;
        }
        if !claude && v["source"] == "MODEL" {
            if v["isSidechain"] != true
                && let Some(secs) = record_epoch(&v["created_at"])
            {
                for entry in &mut owner[unanswered..] {
                    entry.first_answer = Some(secs);
                }
                unanswered = owner.len();
            }
            continue;
        }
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
                machine.push((secs, w.to_owned(), TIMER_ASIDE_REASON));
            }
            continue;
        }
        if claude
            && v["type"] == "user"
            && v["promptSource"] == "sdk"
            && v["entrypoint"]
                .as_str()
                .is_some_and(|e| e.starts_with("sdk-"))
            && v["origin"]["kind"] != "human"
        {
            if v["isSidechain"] != true
                && let Some(w) = v["message"]["content"].as_str()
                && let Some(secs) = record_epoch(&v["timestamp"])
            {
                machine.push((secs, w.to_owned(), HEADLESS_ASIDE_REASON));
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
            if headless(&v) {
                continue;
            }
            match v["type"].as_str() {
                Some("user") => {
                    let row = v["rowSource"].as_str();
                    if v["origin"]["kind"] != "human"
                        || matches!(row, Some("harness" | "local" | "hook"))
                    {
                        continue;
                    }
                    (&v["timestamp"], &v["message"]["content"], true, true)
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
            if v["type"] != "USER_INPUT" {
                continue;
            }
            if let Some((time, w)) = agy_verified_line(agy, &v, &mut agy_seen, None) {
                owner.push(OwnerLine {
                    command: None,
                    words: w.to_owned(),
                    at: at_second(time).map(str::to_owned),
                    first_answer: None,
                });
            }
            continue;
        };
        let (Some(w), Some(_)) = (said_text(said, allow_list), record_epoch(time)) else {
            continue;
        };
        let Some((name, w)) = user_said(w, by_user, false) else {
            continue;
        };
        owner.push(OwnerLine {
            command: name.map(str::to_owned),
            words: w.to_owned(),
            at: None,
            first_answer: None,
        });
    }
    ParsedRecord { owner, machine }
}
/// What `Stop` stores for the unverified prompt `(words, truncated)` when the parsed session
/// record lines hold its line (R28): the words and whether they are cut, and the name when a line
/// is marked as that command, which goes before any other line. When `said_at` is `Some`, an owner
/// line whose first main-thread answer is earlier than `said_at` (or any answered line when
/// `said_at` cannot be read) is skipped; when `None`, answered lines count too.
fn settled(
    lines: &[OwnerLine],
    words: &str,
    truncated: bool,
    said_at: Option<&str>,
) -> Option<(String, bool, Option<String>)> {
    let req_secs = said_at.map(crate::watch::epoch);
    let eligible = |line: &OwnerLine| match (line.first_answer, req_secs) {
        (None, _) | (_, None) => true,
        (Some(ans), Some(Some(req))) => ans >= req,
        (Some(_), Some(None)) => false,
    };
    let mut whole: Option<(String, bool, &str)> = None;
    for line in lines {
        if !eligible(line) {
            continue;
        }
        if let Some(name) = &line.command {
            if is_command(words, truncated, name, &line.words) {
                let (text, cut) = bound(line.words.clone());
                return Some((text, cut, Some(name.clone())));
            }
        } else if whole.is_none() {
            let (text, cut) = bound(line.words.clone());
            if text == words && cut == truncated {
                whole = Some((text, cut, &line.words));
            }
        }
    }
    if let Some((_, _, raw)) = whole {
        // When a prompt was cut only by trailing whitespace, the unmarked copy still holds it.
        for line in lines {
            if !eligible(line) {
                continue;
            }
            if let Some(name) = &line.command
                && let Some(after) = raw.strip_prefix(name.as_str())
                && after.starts_with(|c: char| c.is_ascii_whitespace())
                && after.trim() == line.words
            {
                let (text, cut) = bound(line.words.clone());
                return Some((text, cut, Some(name.clone())));
            }
        }
    }
    whole.map(|(text, cut, _)| (text, cut, None))
}
#[derive(Clone, Copy)]
enum AgyLine {
    Free,
    Used,
    Unknown,
}
/// Finds and claims the first eligible Antigravity `USER_INPUT` line matching `(words, truncated)`
/// that is not more than `AGY_HOOK_FRESH_SECS` older than `said_at` (allowing up to
/// `AGY_HISTORY_CLOCK_SKEW_SECS` when `said_at` trails `created_at`), has no verified request yet
/// in the store (`agy_line_use`, current or superseded, any caller), and has not been used in this
/// call. Stops on an unanswered store check or missing `at` (R30). Returns `(text, cut, line_at)`.
fn claim_agy_line(
    s: &mut impl System,
    store: Option<&str>,
    path: &str,
    (lines, states): (&[OwnerLine], &mut [AgyLine]),
    (words, truncated, said_at): (&str, bool, &str),
) -> Option<(String, bool, String)> {
    let req_secs = crate::watch::epoch(said_at);
    for (line, state) in lines.iter().zip(states.iter_mut()) {
        let eligible = match (line.first_answer, req_secs) {
            (None, _) => true,
            (Some(ans), Some(req)) => ans >= req,
            (Some(_), None) => false,
        };
        if !eligible {
            continue;
        }
        let (text, cut) = bound(line.words.clone());
        if text != words || cut != truncated {
            continue;
        }
        let Some(at) = line.at.as_deref() else {
            *state = AgyLine::Unknown;
            return None;
        };
        let said_at_z = format!("{at}Z");
        let fresh = match (crate::watch::epoch(&said_at_z), req_secs) {
            (Some(line_secs), Some(req_secs)) => match req_secs.checked_sub(line_secs) {
                Some(age) => age <= AGY_HOOK_FRESH_SECS,
                None => line_secs.saturating_sub(req_secs) <= AGY_HISTORY_CLOCK_SKEW_SECS,
            },
            _ => false,
        };
        if !fresh {
            continue;
        }
        match *state {
            AgyLine::Used => continue,
            AgyLine::Unknown => return None,
            AgyLine::Free => {}
        }
        match agy_line_use(s, store, path, &said_at_z, (&text, cut)) {
            Ok(LineUse::Used { .. }) => {
                *state = AgyLine::Used;
                continue;
            }
            Ok(LineUse::Unused) => {
                *state = AgyLine::Used;
                return Some((text, cut, at.to_owned()));
            }
            Err(()) => {
                *state = AgyLine::Unknown;
                return None;
            }
        }
    }
    None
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
    preloaded: Option<&'a [u8]>,
}
/// Re-reads the admitted session record (unless `preloaded`) and supersedes each current
/// unverified hook record of `session` (except `skip`, if given) whose user line is now present
/// in the record with a verified one (the words that line settles, same `said_at` for Claude Code
/// or the line's `<at>Z` for Antigravity, carrying over any existing route). When `limit` is set,
/// begins no further request once that duration has
/// passed since settling began by `s.now()`; any request already begun is finished.
/// Returns `Err(())` only when the store search fails.
fn upgrade_unverified_hook_records(
    s: &mut impl System,
    store: Option<&str>,
    cfg: Settle<'_>,
) -> Result<Vec<Settled>, ()> {
    let Settle {
        session,
        path,
        claude,
        skip,
        limit,
        preloaded,
    } = cfg;
    let Some(path) = path.filter(|p| admitted(s, p)) else {
        return Ok(vec![]);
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
        return Ok(vec![]);
    }
    let agy_target = if claude {
        None
    } else {
        let Some(target) = agy_brain_target(s, path).filter(|t| t.1 == session) else {
            return Ok(vec![]);
        };
        Some(target)
    };
    let loaded;
    let bytes = match preloaded {
        Some(bytes) => bytes,
        None => {
            let Ok(bytes) = s.read(path) else {
                return Ok(vec![]);
            };
            loaded = bytes;
            &loaded
        }
    };
    let parsed = match agy_target {
        None => parsed_record_lines(bytes, true, None),
        Some(target) => {
            let read = |q: &str| s.read(q);
            let agy = AgySidecars::new(target, path, &read);
            parsed_record_lines(bytes, false, Some(&agy))
        }
    };
    unverified.sort_by_key(|o| {
        (
            o.1["said_at"].as_str().unwrap_or_default().to_owned(),
            o.0.clone(),
        )
    });
    let actor = hook_actor(session);
    let mut agy_states = vec![AgyLine::Free; if claude { 0 } else { parsed.owner.len() }];
    let mut replaced = vec![];
    for (old_key, f) in unverified {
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
        let matched = if claude {
            settled(&parsed.owner, words, truncated, Some(said_at))
                .map(|(text, cut, cmd)| (text, cut, cmd, said_at.to_owned()))
        } else {
            claim_agy_line(
                s,
                store,
                path,
                (&parsed.owner, &mut agy_states),
                (words, truncated, said_at),
            )
            .map(|(text, cut, line_at)| (text, cut, None, format!("{line_at}Z")))
        };
        let Some((text, truncated, command, new_said_at)) = matched else {
            if claude
                && route.is_none()
                && settled(&parsed.owner, words, truncated, None).is_none()
                && let Some(why) = by_machine(&parsed.machine, words, truncated, said_at)
            {
                let _ = store::set_request_aside(
                    s,
                    store,
                    &actor,
                    format!("{rid_base}-aside"),
                    (&old_key, why),
                );
            }
            continue;
        };
        let w = Words {
            text,
            verified: true,
            truncated,
            record: Some(path.to_owned()),
            said_at: new_said_at.clone(),
        };
        let runtime = f["runtime"].as_str();
        let reading = hook_reading(command.as_deref());
        let mut p = params(&w, (&reading, kind, topic), session, runtime);
        p["request"] = id("request", &old_key);
        let Ok(applied) = store::supersede_request(s, store, &actor, format!("{rid_base}-sup"), p)
        else {
            continue;
        };
        let Some(new_key) = applied
            .created()
            .and_then(|i| i["native_key"].as_str())
            .map(str::to_owned)
        else {
            continue;
        };
        let mut route_lost = route.is_some();
        if let Ok(back) = read_back(s, store, (topic, &new_said_at), &new_key)
            && back["words"].as_str() == Some(w.text.as_str())
        {
            route_lost = match route {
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
    Ok(replaced)
}
/// `Stop` (R28, R30 (b)): settles the current unverified hook records of `session` whose line is now in
/// `path`; it advises nothing, and a failed search leaves them for the next call.
fn settle_at_stop(
    s: &mut impl System,
    store: Option<&str>,
    session: &Value,
    path: &Value,
    claude: bool,
) {
    let Some(session) = session.as_str().filter(|id| !id.is_empty()) else {
        return;
    };
    let _ = upgrade_unverified_hook_records(
        s,
        store,
        Settle {
            session,
            path: path.as_str(),
            claude,
            skip: None,
            limit: None,
            preloaded: None,
        },
    );
}
/// The bound of each call of `file_at_stop`, and the time after which it begins no other.
const FILE_CALL_MS: u64 = 3_000;
const FILE_BUDGET: Duration = Duration::from_secs(5);
/// How Claude Code names the directory of a session's records: the path with every other byte than an ASCII letter or
/// digit as `-`.
fn record_folder(dir: &str) -> String {
    let keep = |c: char| if c.is_ascii_alphanumeric() { c } else { '-' };
    dir.chars().map(keep).collect()
}
/// The directory the session of a Claude Code record was opened in, then the directory of every line a person typed;
/// empty when the record does not say one of them for certain.
fn typed_in(path: &str, bytes: &[u8]) -> Vec<String> {
    let folder = path.rsplit('/').nth(1).unwrap_or_default();
    let mut dirs: Vec<String> = vec![];
    for line in bytes.split(|b| *b == b'\n') {
        // Only the lines that can matter are parsed: a record may hold hundreds of megabytes.
        let human = std::str::from_utf8(line).is_ok_and(|l| l.contains("\"human\""));
        if !human && !dirs.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let cwd = v["cwd"].as_str();
        if dirs.is_empty()
            && let Some(opened) = cwd
        {
            if record_folder(opened) != folder {
                return vec![];
            }
            dirs.push(opened.to_owned());
        }
        if v["origin"]["kind"] == "human" || v["attachment"]["origin"]["kind"] == "human" {
            match cwd {
                Some(cwd) if !dirs.is_empty() => dirs.push(cwd.to_owned()),
                _ => return vec![],
            }
        }
    }
    dirs
}
/// The directories an Antigravity hook names: its workspaces and, when given, `cwd`.
fn workspaces(r: &Value) -> Vec<String> {
    let named = r["workspacePaths"].as_array().into_iter().flatten();
    let mut dirs: Vec<String> = named
        .map(|v| v.as_str().unwrap_or_default().to_owned())
        .collect();
    if !dirs.is_empty()
        && let Some(cwd) = r["cwd"].as_str()
    {
        dirs.push(cwd.to_owned());
    }
    dirs
}
/// `Stop` (R37): files the session's verified hook records that nobody has routed under the intent of the one program
/// in whose home the whole session was typed, when that intent is confirmed. Any doubt and any failure leaves them
/// unfiled, where the brief counts them (`specs/ap/status.md` R63).
fn file_at_stop(s: &mut impl System, store: Option<&str>, r: &Value, claude: bool) {
    let (session, path) = match claude {
        true => (&r["session_id"], &r["transcript_path"]),
        false => (&r["conversationId"], &r["transcriptPath"]),
    };
    let (Some(session), Some(path)) = (
        session.as_str().filter(|id| !id.is_empty()),
        path.as_str().filter(|p| admitted(s, p)),
    ) else {
        return;
    };
    let Table::Rows(programs) = programs::read(s) else {
        return;
    };
    // Most sessions end here, before anything else is read.
    let folder = path.rsplit('/').nth(1).unwrap_or_default();
    let may = |home: &str| folder.starts_with(&record_folder(home));
    if claude && !programs.iter().any(|p| may(&p.directory)) {
        return;
    }
    let start = s.now();
    let eq = |k: &str, v: &str| json!({"eq": [k, v]});
    let mine = vec![
        eq("session", session),
        eq("status", "current"),
        eq("route", "unrouted"),
    ];
    let select = [
        "session",
        "status",
        "route",
        "words_verified",
        "reading",
        "topic",
    ];
    let Ok((mut rows, _, _)) = store::one_page(s, store, "request", mine, &select, FILE_CALL_MS)
    else {
        return;
    };
    rows.retain(|(_, f)| {
        f["session"] == session
            && f["status"] == "current"
            && f["route"] == "unrouted"
            && f["words_verified"] == true
            && f["reading"]
                .as_str()
                .is_some_and(|t| t.starts_with(HOOK_READING))
    });
    if rows.is_empty() {
        return;
    }
    let dirs = match claude {
        true => s.read(path).map_or(vec![], |bytes| typed_in(path, &bytes)),
        false => workspaces(r),
    };
    let Some(program) = programs::at_home(&programs, &dirs) else {
        return;
    };
    // An Antigravity record names no directory and the hook only those of now: the topic says where each was typed.
    let home = hook_topic(s, &json!({"cwd": program.directory}));
    rows.retain(|(_, f)| claude || f["topic"] == home);
    if rows.is_empty() {
        return;
    }
    // Only into a confirmed intent: an order routed to an open one could confirm it. A later amendment is newer than
    // these words, and the store refuses an older word (`by_older_than_amendment`).
    let confirmed = vec![eq("status", "confirmed")];
    let select = ["status"];
    let confirmed = store::one_page(s, store, "intent", confirmed, &select, FILE_CALL_MS);
    if !confirmed.is_ok_and(|(rows, qualified, _)| {
        let is = |(k, f): &Found| *k == program.intent && f["status"] == "confirmed";
        qualified && rows.iter().any(is)
    }) {
        return;
    }
    let actor = hook_actor(session);
    for (key, _) in rows {
        if s.now().saturating_duration_since(start) >= FILE_BUDGET {
            return;
        }
        let rid = &digest(format!("{session}\n{key}").as_bytes())[..32];
        let to = json!({"request": id("request", &key), "subject": id("intent", &program.intent)});
        let body = store::body(&actor, "route_request", format!("hook-f-{rid}"), to);
        let apply = ["action", "apply", "--client", "ap"];
        let _ = store::call_in(s, store, &apply, &body, (0, FILE_CALL_MS));
    }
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
mod agy_tests {
    use super::*;

    // spec: specs/ap/request.md#R32
    // spec: specs/ap/watch.md#R50
    #[test]
    fn mask_removes_a_google_client_secret_and_keeps_its_prefix_in_prose() {
        let secret = ["GOC", "SPX-", &"Gs6Marker".repeat(3), "_"].concat();
        let masked = mask_secrets(&format!("비밀 {secret}, then\n{secret}"));
        assert_eq!(
            masked,
            "비밀 [removed: google client secret], then\n[removed: google client secret]"
        );
        assert_eq!(mask_secrets(&masked), masked);
        // The prefix alone and a run one byte short are kept as they are.
        let short = &secret[..secret.len() - 1];
        for kept in ["it begins GOCSPX- and goes on", "GOCSPX", short] {
            assert_eq!(mask_secrets(kept), kept);
        }
    }

    // spec: specs/ap/request.md#R7
    #[test]
    fn agy_history_count_matches_late_delivery_and_rejects_extra_copies() {
        let record =
            "/h/.gemini/antigravity-cli/brain/conv-1/.system_generated/logs/transcript.jsonl";
        let history = "/h/.gemini/antigravity-cli/history.jsonl".to_owned();
        let full =
            "/h/.gemini/antigravity-cli/brain/conv-1/.system_generated/logs/transcript_full.jsonl"
                .to_owned();
        let hline = |display: &str, at: &str| {
            let ms = crate::watch::epoch(at).unwrap() * 1000;
            json!({"display": display, "timestamp": ms, "conversationId": "conv-1"})
        };
        let uline = |step: u64, source: &str, at: &str, content: &str| {
            json!({"step_index": step, "source": source, "type": "USER_INPUT",
                "created_at": at, "content": format!("<USER_REQUEST>\n{content}\n</USER_REQUEST>")})
        };
        let to_bytes = |rows: &[Value]| {
            let mut out = Vec::new();
            for row in rows {
                out.extend(serde_json::to_vec(row).unwrap());
                out.push(b'\n');
            }
            out
        };
        let words = "approved";

        // 1. Typed at 10:00:00, delivered at 10:20:00: verified in all three readers.
        let rec = to_bytes(&[uline(0, "USER_EXPLICIT", "2026-11-16T10:20:00Z", words)]);
        let hist = to_bytes(&[hline(words, "2026-11-16T10:00:00Z")]);
        let files = std::collections::HashMap::from([(history.clone(), hist)]);
        let read = |p: &str| {
            files
                .get(p)
                .cloned()
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
        };
        let agy = AgySidecars::new((history.clone(), "conv-1"), record, &read);
        assert_eq!(
            from_record(&rec, "2026-11-16T10:20:00", Some(&agy)).unwrap(),
            words
        );
        assert_eq!(
            agy_prompt_line(&rec, words, Some(&agy)),
            Some(("2026-11-16T10:20:00".to_owned(), false))
        );
        assert_eq!(parsed_record_lines(&rec, false, Some(&agy)).owner.len(), 1);

        // 2. Typed once, two lines with the same words: first verified, second not, in all three.
        let two = to_bytes(&[
            uline(0, "USER_EXPLICIT", "2026-11-16T10:00:00Z", words),
            uline(1, "USER_EXPLICIT", "2026-11-16T10:20:00Z", words),
        ]);
        assert_eq!(
            from_record(&two, "2026-11-16T10:00:00", Some(&agy)).unwrap(),
            words
        );
        assert_eq!(
            from_record(&two, "2026-11-16T10:20:00", Some(&agy))
                .unwrap_err()
                .code,
            "words_not_found"
        );
        assert_eq!(agy_prompt_line(&two, words, Some(&agy)), None);
        assert_eq!(parsed_record_lines(&two, false, Some(&agy)).owner.len(), 1);

        // 3. Typed twice: both lines verified in all three readers.
        let hist2 = to_bytes(&[
            hline(words, "2026-11-16T10:00:00Z"),
            hline(words, "2026-11-16T10:15:00Z"),
        ]);
        let files2 = std::collections::HashMap::from([(history.clone(), hist2)]);
        let read2 = |p: &str| {
            files2
                .get(p)
                .cloned()
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
        };
        let agy2 = AgySidecars::new((history.clone(), "conv-1"), record, &read2);
        assert_eq!(
            from_record(&two, "2026-11-16T10:00:00", Some(&agy2)).unwrap(),
            words
        );
        assert_eq!(
            from_record(&two, "2026-11-16T10:20:00", Some(&agy2)).unwrap(),
            words
        );
        assert_eq!(
            agy_prompt_line(&two, words, Some(&agy2)),
            Some(("2026-11-16T10:20:00".to_owned(), false))
        );
        assert_eq!(parsed_record_lines(&two, false, Some(&agy2)).owner.len(), 2);

        // 4. Earlier USER_INPUT with another source (truncated, resolved via transcript_full.jsonl)
        // still counts for k, so the second USER_EXPLICIT line is not verified by one history line.
        let trunc_other = json!({
            "step_index": 0, "source": "OTHER", "type": "USER_INPUT",
            "created_at": "2026-11-16T10:00:00Z", "content": "<USER_REQUEST>\ncut...",
            "truncated_fields": ["content"]
        });
        let mixed = to_bytes(&[
            trunc_other,
            uline(1, "USER_EXPLICIT", "2026-11-16T10:20:00Z", words),
        ]);
        let full_bytes = to_bytes(&[uline(0, "OTHER", "2026-11-16T10:00:00Z", words)]);
        let files3 = std::collections::HashMap::from([
            (
                history.clone(),
                to_bytes(&[hline(words, "2026-11-16T10:00:00Z")]),
            ),
            (full, full_bytes),
        ]);
        let read3 = |p: &str| {
            files3
                .get(p)
                .cloned()
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
        };
        let agy3 = AgySidecars::new((history, "conv-1"), record, &read3);
        assert_eq!(
            from_record(&mixed, "2026-11-16T10:20:00", Some(&agy3))
                .unwrap_err()
                .code,
            "words_not_found"
        );
        assert_eq!(agy_prompt_line(&mixed, words, Some(&agy3)), None);
        assert_eq!(
            parsed_record_lines(&mixed, false, Some(&agy3)).owner.len(),
            0
        );

        // 5. Two long messages sharing their first 4,000 bytes are not the same words in history.
        let prefix = "a".repeat(25_000);
        let long_a = format!("{prefix}-A");
        let long_b = format!("{prefix}-B");
        let long_rec = to_bytes(&[uline(0, "USER_EXPLICIT", "2026-11-16T10:00:00Z", &long_b)]);
        let long_files = std::collections::HashMap::from([(
            "/h/.gemini/antigravity-cli/history.jsonl".to_owned(),
            to_bytes(&[hline(&long_a, "2026-11-16T10:00:00Z")]),
        )]);
        let long_read = |p: &str| {
            long_files
                .get(p)
                .cloned()
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
        };
        let agy_long = AgySidecars::new(
            (
                "/h/.gemini/antigravity-cli/history.jsonl".to_owned(),
                "conv-1",
            ),
            record,
            &long_read,
        );
        assert_eq!(
            from_record(&long_rec, "2026-11-16T10:00:00", Some(&agy_long))
                .unwrap_err()
                .code,
            "words_not_found"
        );
        assert_eq!(agy_prompt_line(&long_rec, &long_b, Some(&agy_long)), None);

        // 6. On an Antigravity path, Claude-form `user` lines do not count even with `origin.kind` `human`.
        let claude_line = to_bytes(&[json!({
            "type": "user", "timestamp": "2026-11-16T10:00:00Z",
            "origin": {"kind": "human"}, "message": {"content": words}
        })]);
        assert_eq!(
            from_record(&claude_line, "2026-11-16T10:00:00", Some(&agy))
                .unwrap_err()
                .code,
            "words_not_found"
        );

        // 7. `agy_prompt_line` accepts blank lines but returns `None` on a malformed trailing line
        // instead of vouching through an earlier valid `USER_INPUT`.
        let mut with_blank = rec.clone();
        with_blank.extend_from_slice(b"\n   \n");
        assert_eq!(
            agy_prompt_line(&with_blank, words, Some(&agy)),
            Some(("2026-11-16T10:20:00".to_owned(), false))
        );
        let with_model = to_bytes(&[
            uline(0, "USER_EXPLICIT", "2026-11-16T10:20:00Z", words),
            json!({"step_index": 1, "source": "MODEL", "type": "GENERIC"}),
        ]);
        assert_eq!(
            agy_prompt_line(&with_model, words, Some(&agy)),
            Some(("2026-11-16T10:20:00".to_owned(), true))
        );
        let model_then_user = to_bytes(&[
            uline(0, "USER_EXPLICIT", "2026-11-16T10:00:00Z", words),
            json!({"step_index": 1, "source": "MODEL", "type": "GENERIC", "created_at": "2026-11-16T10:00:05Z"}),
            uline(2, "USER_EXPLICIT", "2026-11-16T10:20:00Z", words),
        ]);
        assert_eq!(
            agy_prompt_line(&model_then_user, words, Some(&agy2)),
            Some(("2026-11-16T10:20:00".to_owned(), false))
        );
        let mut with_cut = rec;
        with_cut.extend_from_slice(br#"{"type":"USER_INPUT","content":"<USER_REQUEST>\ncut"#);
        assert_eq!(agy_prompt_line(&with_cut, words, Some(&agy)), None);
    }

    // spec: specs/ap/request.md#R28
    // spec: specs/ap/request.md#R30
    #[test]
    fn agy_owner_line_answered_before_said_at_does_not_settle_later_request() {
        let record =
            "/h/.gemini/antigravity-cli/brain/conv-1/.system_generated/logs/transcript.jsonl";
        let history = "/h/.gemini/antigravity-cli/history.jsonl".to_owned();
        let to_bytes = |rows: &[Value]| {
            let mut out = Vec::new();
            for row in rows {
                out.extend(serde_json::to_vec(row).unwrap());
                out.push(b'\n');
            }
            out
        };
        let words = "approved";
        let typed = json!({
            "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT",
            "created_at": "2026-11-16T10:00:00Z",
            "content": format!("<USER_REQUEST>\n{words}\n</USER_REQUEST>")
        });
        let hist = to_bytes(&[json!({
            "display": words,
            "timestamp": crate::watch::epoch("2026-11-16T10:00:00Z").unwrap() * 1000,
            "conversationId": "conv-1"
        })]);
        let files = std::collections::HashMap::from([(history.clone(), hist)]);
        let read = |p: &str| {
            files
                .get(p)
                .cloned()
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
        };
        let agy = AgySidecars::new((history, "conv-1"), record, &read);
        let ans_secs = crate::watch::epoch("2026-11-16T10:00:05Z").unwrap();

        // Both observed model line types (`PLANNER_RESPONSE`, `GENERIC`) stamp `first_answer`,
        // so a request said at 10:00:01 settles while one said at 10:20:00 does not.
        for kind in ["PLANNER_RESPONSE", "GENERIC"] {
            let answer = json!({
                "step_index": 1, "source": "MODEL", "type": kind,
                "created_at": "2026-11-16T10:00:05Z"
            });
            let rec = to_bytes(&[typed.clone(), answer]);
            let parsed = parsed_record_lines(&rec, false, Some(&agy));
            assert_eq!(parsed.owner.len(), 1, "{kind}");
            assert_eq!(parsed.owner[0].first_answer, Some(ans_secs), "{kind}");
            assert!(
                settled(&parsed.owner, words, false, Some("2026-11-16T10:00:01Z")).is_some(),
                "{kind}: 10:00:01 settles"
            );
            assert!(
                settled(&parsed.owner, words, false, Some("2026-11-16T10:20:00Z")).is_none(),
                "{kind}: 10:20:00 does not settle"
            );
        }

        // `SYSTEM` and `SYSTEM_SDK` lines alone are not answers.
        for src in ["SYSTEM", "SYSTEM_SDK"] {
            let sys = json!({
                "step_index": 1, "source": src, "type": "GENERIC",
                "created_at": "2026-11-16T10:00:05Z"
            });
            let rec = to_bytes(&[typed.clone(), sys]);
            let parsed = parsed_record_lines(&rec, false, Some(&agy));
            assert_eq!(parsed.owner.len(), 1, "{src}");
            assert_eq!(parsed.owner[0].first_answer, None, "{src}");
            assert!(
                settled(&parsed.owner, words, false, Some("2026-11-16T10:20:00Z")).is_some(),
                "{src}: system line does not block settling"
            );
        }
    }
}
