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
const SESSION_VARS: [&str; 3] = [
    "AP_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "AGY_CONVERSATION_ID",
];

struct VerbSpec {
    verb: &'static str,
    words: &'static [&'static str],
    flag_options: &'static [&'static str],
    value_options: &'static [&'static str],
}

// Keep in sync with `VERBS` in `main.rs` and each verb's argument parser.
const SPECS: &[VerbSpec] = &[
    VerbSpec {
        verb: "version",
        words: &[],
        flag_options: &["help"],
        value_options: &[],
    },
    VerbSpec {
        verb: "run",
        words: &[],
        flag_options: &["help"],
        value_options: &[],
    },
    VerbSpec {
        verb: "gate",
        words: &[],
        flag_options: &["help"],
        value_options: &[],
    },
    VerbSpec {
        verb: "review",
        words: &["start", "close", "revoke", "reap", "gate"],
        flag_options: &["help"],
        value_options: &[],
    },
    VerbSpec {
        verb: "deliver",
        words: &["check", "accepts"],
        flag_options: &["help"],
        value_options: &["clone"],
    },
    VerbSpec {
        verb: "request",
        words: &["help"],
        flag_options: &["help", "text"],
        value_options: &["store"],
    },
    VerbSpec {
        verb: "intent",
        words: &["check-design"],
        flag_options: &["help", "text", "strict"],
        value_options: &["store"],
    },
    VerbSpec {
        verb: "status",
        words: &[],
        flag_options: &[
            "help",
            "text",
            "all",
            "term",
            "indicators",
            "sql-brief",
            "requests",
            "full",
            "installed",
            "brief",
            "wait",
            "quota",
        ],
        value_options: &["store", "pr", "repo", "directory", "timeout", "since-seq"],
    },
    VerbSpec {
        verb: "explain",
        words: &[],
        flag_options: &["help", "here"],
        value_options: &[],
    },
    VerbSpec {
        verb: "policy",
        words: &["check", "guard"],
        flag_options: &["help", "verify-store"],
        value_options: &["base", "head", "store", "request", "eval-run"],
    },
    VerbSpec {
        verb: "watch",
        words: &[],
        flag_options: &[
            "help",
            "read-settings",
            "feed-quota",
            "triage-records",
            "record-login",
            "replace",
        ],
        value_options: &["totp-file"],
    },
    VerbSpec {
        verb: "check",
        words: &[],
        flag_options: &["help", "no-wait", "here", "cloud-only"],
        value_options: &["timeout", "reason"],
    },
    VerbSpec {
        verb: "fn",
        words: &[],
        flag_options: &["help"],
        value_options: &[],
    },
    VerbSpec {
        verb: "hook",
        words: &["pre-commit"],
        flag_options: &["help"],
        value_options: &[],
    },
    VerbSpec {
        verb: "door",
        words: &["serve"],
        flag_options: &["help"],
        value_options: &["socket", "state-dir", "store-dir", "log"],
    },
    VerbSpec {
        verb: "measure",
        words: &["sessions", "routing"],
        flag_options: &["help"],
        value_options: &[
            "since",
            "accounts",
            "work-root",
            "platforms-root",
            "stage-dir",
            "adhoc-dir",
            "vertex-ledger",
            "claude-ledger",
            "prices",
            "store",
            "day",
        ],
    },
    VerbSpec {
        verb: "evolve",
        words: &[],
        flag_options: &["help", "record"],
        value_options: &["target", "candidate", "goal", "suite", "store"],
    },
    VerbSpec {
        verb: "merge",
        words: &[
            "request",
            "run",
            "status",
            "withdraw",
            "approve",
            "break-glass",
        ],
        flag_options: &["help", "once", "text"],
        value_options: &["trunk"],
    },
];

fn spec_of(verb: &str) -> Option<&'static VerbSpec> {
    SPECS.iter().find(|s| s.verb == verb)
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
    let (word, options) = match spec_of(verb) {
        None => (None, Vec::new()),
        Some(spec) => {
            let word = rest
                .first()
                .and_then(|a| a.to_str())
                .filter(|s| spec.words.contains(s));
            let mut options = Vec::new();
            let mut it = rest.iter();
            while let Some(arg) = it.next() {
                if *arg == "--" {
                    break;
                }
                let Some(name) = arg.to_str().and_then(|s| s.strip_prefix("--")) else {
                    continue;
                };
                if spec.value_options.contains(&name) {
                    options.push(name);
                    let _ = it.next();
                } else if spec.flag_options.contains(&name) {
                    options.push(name);
                }
                if options.len() == MAX_OPTIONS {
                    break;
                }
            }
            (word, options)
        }
    };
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
