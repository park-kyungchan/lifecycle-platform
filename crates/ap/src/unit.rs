//! `ap unit`: the unit object and its runs (`object`, `drive`, `page_review`, `page_write`), and with a
//! request on standard input the case call (README "One case") or the refusal of a request of the unit
//! object (`specs/ap/unit.md` R1). Any other form is refused as an argument list that reaches no verb
//! (`specs/ap/verbs.md` R4).
use crate::host::{Failure, Host, LIMIT, System, error, fail, new_session_id, require};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{Read, Write},
    process::ExitCode,
};

mod case;
pub mod drive;
pub mod object;
pub mod packet;
pub mod page_review;
pub mod page_write;
pub mod pc;
pub mod render;
pub mod risk;
pub mod routing;
pub mod scan;

/// The refusal of an argument list that reaches no verb (`specs/ap/verbs.md` R4), byte for byte.
const UNKNOWN: &[u8] = b"{\"error\":{\"code\":\"usage\",\"field\":\"args\"}}\n";

/// The legacy Claude Code session variable (`specs/ap/unit.md` R60).
pub const SESSION_VARIABLE: &str = "CLAUDE_CODE_SESSION_ID";
/// Neutral-first session environment variable precedence when `--session` is omitted (`specs/ap/unit.md` R60):
/// `AP_SESSION_ID` > `CLAUDE_CODE_SESSION_ID` > `AGY_CONVERSATION_ID`.
pub const SESSION_VARIABLES: [&str; 3] = [
    "AP_SESSION_ID",
    "CLAUDE_CODE_SESSION_ID",
    "AGY_CONVERSATION_ID",
];
/// The arguments of a key form (`specs/ap/unit.md` R60): at most one word that is no option (the key),
/// and the options `--store`, `--session`, `--agent` and the verb's own, each with one value, each
/// at most once, in any order.
#[derive(Debug, Default)]
pub struct KeyForm {
    pub key: Option<String>,
    pub store: Option<String>,
    pub session: Option<String>,
    pub agent: Option<String>,
    /// The verb's own options by name, without `--`.
    pub named: BTreeMap<&'static str, String>,
}
/// The words of a key form; `named` the verb's own options. Any other form is `usage` (field `args`).
pub fn key_arguments(argv: &[OsString], named: &[&'static str]) -> Result<KeyForm, Failure> {
    let usage = || error("usage", "args");
    let words: Option<Vec<&str>> = argv.iter().map(|a| a.to_str()).collect();
    let mut words = words.ok_or_else(usage)?.into_iter();
    let mut form = KeyForm::default();
    while let Some(word) = words.next() {
        let Some(name) = word.strip_prefix("--") else {
            if word.starts_with('-') || form.key.replace(word.to_owned()).is_some() {
                return Err(usage());
            }
            continue;
        };
        let value = words.next().ok_or_else(usage)?.to_owned();
        let slot = match name {
            "store" => &mut form.store,
            "session" => &mut form.session,
            "agent" => &mut form.agent,
            _ => {
                let own = named.iter().find(|n| **n == name).ok_or_else(usage)?;
                if form.named.insert(own, value).is_some() {
                    return Err(usage());
                }
                continue;
            }
        };
        if slot.replace(value).is_some() {
            return Err(usage());
        }
    }
    if form.store.as_deref().is_some_and(|p| !p.starts_with('/')) {
        return Err(usage());
    }
    Ok(form)
}
impl KeyForm {
    /// The members `request_id`, `agent` and `session` of the request the key form stands for: the
    /// session `--session`, else `AP_SESSION_ID`, else `CLAUDE_CODE_SESSION_ID`, else
    /// `AGY_CONVERSATION_ID`, else `usage` (field `session`) before any call to the store; the
    /// agent `--agent`, else `lead`; the request id drawn anew (R60).
    pub fn request(&self, s: &impl System) -> Result<Value, Failure> {
        let caller = || {
            let env = s.environment();
            SESSION_VARIABLES.iter().find_map(|name| {
                env.iter()
                    .find(|(k, v)| k == name && !v.is_empty())
                    .map(|(_, v)| v.clone())
            })
        };
        let session = self.session.clone().or_else(caller);
        let session = session.ok_or_else(|| error("usage", "session"))?;
        let agent = self.agent.clone().unwrap_or_else(|| "lead".to_owned());
        let rid = drawn_request_id(s)?;
        Ok(json!({"request_id": rid, "agent": agent, "session": session}))
    }
}
/// A request id drawn anew by the draw of `ap unit run`'s ids: `uk-` and 32 hex digits (R60).
pub(crate) fn drawn_request_id(s: &impl System) -> Result<String, Failure> {
    Ok(format!("uk-{}", new_session_id(s)?.replace('-', "")))
}
/// The bytes of the regular file at `path`, at most `LIMIT`; else `code` with `field`.
pub(crate) fn regular(path: &str, code: &'static str, field: &str) -> Result<Vec<u8>, Failure> {
    let bad = || error(code, field);
    let f = std::fs::File::open(path).map_err(|_| bad())?;
    let meta = f.metadata().map_err(|_| bad())?;
    require!(meta.is_file() && meta.len() <= LIMIT => code, field);
    let mut bytes = vec![];
    f.take(LIMIT).read_to_end(&mut bytes).map_err(|_| bad())?;
    Ok(bytes)
}
/// The head line of a verdict: exactly one run of 40 hexadecimal characters, and it is the head.
fn names_head(line: Option<&str>, head: &str) -> bool {
    let mut heads = line
        .unwrap_or_default()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    heads.next() == Some(head) && heads.next().is_none()
}
/// The most bytes of a `gh` reply that a detail keeps: its end, where `gh` says why.
const REPLY: usize = 200;
/// What replaces a credential in a reply.
const REDACTED: &str = "<redacted>";
/// All redaction matchers shared by `redact_full` and `redact`.
/// Ordered outer/longer formats first so a shorter `gh_token` substring inside a JWT or
/// `github_pat_` can never split the outer token and leak trailing bytes.
const MATCHERS: [Matcher; 6] = [
    url_password,
    token_variable,
    jwt,
    github_pat,
    gh_token,
    token_value,
];
/// Redacts every token (`gh[opsur]_`, `github_pat_`), RS256 JWT, URL password, `…TOKEN=` value
/// and value after `token` or `Bearer` with `<redacted>`, without 200-byte truncation.
pub(crate) fn redact_full(bytes: &[u8]) -> String {
    let mut t = String::from_utf8_lossy(bytes).into_owned();
    for find in MATCHERS {
        t = replaced(&t, find);
    }
    t
}
/// The text of a failed `gh` call as a detail may hold it: every token, JWT, password of a URL,
/// `…TOKEN=` value and value after `token` or `Bearer` replaced by `<redacted>`, then its last
/// 200 bytes cut at a character boundary. The one redaction of every `gh` reply that reaches a
/// detail.
pub(crate) fn redact(bytes: &[u8]) -> String {
    let t = redact_full(bytes);
    let mut from = t.len().saturating_sub(REPLY);
    while !t.is_char_boundary(from) {
        from += 1;
    }
    t[from..].to_owned()
}
/// A matcher of the redaction: at byte `i`, the start and the end of the part a match replaces.
type Matcher = fn(&[u8], usize) -> Option<(usize, usize)>;
/// One pass of `find` over `t`: at each character, `find(bytes, i)` gives the start and the end of
/// the part a match starting at `i` replaces, the text before that start kept.
fn replaced(t: &str, find: Matcher) -> String {
    let b = t.as_bytes();
    let (mut out, mut i) = (String::with_capacity(t.len()), 0);
    while i < b.len() {
        if let Some((from, to)) = find(b, i) {
            out.push_str(&t[i..from]);
            out.push_str(REDACTED);
            i = to;
            continue;
        }
        let next = (i + 1..=b.len())
            .find(|j| t.is_char_boundary(*j))
            .unwrap_or(b.len());
        out.push_str(&t[i..next]);
        i = next;
    }
    out
}
/// `[[:space:]]` of a POSIX class: no part of a character of more than one byte.
fn space(c: u8) -> bool {
    b" \t\n\x0b\x0c\r".contains(&c)
}
/// The end of the run from `i` of bytes that `keep` takes.
fn run_of(b: &[u8], i: usize, keep: impl Fn(u8) -> bool) -> usize {
    (i..b.len()).find(|j| !keep(b[*j])).unwrap_or(b.len())
}
/// The end of a run of at least one byte that `keep` takes, from `i`.
fn some(b: &[u8], i: usize, keep: impl Fn(u8) -> bool) -> Option<usize> {
    Some(run_of(b, i, keep)).filter(|end| *end > i)
}
/// True when `i` starts at a left token boundary (start of input, or preceded by a byte other
/// than an ASCII letter, digit, `_`, or `-`).
fn token_boundary(b: &[u8], i: usize) -> bool {
    i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'-')
}
/// `gh[opsur]_[A-Za-z0-9]+` at a left token boundary.
fn gh_token(b: &[u8], i: usize) -> Option<(usize, usize)> {
    if !token_boundary(b, i) {
        return None;
    }
    let r = b.get(i..)?;
    let head = r.starts_with(b"gh") && r.get(2).is_some_and(|c| b"opsur".contains(c));
    let end = some(b, i + 4, |c| c.is_ascii_alphanumeric())
        .filter(|_| head && r.get(3) == Some(&b'_'))?;
    Some((i, end))
}
/// `github_pat_[A-Za-z0-9_]+` at a left token boundary.
fn github_pat(b: &[u8], i: usize) -> Option<(usize, usize)> {
    if !token_boundary(b, i) {
        return None;
    }
    const P: &[u8] = b"github_pat_";
    let at = b.get(i..)?.starts_with(P).then_some(i + P.len())?;
    let end = some(b, at, |c| c.is_ascii_alphanumeric() || c == b'_')?;
    Some((i, end))
}
/// `eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+` at a left token boundary: compact JWS/JWT
/// (e.g. RS256).
fn jwt(b: &[u8], i: usize) -> Option<(usize, usize)> {
    if !token_boundary(b, i) {
        return None;
    }
    const P: &[u8] = b"eyJ";
    let b64 = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'-';
    let at = b.get(i..)?.starts_with(P).then_some(i + P.len())?;
    let dot1 = some(b, at, b64)?;
    if b.get(dot1) != Some(&b'.') {
        return None;
    }
    let dot2 = some(b, dot1 + 1, b64)?;
    if b.get(dot2) != Some(&b'.') {
        return None;
    }
    let end = some(b, dot2 + 1, b64)?;
    Some((i, end))
}
/// `https?://[^:/@[:space:]]+:[^@[:space:]]+@`: a URL that carries a user and a password.
fn url_password(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let r = b.get(i..)?;
    let at = match () {
        _ if r.starts_with(b"https://") => i + 8,
        _ if r.starts_with(b"http://") => i + 7,
        _ => return None,
    };
    let user = some(b, at, |c| !space(c) && !b":/@".contains(&c))?;
    let pass = some(b, user + 1, |c| !space(c) && c != b'@').filter(|_| b[user] == b':')?;
    (b.get(pass) == Some(&b'@')).then_some((i, pass + 1))
}
/// `[A-Z_]*TOKEN=[^[:space:]]+`: `GH_TOKEN=…`, `GITHUB_TOKEN=…`.
fn token_variable(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let name = run_of(b, i, |c| c.is_ascii_uppercase() || c == b'_');
    if name < i + 5 || &b[name - 5..name] != b"TOKEN" || b.get(name) != Some(&b'=') {
        return None;
    }
    let end = some(b, name + 1, |c| !space(c))?;
    Some((i, end))
}
/// The run of non-space characters after `token` or `Bearer` (any case) and a run of spaces, `:`,
/// `=` or `"`: `Authorization: Bearer …`, `"token": "…"`; the word and the run before it stay.
fn token_value(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let r = b.get(i..)?;
    let word = ["token", "bearer"]
        .iter()
        .find(|w| r.len() >= w.len() && r[..w.len()].eq_ignore_ascii_case(w.as_bytes()))?;
    let value = some(b, i + word.len(), |c| b" :=\"".contains(&c))?;
    let end = some(b, value, |c| !space(c))?;
    Some((value, end))
}

/// One request of `ap unit < request.json`: a request with `op` is refused before any other check
/// of it, a request with `case` is a case call, any other is `usage` (field `args`). A refusal (exit
/// 2) comes before any effect and writes no file.
pub fn execute(s: &mut impl System, r: &Value) -> Result<(Value, u8), Failure> {
    // A request of the unit object sent without its word: its op is the first argument (R1 of
    // `specs/ap/unit.md`), before any other check, a case call's included.
    if r.get("op").is_some() {
        let said = "ap unit <op> < request.json: the op is the first argument";
        return Err(fail("usage", "op", json!(said)));
    }
    if r.get("case").is_some() {
        return case::execute(s, r);
    }
    Err(error("usage", "args"))
}
/// The refusal of `specs/ap/verbs.md` R4 on stderr, exit 2 (4 when it cannot be written).
fn unknown() -> ExitCode {
    ExitCode::from(if std::io::stderr().write_all(UNKNOWN).is_ok() {
        2
    } else {
        4
    })
}
/// No argument: one JSON request on stdin, the answer on stdout and a refusal on stderr in the form of
/// `ap run`; a request that is no JSON, or one with neither `op` nor `case`, is refused as R4 says.
fn on_stdin() -> ExitCode {
    let mut bytes = vec![];
    let read = std::io::stdin().take(LIMIT + 1).read_to_end(&mut bytes);
    let result = match read {
        Err(_) => Err(fail("io_error", "stdin", Value::Null)),
        Ok(_) if bytes.len() as u64 > LIMIT => Err(error("input_too_large", "stdin")),
        Ok(_) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(r) => execute(&mut Host, &r),
            Err(_) => Err(error("usage", "args")),
        },
    };
    match result {
        Ok((v, status)) => {
            if writeln!(std::io::stdout(), "{v}").is_err() {
                return ExitCode::from(4);
            }
            ExitCode::from(status)
        }
        Err(e) if e.code == "usage" && e.field == "args" => unknown(),
        Err(e) => {
            let v = json!({"error":{"code":e.code,"field":e.field,"detail":e.detail}});
            if writeln!(std::io::stderr(), "{v}").is_err() {
                return ExitCode::from(4);
            }
            ExitCode::from(2)
        }
    }
}
/// No argument: a request on stdin (`on_stdin`). `add`, `amend`, `ready`, `drop`, `defer`, `undefer`,
/// `used` or `page` first: the unit object (`specs/ap/unit.md`); `review` first: a review of a page or a
/// plan (`specs/ap/unit-review.md`); `run`, `approve` or `reject` first: a unit driven, or the Lead's
/// word (`specs/ap/unit-run.md`); `write` first: the writer of a unit's page (`specs/ap/unit-write.md`).
/// Any other form is refused as `specs/ap/verbs.md` R4 says.
pub fn cli(argv: &[OsString]) -> ExitCode {
    if argv.is_empty() {
        return on_stdin();
    }
    if argv.first().is_some_and(|w| w == "review") {
        return page_review::cli(&argv[1..]);
    }
    if argv.first().is_some_and(|w| w == "run") {
        return drive::cli(&argv[1..]);
    }
    if argv.first().is_some_and(|w| w == "write") {
        return page_write::cli(&argv[1..]);
    }
    if let Some(op) = argv.first().and_then(|w| w.to_str())
        && (op == "approve" || op == "reject")
    {
        return drive::decide_cli(op, &argv[1..]);
    }
    if argv
        .first()
        .is_some_and(|w| object::WORDS.iter().any(|o| w == o))
    {
        return object::cli(argv);
    }
    unknown()
}

#[cfg(test)]
mod tests {
    use super::{redact, redact_full};

    /// Every pattern of the redaction, each replaced whole (or, after `token` and `Bearer`, its
    /// value), and the cut to the last 200 bytes at a character boundary.
    #[test]
    fn a_gh_reply_is_redacted_then_cut() {
        for (said, want) in [
            ("bad ghp_Ab12 end", "bad <redacted> end"),
            (
                "x gho_a ghs_b ghu_c ghr_d",
                "x <redacted> <redacted> <redacted> <redacted>",
            ),
            ("ghx_a gh_b", "ghx_a gh_b"),
            ("p=github_pat_11AB_cd!", "p=<redacted>!"),
            ("at https://me:pw@github.com/x", "at <redacted>github.com/x"),
            ("http://me:p:w@h", "<redacted>h"),
            (
                "https://github.com/x and a@b",
                "https://github.com/x and a@b",
            ),
            ("GH_TOKEN=abc next", "<redacted> next"),
            ("aGITHUB_TOKEN=abc", "a<redacted>"),
            ("TOKEN= x", "TOKEN= <redacted>"),
            (
                "Authorization: Bearer abc.def x",
                "Authorization: Bearer <redacted> x",
            ),
            ("{\"token\": \"abc\"}", "{\"token\": \"<redacted>"),
            ("Token=abc", "Token=<redacted>"),
            ("tokens are fine", "tokens are fine"),
            ("no secret here", "no secret here"),
        ] {
            assert_eq!(redact(said.as_bytes()), want, "{said}");
        }
        let long = format!("{}{}", "é".repeat(150), "x");
        let cut = redact(long.as_bytes());
        assert!(
            cut.len() <= 200 && cut.len() >= 199 && cut.ends_with("éx"),
            "{cut}"
        );
        assert_eq!(redact(b"\xff ok"), "\u{fffd} ok");
    }

    #[test]
    fn redact_full_keeps_full_length_and_scrubs_jwt_and_ghs() {
        let ghs = format!("ghs_{}", "b".repeat(36));
        let pat = format!("github_pat_{}", "a".repeat(30));
        let tok = format!(
            "eyJ{}.eyJ{}.{}",
            "h".repeat(12),
            "p".repeat(16),
            "s".repeat(20)
        );
        let pad = "z".repeat(260);
        let raw = format!("prefix {pad} {ghs} {pat} {tok} suffix");
        let full = redact_full(raw.as_bytes());
        assert!(full.len() > 200, "{full}");
        assert_eq!(
            full,
            format!("prefix {pad} <redacted> <redacted> <redacted> suffix")
        );
        for secret in [&ghs, &pat, &tok] {
            assert!(!full.contains(secret.as_str()));
            assert!(!redact(raw.as_bytes()).contains(secret.as_str()));
        }
        // Two-part or empty-header eyJ is not a JWT.
        assert_eq!(
            redact_full(b"eyJabc.def eyJ.eyJb.c"),
            "eyJabc.def eyJ.eyJb.c"
        );
    }

    #[test]
    fn redact_outer_tokens_containing_ghs_substring_without_trailing_leak() {
        let jwt_with_ghs = format!(
            "eyJ{}.eyJ{}.{}tail_secret",
            "h".repeat(12),
            "p".repeat(16),
            "sig_ghs_12345_"
        );
        let pat_with_ghs = format!(
            "github_pat_{}_ghs_12345_{}",
            "a".repeat(12),
            "tail_secret_pat"
        );
        let raw_jwt = format!("err: {jwt_with_ghs} done");
        let raw_pat = format!("err: {pat_with_ghs} done");
        let red_jwt = redact_full(raw_jwt.as_bytes());
        let red_pat = redact_full(raw_pat.as_bytes());
        assert_eq!(red_jwt, "err: <redacted> done");
        assert_eq!(red_pat, "err: <redacted> done");
        assert!(!red_jwt.contains("tail_secret"));
        assert!(!red_pat.contains("tail_secret_pat"));
        assert_eq!(redact(raw_jwt.as_bytes()), "err: <redacted> done");
        assert_eq!(redact(raw_pat.as_bytes()), "err: <redacted> done");

        // Left token boundary prevents mid-identifier splitting while allowing punctuation delimiters.
        let inner = format!("prefix_ghs_{}", "9".repeat(12));
        assert_eq!(redact_full(inner.as_bytes()), inner);
        let delimited = format!("auth=ghs_{}", "9".repeat(12));
        assert_eq!(redact_full(delimited.as_bytes()), "auth=<redacted>");
    }
}
