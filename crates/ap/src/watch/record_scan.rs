//! The detector `transcripts` of `ap watch` (`specs/ap/watch.md` R50): the session records of this
//! host's Claude Code and Antigravity sessions under the four record roots of
//! `specs/ap/request.md` R25, judged line by line by the five forms of `scan` that pass `keep` and by
//! two forms of pasted sign-in output and a Google OAuth client secret. Only the bytes a record added since the last pass are read,
//! at most `BOUND` bytes per pass. Record bytes are held in memory only: of a hit only its path,
//! its line and its form are kept.
use super::{EVIDENCE, Read, Reading, SUMMARY, Severity, Signal, cut, key, refusal};
use crate::host::{System, digest, effective_uid, id, new_session_id};
use crate::scan;
use crate::store::{
    self,
    work::{Action, actions},
};
use serde_json::{Map, Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{ErrorKind, Read as _, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// The record roots under the home of the effective user (`specs/ap/request.md` R25).
pub const ROOTS: [&str; 4] = [
    ".claude/projects",
    ".gemini/antigravity-cli/brain",
    ".gemini/antigravity/brain",
    ".gemini/antigravity-ide/brain",
];
/// A record is a source while it was modified within this many seconds of the pass.
pub const WINDOW: u64 = 30 * 86_400;
/// The most bytes of records one pass reads.
pub const BOUND: u64 = 256 * 1024 * 1024;
/// The bytes read from a record at once.
const CHUNK: usize = 4 * 1024 * 1024;
/// The most hits an evidence names.
const NAMED: usize = 10;
/// The two forms of pasted sign-in output.
pub const OAUTH_CODE: &str = "oauth code";
pub const ENCODED_TOKEN: &str = "encoded token";
/// The form of a Google OAuth client secret.
pub const GOOGLE_SECRET: &str = "google client secret";
/// Every form, in the order a line is judged and signals are yielded.
pub const FORMS: [&str; 8] = [
    "private_key",
    "github_token",
    "model_key",
    "tailnet_key",
    "assigned_value",
    OAUTH_CODE,
    ENCODED_TOKEN,
    GOOGLE_SECRET,
];
const FORMS_VERSION: u64 = 2;
/// An assigned value with one of these endings is the name of a file.
const FILE_ENDINGS: [&[u8]; 10] = [
    b".json", b".md", b".txt", b".log", b".lnk", b".py", b".rs", b".ts", b".sh", b".sql",
];
/// The members of a decoded token object that make it a secret.
const TOKEN_MEMBERS: [&str; 4] = ["client_secret", "refresh_token", "access_token", "id_token"];

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}
fn base62_6(mut n: u32) -> [u8; 6] {
    const ABC: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut out = [b'0'; 6];
    for slot in out.iter_mut().rev() {
        *slot = ABC[(n % 62) as usize];
        n /= 62;
    }
    out
}
fn key_body(v: &[u8]) -> bool {
    let Some(close) = v
        .get(11..)
        .and_then(|r| r.windows(5).position(|w| w == b"-----"))
    else {
        return false;
    };
    let (mut i, mut run) = (11 + close + 5, 0);
    while i < v.len() {
        if v[i] == b'\\' {
            // An escaped slash belongs to the key; an escaped line end or any other parts it.
            i += v[i..].iter().take_while(|b| **b == b'\\').count();
            match v.get(i) {
                Some(b'/') => {}
                Some(b) if b"nrtbf".contains(b) => (run, i) = (0, i + 1),
                _ => run = 0,
            }
        } else if v[i].is_ascii_alphanumeric() || v[i] == b'+' || v[i] == b'/' {
            run += 1;
            if run >= 40 {
                return true;
            }
            i += 1;
        } else {
            (run, i) = (0, i + 1);
        }
    }
    false
}
/// Second look for a `scan::spans` hit (R50 (b)); `scan.rs` stays wide for PRs and requests.
fn keep(line: &[u8], s: scan::Span) -> bool {
    let v = &line[s.start..s.end];
    match s.form {
        "github_token" if v.starts_with(b"github_pat_") => v.len() >= 93,
        "github_token" => {
            v.len() > 40 || (v.len() == 40 && base62_6(crc32(&v[4..34])) == v[34..40])
        }
        // Inside a base64 text: at least 40 bytes of it on both sides.
        "model_key" if v.starts_with(b"AIza") => {
            let b64 = |b: &&u8| b.is_ascii_alphanumeric() || b"+/".contains(b);
            line[..s.start].iter().rev().take_while(b64).count() < 40
                || line[s.end..].iter().take_while(b64).count() < 40
        }
        "assigned_value" => !FILE_ENDINGS.iter().any(|e| v.ends_with(e)),
        "private_key" => key_body(v),
        _ => true,
    }
}

fn name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}
fn base64_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"+/-_".contains(&b)
}
/// The exclusive end offset of a `4/0` OAuth code at `i`, standing apart from base64 on both
/// sides: the byte before `4` is not one of A-Z a-z 0-9 + / (or the line begins there), and the run
/// ends at a byte that is not one of A-Z a-z 0-9 _ - + / = (or the line ends). So `4/0` inside
/// base64 data, such as a pasted image, is no hit.
fn oauth_code_end(line: &[u8], i: usize, min_tail: usize) -> Option<usize> {
    let before = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
    let after = |b: u8| name_byte(b) || b"+/=".contains(&b);
    if !line[i..].starts_with(b"4/0") || (i > 0 && before(line[i - 1])) {
        return None;
    }
    let start = i + 3;
    let n = line[start..].iter().take_while(|b| name_byte(**b)).count();
    (n >= min_tail && line.get(start + n).is_none_or(|b| !after(*b))).then_some(start + n)
}
fn oauth_code(line: &[u8]) -> bool {
    (0..line.len()).any(|i| oauth_code_end(line, i, 57).is_some())
}
/// The six bits of a base64 or base64url byte.
fn sextet(b: u8) -> Option<u32> {
    let v = match b {
        b'A'..=b'Z' => b - b'A',
        b'a'..=b'z' => b - b'a' + 26,
        b'0'..=b'9' => b - b'0' + 52,
        b'+' | b'-' => 62,
        b'/' | b'_' => 63,
        _ => return None,
    };
    Some(u32::from(v))
}
/// The decoding of a run of base64 or base64url bytes without padding; None for a run whose length
/// leaves one byte over.
fn decode(run: &[u8]) -> Option<Vec<u8>> {
    if run.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(run.len() / 4 * 3 + 2);
    for group in run.chunks(4) {
        let mut bits = 0u32;
        for b in group {
            bits = bits << 6 | sextet(*b)?;
        }
        for _ in group.len()..4 {
            bits <<= 6;
        }
        let bytes = bits.to_be_bytes();
        out.extend_from_slice(&bytes[1..group.len()]);
    }
    Some(out)
}
/// Whether the run decodes to a JSON object with a member of `TOKEN_MEMBERS`.
fn token_object(run: &[u8]) -> bool {
    let Some(decoded) = decode(run) else {
        return false;
    };
    serde_json::from_slice::<Map<String, Value>>(&decoded)
        .is_ok_and(|o| TOKEN_MEMBERS.iter().any(|m| o.contains_key(*m)))
}
/// The exclusive end offset of an `encoded token` starting at `i`: a run of at least 40 base64 or
/// base64url bytes beginning `eyJ` whose decoding is a JSON object with a member of
/// `TOKEN_MEMBERS`. A run begins where the byte before is not of the alphabet, or after a JSON
/// escape of one letter (`\n`, `\t`, `\r`, `\b`, `\f`), since a record holds pasted text as a JSON
/// string.
pub(crate) fn encoded_token_end(line: &[u8], i: usize) -> Option<usize> {
    let begins = i == 0
        || !base64_byte(line[i - 1])
        || (i >= 2 && line[i - 2] == b'\\' && b"ntrbf".contains(&line[i - 1]));
    if !line[i..].starts_with(b"eyJ") || !begins {
        return None;
    }
    let n = line[i..].iter().take_while(|b| base64_byte(**b)).count();
    (n >= 40 && token_object(&line[i..i + n])).then_some(i + n)
}
fn encoded_token(line: &[u8]) -> bool {
    (0..line.len()).any(|i| encoded_token_end(line, i).is_some())
}
/// The exclusive end offset of a Google OAuth client secret at `i`: `GOCSPX-` and the whole run of
/// at least 28 bytes of A-Z a-z 0-9 _ - after it, so the prefix alone is none. The byte before is
/// not asked: in a record it is often the letter of a JSON escape (`\n`).
pub(crate) fn google_secret_end(line: &[u8], i: usize) -> Option<usize> {
    let body = line[i..].strip_prefix(b"GOCSPX-")?;
    let n = body.iter().take_while(|b| name_byte(**b)).count();
    (n >= 28).then_some(i + 7 + n)
}
fn google_secret(line: &[u8]) -> bool {
    (0..line.len()).any(|i| google_secret_end(line, i).is_some())
}
/// Whether a line holds `f` by the forms as they were before `keep`: the triage compares a hit
/// that stands from them too.
fn wide(line: &[u8], f: &str) -> bool {
    let code = || (0..line.len()).any(|i| oauth_code_end(line, i, 20).is_some());
    scan::form(line)
        .or_else(|| code().then_some(OAUTH_CODE))
        .or_else(|| encoded_token(line).then_some(ENCODED_TOKEN))
        == Some(f)
}
/// The form a line of a record holds: the first of `scan`'s whose span passes `keep`, else
/// `oauth code`, else `encoded token`, else `google client secret`; a line yields at most one hit.
pub fn form(line: &[u8]) -> Option<&'static str> {
    if scan::form(line).is_some() {
        let all = scan::spans(line);
        for name in &FORMS[..5] {
            if all.iter().any(|s| s.form == *name && keep(line, *s)) {
                return Some(name);
            }
        }
    }
    oauth_code(line)
        .then_some(OAUTH_CODE)
        .or_else(|| encoded_token(line).then_some(ENCODED_TOKEN))
        .or_else(|| google_secret(line).then_some(GOOGLE_SECRET))
}

/// A record of the window: its path, modification time and size at the listing.
struct Record {
    path: String,
    mtime: i64,
    size: u64,
}
/// What `state.json` keeps of a record: the bytes scanned, the lines they hold, the hits, and
/// the `FORMS_VERSION` that judged them.
#[derive(Clone)]
struct Entry {
    length: u64,
    lines: u64,
    hits: Vec<(u64, &'static str)>,
    forms: Option<u64>,
}
impl Entry {
    fn of(v: &Value) -> Option<Entry> {
        let length = v.get("length")?.as_u64()?;
        let lines = v.get("lines")?.as_u64()?;
        let mut hits = vec![];
        for h in v.get("hits")?.as_array()? {
            let pair = h.as_array().filter(|p| p.len() == 2)?;
            let name = pair[1].as_str()?;
            hits.push((pair[0].as_u64()?, *FORMS.iter().find(|f| **f == name)?));
        }
        let forms = v.get("forms").and_then(Value::as_u64);
        Some(Entry {
            length,
            lines,
            hits,
            forms,
        })
    }
    fn value(&self) -> Value {
        let hits: Vec<Value> = self.hits.iter().map(|(l, f)| json!([l, f])).collect();
        let mut obj = json!({"length": self.length, "lines": self.lines, "hits": hits});
        if let (Some(forms), Some(m)) = (self.forms, obj.as_object_mut()) {
            m.insert("forms".into(), json!(forms));
        }
        obj
    }
}

/// The directory `<home>/<root>` when it and each component under the home are directories that
/// are not symbolic links; None when one is absent or is something else.
fn root_dir(home: &Path, root: &str) -> Result<Option<PathBuf>, String> {
    let mut dir = home.to_path_buf();
    for component in root.split('/') {
        dir.push(component);
        match fs::symlink_metadata(&dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Ok(None),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(format!("{} cannot be examined", dir.display())),
        }
    }
    Ok(Some(dir))
}
/// The records of the window under one root: every regular file whose name ends `.jsonl`, no
/// symbolic link followed. A directory that cannot be listed or an entry that cannot be examined
/// makes the detector unreadable; one that is gone since its listing is passed over.
fn list(root: PathBuf, now: u64, out: &mut Vec<Record>) -> Result<(), String> {
    let mut dirs = vec![root];
    while let Some(dir) = dirs.pop() {
        let unlisted = || format!("{} cannot be listed", dir.display());
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(unlisted()),
        };
        for entry in entries {
            let entry = entry.map_err(|_| unlisted())?;
            let path = entry.path();
            // `DirEntry::metadata` does not follow a symbolic link.
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(_) => return Err(format!("{} cannot be examined", path.display())),
            };
            if meta.is_dir() {
                dirs.push(path);
                continue;
            }
            let Some(text) = path.to_str() else {
                continue;
            };
            let recent = u64::try_from(meta.mtime()).is_ok_and(|t| now.saturating_sub(t) <= WINDOW);
            if meta.is_file() && text.ends_with(".jsonl") && recent {
                out.push(Record {
                    path: text.to_owned(),
                    mtime: meta.mtime(),
                    size: meta.len(),
                });
            }
        }
    }
    Ok(())
}

/// What the reading of a record from an offset gave.
struct Got {
    /// The bytes read.
    read: u64,
    /// The offset after the last line feed read.
    length: u64,
    lines: u64,
    hits: Vec<(u64, &'static str)>,
}
/// Reads at most `limit` bytes of `path` from `from` (line `lines` + 1 begins there), up to the end
/// of line `until` at most, and judges each line that ends with a line feed by `judge` (given the
/// line's number). None when the record is gone or is no longer a regular file.
fn read_from(
    path: &str,
    from: u64,
    limit: u64,
    lines: u64,
    until: u64,
    judge: impl Fn(u64, &[u8]) -> Option<&'static str>,
) -> Result<Option<Got>, String> {
    let unread = || format!("{path} cannot be read");
    let mut options = fs::OpenOptions::new();
    options.read(true);
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let mut file: File = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
            return Ok(None);
        }
        Err(_) => return Err(unread()),
    };
    if !file.metadata().map_err(|_| unread())?.is_file() {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(from)).map_err(|_| unread())?;
    let mut got = Got {
        read: 0,
        length: from,
        lines,
        hits: vec![],
    };
    let mut buf = vec![0u8; CHUNK];
    let mut carry: Vec<u8> = vec![];
    while got.read < limit && got.lines < until {
        let want = usize::try_from(limit - got.read).map_or(CHUNK, |l| l.min(CHUNK));
        let n = match file.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(unread()),
        };
        got.read += n as u64;
        let mut start = 0;
        while let Some(at) = buf[start..n].iter().position(|b| *b == b'\n') {
            if got.lines >= until {
                break;
            }
            let piece = &buf[start..start + at];
            let number = got.lines + 1;
            let (len, found) = if carry.is_empty() {
                (piece.len(), judge(number, piece))
            } else {
                carry.extend_from_slice(piece);
                let judged = (carry.len(), judge(number, &carry));
                carry.fill(0);
                carry.clear();
                judged
            };
            got.lines += 1;
            got.length += len as u64 + 1;
            if let Some(f) = found {
                got.hits.push((got.lines, f));
            }
            start += at + 1;
        }
        carry.extend_from_slice(&buf[start..n]);
    }
    buf.fill(0);
    carry.fill(0);
    Ok(Some(got))
}

/// Judges again every hit of an entry written under another or absent `FORMS_VERSION`: the
/// record's lines up to the last hit are read from 0 and each hit line is judged by `form`,
/// keeping or renaming the hit it yields now, or dropping it; lines without a hit gain none. Done
/// only when the record did not shrink and its scanned length fits in `left`.
fn rejudge(path: &str, e: &mut Entry, size: u64, left: u64) -> Result<Option<u64>, String> {
    if e.forms == Some(FORMS_VERSION) {
        return Ok(Some(0));
    }
    let marked: Vec<u64> = e.hits.iter().map(|h| h.0).collect();
    let Some(&until) = marked.iter().max() else {
        e.forms = Some(FORMS_VERSION);
        return Ok(Some(0));
    };
    if e.length > size || e.length > left {
        return Ok(Some(0));
    }
    let judge = |n: u64, line: &[u8]| marked.contains(&n).then(|| form(line)).flatten();
    let Some(got) = read_from(path, 0, e.length, 0, until, judge)? else {
        return Ok(None);
    };
    e.hits = e
        .hits
        .iter()
        .filter_map(|&(n, f)| {
            (n > got.lines)
                .then_some((n, f))
                .or_else(|| got.hits.iter().find(|h| h.0 == n).copied())
        })
        .collect();
    if got.lines >= until {
        e.forms = Some(FORMS_VERSION);
    }
    Ok(Some(got.read))
}

/// The scan of one pass: the member `transcripts` of `state.json` after it, the bytes it read, and
/// the paths of the window's records that have an entry, newest first.
pub struct Scanned {
    pub state: Value,
    pub read: u64,
    pub order: Vec<String>,
}
/// Lists the records of the window under `home` and reads, newest first and at most `bound` bytes
/// in all, what each added since its entry of `prior`: an unchanged size is not read, a grown one
/// is read from its scanned length, a shrunk or new one from 0. The hits of an entry
/// of older forms are judged again first (`rejudge`). A record not reached keeps its entry; one outside the window or
/// gone has none.
pub fn scan(home: &Path, now: u64, prior: Option<&Value>, bound: u64) -> Result<Scanned, String> {
    let mut records = vec![];
    for root in ROOTS {
        if let Some(dir) = root_dir(home, root)? {
            list(dir, now, &mut records)?;
        }
    }
    records.sort_by(|a, b| b.mtime.cmp(&a.mtime).then_with(|| a.path.cmp(&b.path)));
    let stored = prior.and_then(Value::as_object);
    let mut next = Map::new();
    let mut order = vec![];
    let mut read = 0u64;
    for r in &records {
        let mut old = stored.and_then(|m| m.get(&r.path)).and_then(Entry::of);
        if let Some(e) = old.as_mut() {
            match rejudge(&r.path, e, r.size, bound.saturating_sub(read))? {
                Some(n) => read += n,
                None => continue,
            }
        }
        let (from, lines, mut hits, forms) = match &old {
            Some(e) if e.length == r.size => {
                next.insert(r.path.clone(), e.value());
                order.push(r.path.clone());
                continue;
            }
            Some(e) if e.length < r.size => (e.length, e.lines, e.hits.clone(), e.forms),
            _ => (0, 0, vec![], Some(FORMS_VERSION)),
        };
        let left = bound.saturating_sub(read);
        if left == 0 {
            if let Some(e) = &old {
                next.insert(r.path.clone(), e.value());
                order.push(r.path.clone());
            }
            continue;
        }
        let limit = (r.size - from).min(left);
        let Some(got) = read_from(&r.path, from, limit, lines, u64::MAX, |_, l| form(l))? else {
            continue;
        };
        read += got.read;
        hits.extend(got.hits);
        let entry = Entry {
            length: got.length,
            lines: got.lines,
            hits,
            forms,
        };
        next.insert(r.path.clone(), entry.value());
        order.push(r.path.clone());
    }
    Ok(Scanned {
        state: Value::Object(next),
        read,
        order,
    })
}

/// The short digest of a record's path placed in a finding's signature so dismissing one record
/// does not mute another, without making the path or any secret readable.
pub fn path_digest(path: &str) -> String {
    digest(path.as_bytes())[..16].to_owned()
}
/// The signature of a hit of `form` in `path`: `secret <form> <path_digest>`.
pub fn signature(form: &str, path: &str) -> String {
    format!("secret {form} {}", path_digest(path))
}
/// Pairs `(legacy_signature, record_signature)` for hits already kept in `prior` before the move to
/// per-record signatures.
pub(crate) fn prior_signatures(prior: Option<&Value>) -> Vec<(String, String)> {
    let mut out = vec![];
    let Some(records) = prior.and_then(Value::as_object) else {
        return out;
    };
    for (path, v) in records {
        let Some(e) = Entry::of(v) else {
            continue;
        };
        for (_, f) in e.hits {
            out.push((format!("secret {f}"), signature(f, path)));
        }
    }
    out
}

fn counted(n: usize, one: &str) -> String {
    match n {
        1 => format!("1 {one}"),
        _ => format!("{n} {one}s"),
    }
}
/// One signal per form and record with a hit: `secret <form> <path_digest>`, severity `act`; the
/// evidence counts the record's hits and names up to 10 as `<path>:<line>`.
fn signals(scanned: &Scanned) -> Vec<Signal> {
    let mut out = vec![];
    for name in FORMS {
        for path in &scanned.order {
            let Some(e) = scanned.state.get(path).and_then(Entry::of) else {
                continue;
            };
            let lines: Vec<u64> = e.hits.iter().filter(|h| h.1 == name).map(|h| h.0).collect();
            if lines.is_empty() {
                continue;
            }
            let mut evidence = format!("{} in 1 record:", counted(lines.len(), "hit"));
            for (i, line) in lines.iter().take(NAMED).enumerate() {
                let hit = format!("{path}:{line}");
                let sep = if i == 0 { " " } else { ", " };
                if evidence.len() + sep.len() + hit.len() > EVIDENCE {
                    break;
                }
                evidence.push_str(sep);
                evidence.push_str(&hit);
            }
            out.push(Signal::new(
                signature(name, path),
                Severity::Act,
                "a session record of this host holds a secret of this form",
                evidence,
            ));
        }
    }
    out
}

/// The detector (R50): the scan of the records under the home of the effective user, bounded by
/// `BOUND`, and its signals; unreadable without a passwd entry for that user or when a root, a
/// directory under it or a record cannot be read.
pub(crate) fn detect(s: &impl System, now: u64, prior: Option<&Value>) -> Reading {
    let home = s
        .home()
        .ok_or_else(|| "no passwd entry names the effective user".to_owned())?;
    let scanned = scan(&home, now, prior, BOUND)?;
    Ok(Read {
        signals: signals(&scanned),
        unknown: vec![],
        state: Some(scanned.state),
    })
}

// ---- The triage of the scan's hits (R54): `ap watch --triage-records`.

/// The directory whose regular files are credential files (R54 (c)).
pub const CREDENTIALS: &str = "/etc/agent-platform/credentials/";
/// The variables that mark an agent session (R54 (a)).
const SESSION_VARIABLES: [&str; 3] = [
    "CLAUDE_CODE_SESSION_ID",
    "AGY_CONVERSATION_ID",
    "AP_SESSION_ID",
];
/// A credential value shorter than this is dropped.
const SHORTEST: usize = 16;
/// Containment matches only when the shorter of the two is at least this long.
const CONTAINED: usize = 20;
/// The most bytes of one credential file read; a longer file is unreadable.
const CREDENTIAL_BOUND: u64 = 4 * 1024 * 1024;
/// The words one of which the name of a `*.json` file of an account directory holds.
const ACCOUNT_WORDS: [&str; 4] = ["cred", "oauth", "token", "auth"];
/// The words one of which the name of a file at depth 1 or 2 below `.claude-api/` holds.
const CLAUDE_API_WORDS: [&str; 5] = ["cred", "key", "token", "auth", "secret"];
/// The words one of which a member's own name must hold (ASCII case aside) in the new structured
/// credential files of R54 (c).
const MEMBER_WORDS: [&str; 5] = ["secret", "token", "key", "password", "pass"];
/// The rclone configuration and the sign-in of Codex under the home, each with its keys that name a
/// thing and open nothing (an OAuth client, a folder, an account, a time). They are no credential
/// values; every other key of the file is one.
const RCLONE: &str = ".config/rclone/rclone.conf";
const CODEX: &str = ".codex/auth.json";
const IDENTIFIERS: [(&str, &[&str]); 2] = [
    (RCLONE, &["client_id", "root_folder_id"]),
    (
        CODEX,
        &[
            "client_id",
            "issuer",
            "account_id",
            "login_owner_id",
            "last_refresh",
        ],
    ),
];
/// The endings of a file read as `key = value`, `key: value` or `KEY=value` lines.
const KEY_VALUE_ENDINGS: [&str; 7] = [".conf", ".ini", ".cfg", ".yml", ".yaml", ".env", ".toml"];

/// How a listed credential file is parsed.
#[derive(Clone, Copy)]
enum Format {
    /// By file name: `.json` as JSON, `KEY_VALUE_ENDINGS` or `.env*` as key-value lines, else
    /// whole trimmed content.
    ByName,
    /// Whole trimmed content, regardless of file name.
    Whole,
    /// JSON, regardless of file name (e.g. `application_default_credentials.json.bak`).
    Json,
    /// `key = value`, `key: value` or `KEY=value` lines, regardless of file name (e.g. `.boto`).
    KeyValue,
}

/// Which members of a structured credential file are kept.
#[derive(Clone, Copy)]
enum Filter {
    /// The existing fixed list: every member except `IDENTIFIERS` for `rclone.conf` and
    /// `.codex/auth.json`.
    Old,
    /// The new part of the fixed list: for JSON, YAML and key=value files, only members whose own
    /// name holds a word of `MEMBER_WORDS` (ASCII case aside) and does not end in `_id` or `_uri`.
    New,
}

/// Bytes that are zeroed when dropped: a credential value or the bytes of a hit.
struct Secret(Vec<u8>);
impl Drop for Secret {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}
/// One extracted value from a credential file: its dotted member path (empty for whole-file
/// content), its own member name, and its secret bytes.
struct Leaf {
    member: String,
    own: String,
    value: Secret,
}
/// One credential value: its label (the file's path, then `#` and the member's name), the value
/// and its digest.
struct Credential {
    label: String,
    value: Secret,
    digest: Secret,
}
/// The credential values of the host, the count of files read, and the sorted paths of listed
/// files and directories that exist and could not be read, entered or parsed.
#[derive(Default)]
struct Credentials {
    values: Vec<Credential>,
    labels: BTreeSet<String>,
    paths: BTreeSet<PathBuf>,
    read: u64,
    unread: BTreeSet<String>,
}
/// The bytes of a regular file, read without following a symbolic link: None when it is absent;
/// Err when it is a link, not a regular file, longer than `CREDENTIAL_BOUND` or cannot be read.
fn read_regular(path: &Path) -> Result<Option<Secret>, ()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Err(()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    options
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32);
    let file = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let meta = file.metadata().map_err(|_| ())?;
    if !meta.is_file() || meta.len() > CREDENTIAL_BOUND {
        return Err(());
    }
    let mut bytes = Secret(Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0)));
    file.take(CREDENTIAL_BOUND + 1)
        .read_to_end(&mut bytes.0)
        .map_err(|_| ())?;
    if bytes.0.len() as u64 > CREDENTIAL_BOUND {
        return Err(());
    }
    Ok(Some(bytes))
}
fn trim(bytes: &[u8]) -> &[u8] {
    bytes.trim_ascii()
}
/// Whether a member's own name marks a credential value in the new structured files of R54 (c):
/// holds a word of `MEMBER_WORDS` (ASCII case aside) and does not end in `_id` or `_uri`.
fn is_credential_member(own: &str) -> bool {
    let lower = own.to_ascii_lowercase();
    !lower.ends_with("_id")
        && !lower.ends_with("_uri")
        && MEMBER_WORDS.iter().any(|w| lower.contains(w))
}
/// The string leaves of a JSON value, each with its member's name (the keys and indexes on the way
/// to it, joined by `.`) and its own member name.
fn leaves(v: &Value, member: &str, own: &str, out: &mut Vec<Leaf>) {
    let join = |m: &str| match member {
        "" => m.to_owned(),
        _ => format!("{member}.{m}"),
    };
    match v {
        Value::String(t) => out.push(Leaf {
            member: member.to_owned(),
            own: own.to_owned(),
            value: Secret(t.as_bytes().to_vec()),
        }),
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                leaves(item, &join(&i.to_string()), own, out);
            }
        }
        Value::Object(members) => {
            for (k, item) in members {
                leaves(item, &join(k), k, out);
            }
        }
        _ => {}
    }
}
/// The values of the `key = value`, `key: value` and `KEY=value` lines of a text, each with its
/// member's name: the key, after the section of an ini file (`[name]`) and the keys of the lines a
/// yaml file nests it under. A value in quotes loses them; a value that parses as a JSON object or
/// array gives its string leaves.
fn key_values(text: &[u8], out: &mut Vec<Leaf>) {
    let mut section = String::new();
    let mut nest: Vec<(usize, String)> = vec![];
    for raw in text.split(|b| *b == b'\n') {
        let indent = raw
            .iter()
            .take_while(|b| **b == b' ' || **b == b'\t')
            .count();
        let line = trim(raw);
        if line.is_empty() || line[0] == b'#' || line[0] == b';' {
            continue;
        }
        if line[0] == b'[' && line.ends_with(b"]") {
            section = String::from_utf8_lossy(trim(&line[1..line.len() - 1])).into_owned();
            nest.clear();
            continue;
        }
        let line = line.strip_prefix(b"export ").unwrap_or(line);
        let Some(at) = line.iter().position(|b| *b == b'=' || *b == b':') else {
            continue;
        };
        let key = String::from_utf8_lossy(trim(&line[..at])).into_owned();
        if key.is_empty() {
            continue;
        }
        while nest.last().is_some_and(|(i, _)| *i >= indent) {
            nest.pop();
        }
        let mut names: Vec<&str> = vec![];
        if !section.is_empty() {
            names.push(&section);
        }
        names.extend(nest.iter().map(|(_, k)| k.as_str()));
        names.push(&key);
        let member = names.join(".");
        let mut value = trim(&line[at + 1..]);
        if value.is_empty() {
            nest.push((indent, key));
            continue;
        }
        if value.len() >= 2
            && (value[0] == b'"' || value[0] == b'\'')
            && value.last() == Some(&value[0])
        {
            value = &value[1..value.len() - 1];
        }
        match serde_json::from_slice::<Value>(value) {
            Ok(v) if v.is_object() || v.is_array() => leaves(&v, &member, &key, out),
            _ => out.push(Leaf {
                member,
                own: key,
                value: Secret(value.to_vec()),
            }),
        }
    }
}
impl Credentials {
    fn note_unread(&mut self, path: &Path) {
        self.unread.insert(path.to_string_lossy().into_owned());
    }
    /// Checks every parent component of `rel` below `home` without following symbolic links: None
    /// when a parent is absent, or when a parent exists and is not a real directory (which is then
    /// recorded in `unread`).
    fn resolve_home(&mut self, home: &Path, rel: &str) -> Option<PathBuf> {
        let mut cur = home.to_path_buf();
        let parts: Vec<&str> = rel.split('/').collect();
        for part in &parts[..parts.len().saturating_sub(1)] {
            cur.push(part);
            match fs::symlink_metadata(&cur) {
                Ok(m) if m.is_dir() => {}
                Err(e) if e.kind() == ErrorKind::NotFound => return None,
                _ => {
                    self.note_unread(&cur);
                    return None;
                }
            }
        }
        if let Some(last) = parts.last() {
            cur.push(last);
        }
        Some(cur)
    }
    /// Reads one listed file once and keeps its values; a file that exists and cannot be read or
    /// parsed as its name or listed format says is recorded in `unread`.
    fn take_as(&mut self, path: &Path, format: Format, filter: Filter) {
        if !self.paths.insert(path.to_path_buf()) {
            return;
        }
        let bytes = match read_regular(path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return,
            Err(()) => {
                self.note_unread(path);
                return;
            }
        };
        let text = path.to_string_lossy().into_owned();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let resolved = match format {
            Format::ByName => {
                if name.ends_with(".json") {
                    Format::Json
                } else if KEY_VALUE_ENDINGS.iter().any(|e| name.ends_with(e))
                    || name.starts_with(".env")
                {
                    Format::KeyValue
                } else {
                    Format::Whole
                }
            }
            other => other,
        };
        let mut found: Vec<Leaf> = vec![];
        match resolved {
            Format::Json => match serde_json::from_slice::<Value>(&bytes.0) {
                Ok(v) => leaves(&v, "", "", &mut found),
                Err(_) => {
                    self.note_unread(path);
                    // The earlier files are compared as a whole then, as they always were.
                    if matches!(filter, Filter::New) {
                        return;
                    }
                    found.push(Leaf {
                        member: String::new(),
                        own: String::new(),
                        value: Secret(trim(&bytes.0).to_vec()),
                    });
                }
            },
            Format::KeyValue => key_values(&bytes.0, &mut found),
            Format::Whole => found.push(Leaf {
                member: String::new(),
                own: String::new(),
                value: Secret(trim(&bytes.0).to_vec()),
            }),
            Format::ByName => unreachable!(),
        }
        self.read += 1;
        let identifiers = match filter {
            Filter::Old => IDENTIFIERS
                .iter()
                .find(|(file, _)| path.ends_with(file))
                .map_or(&[][..], |(_, keys)| keys),
            Filter::New => &[][..],
        };
        for leaf in found {
            if leaf.value.0.len() < SHORTEST {
                continue;
            }
            match (filter, resolved) {
                (Filter::Old, _) => {
                    if identifiers.contains(&leaf.own.as_str()) {
                        continue;
                    }
                }
                (Filter::New, Format::Json | Format::KeyValue) => {
                    if !is_credential_member(&leaf.own) {
                        continue;
                    }
                }
                (Filter::New, Format::Whole | Format::ByName) => {}
            }
            let mut label = match leaf.member.as_str() {
                "" => text.clone(),
                m => format!("{text}#{m}"),
            };
            let mut n = 1;
            while self.labels.contains(&label) {
                n += 1;
                label = format!("{text}#{} ({n})", leaf.member);
            }
            self.labels.insert(label.clone());
            let digest = Secret(digest(&leaf.value.0).into_bytes());
            self.values.push(Credential {
                label,
                value: leaf.value,
                digest,
            });
        }
    }
    /// Every regular file directly under `dir`; a link among them is recorded in `unread` and not
    /// followed.
    fn take_directory(&mut self, dir: &Path) {
        match fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return,
            _ => {
                self.note_unread(dir);
                return;
            }
        }
        let Ok(entries) = fs::read_dir(dir) else {
            self.note_unread(dir);
            return;
        };
        let mut files = vec![];
        for entry in entries {
            let Ok(entry) = entry else {
                self.note_unread(dir);
                continue;
            };
            let path = entry.path();
            match entry.metadata() {
                Ok(m) if m.is_dir() => {}
                Ok(m) if m.is_file() || m.is_symlink() => files.push(path),
                Ok(_) => {}
                Err(_) => self.note_unread(&path),
            }
        }
        files.sort();
        for path in files {
            self.take_as(&path, Format::ByName, Filter::Old);
        }
    }
    /// Every direct entry of `dir` whose file name satisfies `keep`: regular files are read with
    /// `format` and `filter`, while links, directories or other non-regular entries with a
    /// matching name are recorded in `unread` without following links.
    fn take_dir_matching(
        &mut self,
        dir: &Path,
        format: Format,
        filter: Filter,
        keep: impl Fn(&str) -> bool,
    ) {
        match fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return,
            _ => {
                self.note_unread(dir);
                return;
            }
        }
        let Ok(entries) = fs::read_dir(dir) else {
            self.note_unread(dir);
            return;
        };
        let mut files = vec![];
        for entry in entries {
            let Ok(entry) = entry else {
                self.note_unread(dir);
                continue;
            };
            let path = entry.path();
            let Some(name) = path.file_name().map(|n| n.to_string_lossy()) else {
                continue;
            };
            if !keep(&name) {
                continue;
            }
            match entry.metadata() {
                Ok(_) => files.push(path),
                Err(_) => self.note_unread(&path),
            }
        }
        files.sort();
        for path in files {
            self.take_as(&path, format, filter);
        }
    }
    /// Every matching regular file at depth 1 or 2 below `dir`; linked directories are not entered
    /// and matching links are recorded in `unread`.
    fn take_depth2(&mut self, dir: &Path, filter: Filter, named: impl Fn(&Path) -> bool) {
        let mut dirs = vec![(dir.to_path_buf(), 1)];
        let mut files = vec![];
        while let Some((d, depth)) = dirs.pop() {
            let Ok(entries) = fs::read_dir(&d) else {
                self.note_unread(&d);
                continue;
            };
            for entry in entries {
                let Ok(entry) = entry else {
                    self.note_unread(&d);
                    continue;
                };
                let path = entry.path();
                match entry.metadata() {
                    Ok(m) if m.is_dir() => {
                        if depth < 2 {
                            dirs.push((path, depth + 1));
                        }
                    }
                    Ok(m) if (m.is_file() || m.is_symlink()) && named(&path) => files.push(path),
                    Ok(_) => {}
                    Err(_) => self.note_unread(&path),
                }
            }
        }
        files.sort();
        for path in files {
            self.take_as(&path, Format::ByName, filter);
        }
    }
    /// Of an account directory: `.credentials.json`, then every `*.json` at depth 1 or 2 whose name
    /// holds a word of `ACCOUNT_WORDS`; a linked directory is not entered.
    fn take_account(&mut self, dir: &Path) {
        match fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return,
            _ => {
                self.note_unread(dir);
                return;
            }
        }
        self.take_as(&dir.join(".credentials.json"), Format::ByName, Filter::Old);
        self.take_depth2(dir, Filter::Old, |p| {
            p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy().to_ascii_lowercase();
                n.ends_with(".json") && ACCOUNT_WORDS.iter().any(|w| n.contains(w))
            })
        });
    }
    /// Reads `<home>/<rel>` with `format` and `filter`, without following any link below `home`.
    fn take_home_file(&mut self, home: &Path, rel: &str, format: Format, filter: Filter) {
        if let Some(path) = self.resolve_home(home, rel) {
            self.take_as(&path, format, filter);
        }
    }
    /// Lists `<home>/<rel>` for direct entries matching `keep`, without following any link below
    /// `home`.
    fn take_home_dir(
        &mut self,
        home: &Path,
        rel: &str,
        format: Format,
        filter: Filter,
        keep: impl Fn(&str) -> bool,
    ) {
        if let Some(dir) = self.resolve_home(home, rel) {
            self.take_dir_matching(&dir, format, filter, keep);
        }
    }
    /// Reads `<home>/<rel>/*/adc.json` (JSON) and `*/.boto` (key=value), without following links.
    fn take_home_legacy_gcloud(&mut self, home: &Path, rel: &str) {
        let Some(dir) = self.resolve_home(home, rel) else {
            return;
        };
        match fs::symlink_metadata(&dir) {
            Ok(m) if m.is_dir() => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return,
            _ => {
                self.note_unread(&dir);
                return;
            }
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            self.note_unread(&dir);
            return;
        };
        let mut subdirs = vec![];
        for entry in entries {
            let Ok(entry) = entry else {
                self.note_unread(&dir);
                continue;
            };
            let path = entry.path();
            match entry.metadata() {
                Ok(m) if m.is_dir() => subdirs.push(path),
                Ok(m) if m.is_symlink() => self.note_unread(&path),
                Ok(_) => {}
                Err(_) => self.note_unread(&path),
            }
        }
        subdirs.sort();
        for sub in subdirs {
            self.take_as(&sub.join("adc.json"), Format::Json, Filter::New);
            self.take_as(&sub.join(".boto"), Format::KeyValue, Filter::New);
        }
    }
    /// Reads every regular file at depth 1 or 2 below `<home>/<rel>` whose name holds a word of
    /// `CLAUDE_API_WORDS`, without following links.
    fn take_home_claude_api(&mut self, home: &Path, rel: &str) {
        let Some(dir) = self.resolve_home(home, rel) else {
            return;
        };
        match fs::symlink_metadata(&dir) {
            Ok(m) if m.is_dir() => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return,
            _ => {
                self.note_unread(&dir);
                return;
            }
        }
        self.take_depth2(&dir, Filter::New, |p| {
            p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy().to_ascii_lowercase();
                CLAUDE_API_WORDS.iter().any(|w| n.contains(w))
            })
        });
    }
}
/// The account directories the policy's `accounts` names (an array of directories per route, or
/// one directory).
fn account_dirs(policy: &Value) -> BTreeSet<String> {
    let mut dirs = BTreeSet::new();
    if let Some(routes) = policy.get("accounts").and_then(Value::as_object) {
        for v in routes.values() {
            let named: Vec<&Value> = match v {
                Value::Array(items) => items.iter().collect(),
                other => vec![other],
            };
            for d in named.into_iter().filter_map(Value::as_str) {
                if d.starts_with('/') {
                    dirs.insert(d.to_owned());
                }
            }
        }
    }
    dirs
}
/// The credential values of the fixed list of R54 (c), with `credentials` for
/// `/etc/agent-platform/credentials/`.
fn credentials(s: &impl System, credentials: &Path) -> Credentials {
    let mut c = Credentials::default();
    c.take_directory(credentials);
    match super::read_policy(s) {
        Ok(Some(policy)) => {
            for dir in account_dirs(&policy) {
                c.take_account(Path::new(&dir));
            }
        }
        Ok(None) => {}
        Err(_) => {
            if let Some(p) = s.policy_file() {
                c.note_unread(&p);
            } else {
                c.unread.insert("<policy>".to_owned());
            }
        }
    }
    match s.home() {
        Some(home) => {
            c.take_home_file(&home, RCLONE, Format::ByName, Filter::Old);
            c.take_home_file(&home, CODEX, Format::ByName, Filter::Old);
            c.take_home_file(&home, ".config/gh/hosts.yml", Format::ByName, Filter::Old);
            c.take_home_dir(&home, ".ssh", Format::Whole, Filter::New, |name| {
                name.starts_with("id_") && !name.ends_with(".pub")
            });
            c.take_home_dir(
                &home,
                ".config/lead-app",
                Format::Whole,
                Filter::New,
                |name| name.to_ascii_lowercase().ends_with(".pem"),
            );
            c.take_home_dir(
                &home,
                ".config/agent-platform",
                Format::Whole,
                Filter::New,
                |name| name.to_ascii_lowercase().ends_with(".pass"),
            );
            c.take_home_file(
                &home,
                ".config/hostinger-mail/token",
                Format::Whole,
                Filter::New,
            );
            c.take_home_file(
                &home,
                ".config/hostinger-mail/config.json",
                Format::Json,
                Filter::New,
            );
            c.take_home_file(
                &home,
                ".config/antigravity/plugin-secrets.json",
                Format::Json,
                Filter::New,
            );
            c.take_home_file(
                &home,
                ".config/cloudflare/state.json",
                Format::Json,
                Filter::New,
            );
            c.take_home_dir(
                &home,
                ".config/anthropic/configs",
                Format::Json,
                Filter::New,
                |name| name.to_ascii_lowercase().ends_with(".json"),
            );
            c.take_home_file(
                &home,
                ".config/gemini-api/config.yaml",
                Format::KeyValue,
                Filter::New,
            );
            c.take_home_file(
                &home,
                ".config/gcloud/application_default_credentials.json",
                Format::Json,
                Filter::New,
            );
            c.take_home_file(
                &home,
                ".config/gcloud/application_default_credentials.json.bak",
                Format::Json,
                Filter::New,
            );
            c.take_home_legacy_gcloud(&home, ".config/gcloud/legacy_credentials");
            c.take_home_claude_api(&home, ".claude-api");
        }
        None => {
            c.unread.insert("<home>".to_owned());
        }
    }
    c
}

/// The line with the JSON escapes of one character undone (`\n`, `\t`, `\r`, `\b`, `\f`, `\"`,
/// `\\`, `\/`), as a record holds pasted text in a JSON string.
fn unescape(bytes: &[u8]) -> Secret {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let c = match bytes[i + 1] {
                b'n' => Some(b'\n'),
                b't' => Some(b'\t'),
                b'r' => Some(b'\r'),
                b'b' => Some(8),
                b'f' => Some(12),
                b'"' | b'\\' | b'/' => Some(bytes[i + 1]),
                _ => None,
            };
            if let Some(c) = c {
                out.push(c);
                i += 2;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    Secret(out)
}
/// The hit bytes of a line: every span that any form of `form` finds on it, reusing `scan`
/// for the five diff-scan forms and adding pasted sign-in codes and decoded token leaves.
fn spans(line: &[u8]) -> Vec<Secret> {
    let mut out = vec![];
    for s in scan::spans(line) {
        let slice = &line[s.start..s.end];
        out.push(Secret(slice.to_vec()));
        if s.form == "private_key" && slice.contains(&b'\\') {
            out.push(unescape(slice));
        }
    }
    for i in 0..line.len() {
        if let Some(end) = google_secret_end(line, i) {
            out.push(Secret(line[i..end].to_vec()));
            continue;
        }
        if let Some(end) = oauth_code_end(line, i, 20) {
            out.push(Secret(line[i..end].to_vec()));
            continue;
        }
        if let Some(end) = encoded_token_end(line, i) {
            out.push(Secret(line[i..end].to_vec()));
            if let Some(decoded) = decode(&line[i..end]).map(Secret)
                && let Ok(v) = serde_json::from_slice::<Value>(&decoded.0)
            {
                let mut found = vec![];
                leaves(&v, "", "", &mut found);
                out.extend(found.into_iter().map(|leaf| leaf.value));
            }
        }
    }
    out
}
/// Whether `short` is in `long` and is at least `CONTAINED` bytes.
fn contains(long: &[u8], short: &[u8]) -> bool {
    short.len() >= CONTAINED
        && short.len() <= long.len()
        && long.windows(short.len()).any(|w| w == short)
}
/// The indexes of the credential values a line's hit bytes match: equal digests, or one holding
/// the other with the shorter at least `CONTAINED` bytes.
fn matched(line: &[u8], values: &[Credential]) -> BTreeSet<usize> {
    let mut found = BTreeSet::new();
    for span in spans(line) {
        let d = Secret(digest(&span.0).into_bytes());
        for (i, c) in values.iter().enumerate() {
            if d.0 == c.digest.0 || contains(&span.0, &c.value.0) || contains(&c.value.0, &span.0) {
                found.insert(i);
            }
        }
    }
    found
}

/// The counts of one finding's hits (one form in one record).
#[derive(Default)]
struct Tally {
    hits: u64,
    lost: u64,
    matches: u64,
}
/// The hits one credential value matched: their count, their records and their count per R50 finding key.
#[derive(Default)]
struct Matched {
    hits: u64,
    records: BTreeSet<String>,
    findings: BTreeMap<String, u64>,
}
/// The triage (R54): refused in an agent session or when not root; else the hits of the member
/// `transcripts` of `dir/state.json` judged again and matched against the credential values of the
/// host (`credentials` for `/etc/agent-platform/credentials/`), the counts, and per matched
/// credential its finding opened, seen again or reopened in one `ont action batch`.
pub fn triage(s: &mut impl System, dir: &Path, credentials_dir: &Path) -> (Value, u8) {
    if let Some((name, _)) = s
        .environment()
        .into_iter()
        .find(|(k, _)| SESSION_VARIABLES.contains(&k.as_str()))
    {
        return refusal("role_in_environment", "environment", json!(name), 2);
    }
    let uid = s
        .read("/proc/self/status")
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|t| effective_uid(&t));
    if uid != Some(0) {
        return refusal("not_root", "euid", json!(uid), 2);
    }
    let state: Value = match fs::read(dir.join("state.json")) {
        Ok(b) => match serde_json::from_slice::<Value>(&b) {
            Ok(v) if v.is_object() => v,
            _ => return refusal("state_unreadable", "state", Value::Null, 3),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => json!({}),
        Err(_) => return refusal("state_unreadable", "state", Value::Null, 3),
    };
    let creds = credentials(s, credentials_dir);
    let mut tally: BTreeMap<(&'static str, String), Tally> = BTreeMap::new();
    // Per credential value: the hits it matched and their records.
    let mut per: BTreeMap<usize, Matched> = BTreeMap::new();
    let records = state
        .get("transcripts")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (path, v) in &records {
        let Some(e) = Entry::of(v) else {
            continue;
        };
        let Some(until) = e.hits.iter().map(|h| h.0).max() else {
            continue;
        };
        for (_, f) in &e.hits {
            tally.entry((*f, path.clone())).or_default().hits += 1;
        }
        let wanted: BTreeMap<u64, &'static str> = e.hits.iter().copied().collect();
        let judged: RefCell<BTreeMap<u64, Option<BTreeSet<usize>>>> = RefCell::default();
        let judge = |n: u64, line: &[u8]| {
            if let Some(f) = wanted.get(&n) {
                let held =
                    (form(line) == Some(*f) || wide(line, f)).then(|| matched(line, &creds.values));
                judged.borrow_mut().insert(n, held);
            }
            None
        };
        if !matches!(read_from(path, 0, e.length, 0, until, judge), Ok(Some(_))) {
            judged.borrow_mut().clear();
        }
        let judged = judged.into_inner();
        for (line, f) in &e.hits {
            let t = tally.entry((*f, path.clone())).or_default();
            match judged.get(line) {
                Some(Some(found)) => {
                    if !found.is_empty() {
                        t.matches += 1;
                    }
                    let fk = key("transcripts", &signature(f, path));
                    for i in found {
                        let p = per.entry(*i).or_default();
                        p.hits += 1;
                        p.records.insert(path.clone());
                        *p.findings.entry(fk.clone()).or_default() += 1;
                    }
                }
                _ => t.lost += 1,
            }
        }
    }
    let mut findings = vec![];
    for f in FORMS {
        for (path, _) in &records {
            let Some(t) = tally.get(&(f, path.clone())) else {
                continue;
            };
            findings.push(json!({
                "finding": key("transcripts", &signature(f, path)), "form": f,
                "hits": t.hits, "records": 1, "hits_lost": t.lost, "matches": t.matches,
            }));
        }
    }
    let unread: Vec<&String> = creds.unread.iter().collect();
    let mut answer = json!({"findings": findings, "credentials_read": creds.read,
        "credentials_unreadable": creds.unread.len(), "unread": unread,
        "matched_credentials": per.len()});
    if per.is_empty() {
        return (answer, 0);
    }
    let owed: Vec<(String, String, String)> = per
        .iter()
        .map(
            |(
                i,
                Matched {
                    hits: n,
                    records: recs,
                    findings,
                },
            )| {
                let label = &creds.values[*i].label;
                let summary = format!(
                    "credential match {label}: rotation owed ({n} hits in {} records)",
                    recs.len()
                );
                let of: Vec<String> = findings
                    .iter()
                    .map(|(fk, k)| format!("{fk} ({k})"))
                    .collect();
                let evidence = format!(
                    "{n} hits in {} records, of the findings {}",
                    recs.len(),
                    of.join(", ")
                );
                (
                    key("triage", label),
                    cut(&summary, SUMMARY),
                    cut(&evidence, EVIDENCE),
                )
            },
        )
        .collect();
    drop(creds);
    match apply(s, &owed) {
        Ok(()) => (answer, 0),
        Err(code) => {
            answer["failed"] = json!({"code": code});
            (answer, 1)
        }
    }
}
/// One `ont action batch` of agent `ap-record-triage`, role `watch`: per matched credential, its
/// finding opened when absent, seen again when open or planned, reopened when closed; a finding in
/// another state is left. Err with the store's code.
fn apply(s: &mut impl System, matched: &[(String, String, String)]) -> Result<(), String> {
    let all = vec![json!({"eq": ["detector", "watch:triage"]})];
    let found: BTreeMap<String, Value> = store::search(s, None, "finding", all)
        .map_err(|f| store::code(&f))?
        .into_iter()
        .filter(|(_, f)| f["detector"] == "watch:triage")
        .collect();
    let mut items = vec![];
    for (k, summary, evidence) in matched {
        let finding = id("finding", k);
        let f = found.get(k);
        let mut push = |action: &str, p: Value| {
            let n = items.len() + 1;
            items.push(json!({"action_type": action, "request_id": format!("{n}"),
                "parameters": p}));
        };
        match f.and_then(|f| f["state"].as_str()) {
            None => push(
                actions::OpenFinding::NAME,
                json!({"finding": finding, "kind": "security", "detector": "watch:triage",
                    "summary": summary, "evidence": evidence, "severity": "urgent"}),
            ),
            Some("open" | "planned") => {
                let mut p = json!({"finding": finding, "evidence": evidence, "severity": "urgent"});
                let summary = cut(summary, SUMMARY);
                if !summary.is_empty() {
                    p["summary"] = json!(summary);
                }
                push(actions::SeeFindingAgain::NAME, p);
            }
            Some("closed") => {
                let summary = cut(summary, SUMMARY);
                let mut p = json!({"finding": finding.clone(), "evidence": evidence});
                if !summary.is_empty() {
                    p["summary"] = json!(summary);
                }
                push(actions::ReopenFinding::NAME, p);
                if f.is_some_and(|f| f["severity"] != "urgent") {
                    let mut p =
                        json!({"finding": finding, "evidence": evidence, "severity": "urgent"});
                    if !summary.is_empty() {
                        p["summary"] = json!(summary);
                    }
                    push(actions::SeeFindingAgain::NAME, p);
                }
            }
            Some(_) => {}
        }
    }
    if items.is_empty() {
        return Ok(());
    }
    let drawn = new_session_id(s)
        .map_err(|f| f.code.to_owned())?
        .replace('-', "");
    let batch = format!("wt-{}", &drawn[..16]);
    let body = json!({"agent": "ap-record-triage", "session": batch, "role": "watch",
        "request_id": batch, "actions": items});
    store::batch(s, None, &body)
        .map(|_| ())
        .map_err(|f| store::code(&f))
}
