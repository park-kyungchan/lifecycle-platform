use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use rustix::fs::OFlags;
use serde::Serialize;

const DEFAULT_LOG: &str = "/var/lib/agent-platform/calls.jsonl";
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_OPTIONS: usize = 16;
const WORD_VERBS: &[&str] = &[
    "review", "deliver", "intent", "policy", "hook", "door", "measure", "merge",
];
const SESSION_VARS: [&str; 3] = [
    "AP_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "AGY_CONVERSATION_ID",
];

fn is_name(s: &str, max: usize) -> bool {
    (2..=max).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
}

#[derive(Serialize)]
struct Line<'a> {
    at: String,
    verb: &'a str,
    word: Option<&'a str>,
    options: Vec<&'a str>,
    session: Option<String>,
}

pub fn format_line(at: String, verb: &str, rest: &[&OsStr], session: Option<String>) -> String {
    let word = WORD_VERBS
        .contains(&verb)
        .then(|| rest.first().and_then(|a| a.to_str()))
        .flatten()
        .filter(|s| is_name(s, 16));
    let options = rest
        .iter()
        .take_while(|a| **a != "--")
        .filter_map(|a| a.to_str()?.strip_prefix("--"))
        .map(|s| s.split_once('=').map_or(s, |(name, _)| name))
        .filter(|s| is_name(s, 24))
        .take(MAX_OPTIONS)
        .collect();
    serde_json::to_string(&Line {
        at,
        verb,
        word,
        options,
        session,
    })
    .map(|mut s| {
        s.push('\n');
        s
    })
    .unwrap_or_default()
}

pub fn append_at(path: &Path, line: &str) {
    if line.is_empty() {
        return;
    }
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_file() && m.len() > MAX_BYTES => {
            let mut rot = path.as_os_str().to_owned();
            rot.push(".1");
            let _ = fs::rename(path, rot);
        }
        Ok(m) if !m.file_type().is_file() => return,
        Err(e) if e.kind() != ErrorKind::NotFound => return,
        _ => {}
    }
    let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32;
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(flags)
        .open(path)
        && f.metadata().is_ok_and(|m| m.file_type().is_file())
    {
        let _ = f.write_all(line.as_bytes());
    }
}

pub fn record(verb: &str, rest: &[OsString]) {
    let path = match std::env::var_os("AP_CALLS_LOG") {
        Some(v) if v.is_empty() => return,
        Some(v) => PathBuf::from(v),
        None => PathBuf::from(DEFAULT_LOG),
    };
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let session = SESSION_VARS.iter().find_map(|k| {
        std::env::var(k).ok().filter(|v| {
            !v.is_empty()
                && v.len() <= 128
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
        })
    });
    let refs: Vec<&OsStr> = rest.iter().map(OsString::as_os_str).collect();
    append_at(
        &path,
        &format_line(crate::watch::utc(secs), verb, &refs, session),
    );
}
