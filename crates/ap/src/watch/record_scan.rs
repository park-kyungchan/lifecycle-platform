//! The detector `transcripts` of `ap watch` (`specs/ap/watch.md` R50): the session records of this
//! host's Claude Code and Antigravity sessions under the four record roots of
//! `specs/ap/request.md` R25, judged line by line by the five forms of `unit::scan::form` and by
//! two forms of pasted sign-in output. Only the bytes a record added since the last pass are read,
//! at most `BOUND` bytes per pass. Record bytes are held in memory only: of a hit only its path,
//! its line and its form are kept.
use super::{EVIDENCE, Read, Reading, Signal};
use crate::host::System;
use crate::unit::scan;
use serde_json::{Map, Value, json};
use std::{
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
/// Every form, in the order a line is judged and signals are yielded.
pub const FORMS: [&str; 7] = [
    "private_key",
    "github_token",
    "model_key",
    "tailnet_key",
    "assigned_value",
    OAUTH_CODE,
    ENCODED_TOKEN,
];
/// The members of a decoded token object that make it a secret.
const TOKEN_MEMBERS: [&str; 4] = ["client_secret", "refresh_token", "access_token", "id_token"];

fn name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}
fn base64_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"+/-_".contains(&b)
}
/// `4/0` followed by at least 20 bytes of A-Z a-z 0-9 _ -, standing apart from base64 on both
/// sides: the byte before `4` is not one of A-Z a-z 0-9 + / (or the line begins there), and the run
/// ends at a byte that is not one of A-Z a-z 0-9 _ - + / = (or the line ends). So `4/0` inside
/// base64 data, such as a pasted image, is no hit.
fn oauth_code(line: &[u8]) -> bool {
    let before = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
    let after = |b: u8| name_byte(b) || b"+/=".contains(&b);
    (0..line.len()).any(|i| {
        if !line[i..].starts_with(b"4/0") || (i > 0 && before(line[i - 1])) {
            return false;
        }
        let start = i + 3;
        let n = line[start..].iter().take_while(|b| name_byte(**b)).count();
        n >= 20 && line.get(start + n).is_none_or(|b| !after(*b))
    })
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
/// A run of at least 40 base64 or base64url bytes beginning `eyJ` whose decoding is a JSON object
/// with a member of `TOKEN_MEMBERS`. A run begins where the byte before is not of the alphabet, or
/// after a JSON escape of one letter (`\n`, `\t`, `\r`, `\b`, `\f`), since a record holds pasted
/// text as a JSON string.
fn encoded_token(line: &[u8]) -> bool {
    let begins = |i: usize| {
        i == 0
            || !base64_byte(line[i - 1])
            || (i >= 2 && line[i - 2] == b'\\' && b"ntrbf".contains(&line[i - 1]))
    };
    (0..line.len()).any(|i| {
        if !line[i..].starts_with(b"eyJ") || !begins(i) {
            return false;
        }
        let n = line[i..].iter().take_while(|b| base64_byte(**b)).count();
        n >= 40 && token_object(&line[i..i + n])
    })
}
/// The form a line of a record holds: the first of `unit::scan::form`'s, else `oauth code`, else
/// `encoded token`; a line yields at most one hit.
pub fn form(line: &[u8]) -> Option<&'static str> {
    scan::form(line)
        .or_else(|| oauth_code(line).then_some(OAUTH_CODE))
        .or_else(|| encoded_token(line).then_some(ENCODED_TOKEN))
}

/// A record of the window: its path, modification time and size at the listing.
struct Record {
    path: String,
    mtime: i64,
    size: u64,
}
/// What `state.json` keeps of a record: the bytes scanned, the lines they hold and the hits.
#[derive(Clone)]
struct Entry {
    length: u64,
    lines: u64,
    hits: Vec<(u64, &'static str)>,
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
        Some(Entry {
            length,
            lines,
            hits,
        })
    }
    fn value(&self) -> Value {
        let hits: Vec<Value> = self.hits.iter().map(|(l, f)| json!([l, f])).collect();
        json!({"length": self.length, "lines": self.lines, "hits": hits})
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

/// Judges again the `oauth code` hits of an entry, which may have been kept under the form before
/// it stood apart from base64: the record's lines up to the last such hit are read from 0 and each
/// such line is judged by `form`, keeping the hit it yields now, if any; every other hit, line and
/// length stays. Done only when the record did not shrink and its scanned length fits in `left`;
/// the bytes read (0 when not done), or None when the record is gone.
fn rejudge(path: &str, e: &mut Entry, size: u64, left: u64) -> Result<Option<u64>, String> {
    let marked: Vec<u64> = e
        .hits
        .iter()
        .filter(|h| h.1 == OAUTH_CODE)
        .map(|h| h.0)
        .collect();
    let Some(&until) = marked.iter().max() else {
        return Ok(Some(0));
    };
    if e.length > size || e.length > left {
        return Ok(Some(0));
    }
    let judge = |n: u64, line: &[u8]| {
        if marked.contains(&n) {
            form(line)
        } else {
            None
        }
    };
    let Some(got) = read_from(path, 0, e.length, 0, until, judge)? else {
        return Ok(None);
    };
    e.hits = e
        .hits
        .iter()
        .filter_map(|&(n, f)| match f {
            OAUTH_CODE if n <= got.lines => got.hits.iter().find(|h| h.0 == n).copied(),
            _ => Some((n, f)),
        })
        .collect();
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
/// is read from its scanned length, a shrunk or new one from 0. An entry's `oauth code` hits are
/// judged again first (`rejudge`). A record not reached keeps its entry; one outside the window or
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
        let (from, lines, mut hits) = match &old {
            Some(e) if e.length == r.size => {
                next.insert(r.path.clone(), e.value());
                order.push(r.path.clone());
                continue;
            }
            Some(e) if e.length < r.size => (e.length, e.lines, e.hits.clone()),
            _ => (0, 0, vec![]),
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

fn counted(n: usize, one: &str) -> String {
    match n {
        1 => format!("1 {one}"),
        _ => format!("{n} {one}s"),
    }
}
/// One signal per form with a hit: `secret <form>`, severity `act`; the evidence counts the hits
/// and the records, then names up to 10 hits as `<path>:<line>`, newest records first.
fn signals(scanned: &Scanned) -> Vec<Signal> {
    let mut out = vec![];
    for name in FORMS {
        let (mut count, mut records, mut named) = (0, 0, vec![]);
        for path in &scanned.order {
            let Some(e) = scanned.state.get(path).and_then(Entry::of) else {
                continue;
            };
            let lines: Vec<u64> = e.hits.iter().filter(|h| h.1 == name).map(|h| h.0).collect();
            if lines.is_empty() {
                continue;
            }
            count += lines.len();
            records += 1;
            for line in lines {
                if named.len() < NAMED {
                    named.push(format!("{path}:{line}"));
                }
            }
        }
        if count == 0 {
            continue;
        }
        let mut evidence = format!(
            "{} in {}:",
            counted(count, "hit"),
            counted(records, "record")
        );
        for (i, hit) in named.iter().enumerate() {
            let sep = if i == 0 { " " } else { ", " };
            if evidence.len() + sep.len() + hit.len() > EVIDENCE {
                break;
            }
            evidence.push_str(sep);
            evidence.push_str(hit);
        }
        out.push(Signal::new(
            format!("secret {name}"),
            "act",
            "a session record of this host holds a secret of this form",
            evidence,
        ));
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
