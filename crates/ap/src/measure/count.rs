//! The counts of R7 (`specs/ap/measure.md`): what one tool call reads and writes, and the refusals one tool result
//! shows. Only counts leave this file: no command, input or text.
use crate::host::{Failure, fail};
use serde_json::Value;
use std::collections::BTreeMap;

/// The store read and write verbs of one domain CLI configured under `measure.domain_clis`
/// (`specs/ap/measure.md` R7, `specs/ap/policy.md` R12).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DomainCli {
    pub reads: Vec<String>,
    pub writes: Vec<String>,
}

/// Configured domain CLIs by command basename (`measure.domain_clis`).
pub type DomainClis = BTreeMap<String, DomainCli>;

const VALUE_OPTIONS: [&str; 4] = ["--store", "--sql-store", "--now", "--client"];

fn policy_invalid(detail: impl Into<String>) -> Failure {
    fail("policy_invalid", "policy", Value::String(detail.into()))
}

fn valid_command_name(cmd: &str) -> bool {
    !cmd.is_empty()
        && cmd.len() <= 128
        && !cmd.contains('/')
        && cmd.bytes().all(|b| (b'!'..=b'~').contains(&b))
}

fn valid_verb(v: &str) -> bool {
    let words: Vec<&str> = v.split_whitespace().collect();
    (1..=2).contains(&words.len())
        && words.join(" ") == v
        && words.iter().all(|w| {
            !w.is_empty()
                && w.len() <= 80
                && !w.starts_with('-')
                && w.bytes().all(|b| (b'!'..=b'~').contains(&b))
        })
}

fn parse_verb_list(
    spec: &serde_json::Map<String, Value>,
    cmd: &str,
    field: &str,
) -> Result<Vec<String>, Failure> {
    let Some(arr) = spec.get(field).and_then(Value::as_array) else {
        return Err(policy_invalid(format!(
            "measure.domain_clis.{cmd}.{field} is not an array of verbs"
        )));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(policy_invalid(format!(
                "measure.domain_clis.{cmd}.{field} holds a non-string verb"
            )));
        };
        if !valid_verb(s) {
            return Err(policy_invalid(format!(
                "measure.domain_clis.{cmd}.{field} holds an invalid verb"
            )));
        }
        out.push(s.to_owned());
    }
    Ok(out)
}

/// Validates and extracts `measure.domain_clis` from a parsed policy object (`specs/ap/policy.md` R12).
/// An absent `measure` or `measure.domain_clis` member passes and returns an empty map.
pub(crate) fn policy_domain_clis(root: &Value) -> Result<DomainClis, Failure> {
    let Some(measure) = root.get("measure") else {
        return Ok(DomainClis::new());
    };
    let Some(obj) = measure.as_object() else {
        return Err(policy_invalid("measure is not an object"));
    };
    if let Some(k) = obj.keys().find(|k| k.as_str() != "domain_clis") {
        return Err(policy_invalid(format!(
            "measure.{k} is not a member of measure"
        )));
    }
    let Some(raw) = obj.get("domain_clis") else {
        return Ok(DomainClis::new());
    };
    let Some(clis) = raw.as_object() else {
        return Err(policy_invalid("measure.domain_clis is not an object"));
    };
    let mut out = DomainClis::new();
    for (cmd, spec) in clis {
        if !valid_command_name(cmd) {
            return Err(policy_invalid(format!(
                "measure.domain_clis.{cmd} is not a valid command name"
            )));
        }
        let Some(spec_obj) = spec.as_object() else {
            return Err(policy_invalid(format!(
                "measure.domain_clis.{cmd} is not an object"
            )));
        };
        if let Some(k) = spec_obj
            .keys()
            .find(|k| !matches!(k.as_str(), "reads" | "writes"))
        {
            return Err(policy_invalid(format!(
                "measure.domain_clis.{cmd}.{k} is not a member"
            )));
        }
        let reads = parse_verb_list(spec_obj, cmd, "reads")?;
        let writes = parse_verb_list(spec_obj, cmd, "writes")?;
        if reads.iter().any(|r| writes.contains(r)) {
            return Err(policy_invalid(format!(
                "measure.domain_clis.{cmd} lists a verb in both reads and writes"
            )));
        }
        out.insert(cmd.clone(), DomainCli { reads, writes });
    }
    Ok(out)
}

/// The reads and writes of one call or one day.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Counts {
    pub file_reads: u64,
    pub file_writes: u64,
    pub store_reads: u64,
    pub store_writes: u64,
}
impl Counts {
    pub fn add(&mut self, o: Counts) {
        self.file_reads += o.file_reads;
        self.file_writes += o.file_writes;
        self.store_reads += o.store_reads;
        self.store_writes += o.store_writes;
    }
}

const STORE_READS: [&str; 7] = [
    "ont_describe",
    "ont_get",
    "ont_search",
    "ont_log",
    "ont_fn",
    "ont_action_list",
    "ont_action_validate",
];

/// What one `tool_use` block of the tool `name` with the input `input` counts. `REPL` and `Poll`, the carriers of a
/// code-mode script, count nothing: the calls of the script are lines of their own.
pub fn of_tool(name: &str, input: &Value) -> Counts {
    of_tool_with(name, input, &DomainClis::new())
}

/// Like [`of_tool`], additionally counting configured `measure.domain_clis` calls in `Bash` commands.
pub fn of_tool_with(name: &str, input: &Value, domain_clis: &DomainClis) -> Counts {
    let mut c = Counts::default();
    match name {
        "Read" | "Grep" | "Glob" => c.file_reads = 1,
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => c.file_writes = 1,
        "Bash" => {
            return of_bash_with(input["command"].as_str().unwrap_or_default(), domain_clis);
        }
        _ => match name.strip_prefix("mcp__ont__") {
            Some("ont_action_apply") => c.store_writes = 1,
            Some(tool) if STORE_READS.contains(&tool) => c.store_reads = 1,
            _ => {}
        },
    }
    c
}

/// What one Antigravity `tool_calls[]` entry counts (`specs/ap/measure.md` R7).
/// Handles native AGY tool names (`read_file`, `write_file`, `edit_file`, `run_command`, ...)
/// and `mcp__ont__*` / `mcp_ont_*` calls. Only counts leave this function.
pub fn of_agy_tool(name: &str, args: &Value, domain_clis: &DomainClis) -> Counts {
    let mut c = Counts::default();
    match name {
        "read_file" | "view_file" | "view_file_outline" | "view_code_item" | "grep_search"
        | "find_by_name" | "list_dir" => c.file_reads = 1,
        "write_file"
        | "write_to_file"
        | "edit_file"
        | "replace_file_content"
        | "multi_replace_file_content" => c.file_writes = 1,
        "run_command" => {
            let cmd = args["CommandLine"]
                .as_str()
                .or_else(|| args["command"].as_str())
                .unwrap_or_default();
            return of_bash_with(cmd, domain_clis);
        }
        _ => match name
            .strip_prefix("mcp__ont__")
            .or_else(|| name.strip_prefix("mcp_ont_"))
        {
            Some("ont_action_apply") => c.store_writes = 1,
            Some(tool) if STORE_READS.contains(&tool) => c.store_reads = 1,
            _ => {}
        },
    }
    c
}

/// The parts of a shell command: split at `&&`, `||`, `;`, `|` and line breaks outside quotes.
fn parts(command: &str) -> Vec<String> {
    let (mut out, mut cur) = (vec![], String::new());
    let (mut single, mut double) = (false, false);
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if !single => {
                cur.push(ch);
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            '\'' if !double => {
                single = !single;
                cur.push(ch);
            }
            '"' if !single => {
                double = !double;
                cur.push(ch);
            }
            '\n' => {
                // A line break ends a part even inside an open quote: a heredoc's line is read as a part.
                (single, double) = (false, false);
                out.push(std::mem::take(&mut cur));
            }
            ';' | '|' if !single && !double => {
                if ch == '|' && chars.peek() == Some(&'|') {
                    chars.next();
                }
                out.push(std::mem::take(&mut cur));
            }
            '&' if !single && !double && chars.peek() == Some(&'&') => {
                chars.next();
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    out.push(cur);
    out
}

fn assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Whether a part redirects (`>` or `>>`, outside quotes) to a path other than `/dev/null`; a target `&<n>` is a
/// descriptor, no path.
fn redirects(part: &str) -> bool {
    let b = part.as_bytes();
    let (mut single, mut double, mut i) = (false, false, 0);
    while i < b.len() {
        match b[i] {
            b'\\' if !single => i += 1,
            b'\'' if !double => single = !single,
            b'"' if !single => double = !double,
            b'>' if !single && !double => {
                let mut j = i + 1;
                if b.get(j) == Some(&b'>') {
                    j += 1;
                }
                let rest = part[j..].trim_start();
                let target: String = rest
                    .chars()
                    .take_while(|c| !c.is_whitespace() && !matches!(c, ';' | '|' | '&' | ')'))
                    .filter(|c| !matches!(c, '"' | '\''))
                    .collect();
                if !rest.starts_with('&') && !target.is_empty() && target != "/dev/null" {
                    return true;
                }
                i = j;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// The words after the leading `cd <dir>`, `set`, `export`, `time` and assignments.
fn command_words(part: &str) -> Vec<&str> {
    let mut words: Vec<&str> = part.split_whitespace().collect();
    loop {
        match words.first() {
            Some(&"cd") => {
                words.drain(..words.len().min(2));
            }
            Some(&("set" | "export" | "time")) => {
                words.remove(0);
            }
            Some(w) if assignment(w) => {
                words.remove(0);
            }
            _ => return words,
        }
    }
}

/// Skips a program's options with a value before its verb (`git -C <dir>`, `ont --store <path>`).
fn verb_after<'a>(rest: &[&'a str], with_value: &[&str]) -> (Option<&'a str>, Option<&'a str>) {
    let mut i = 0;
    while let Some(w) = rest.get(i) {
        if with_value.contains(w) {
            i += 2;
        } else if with_value.iter().any(|o| w.starts_with(&format!("{o}="))) {
            i += 1;
        } else {
            break;
        }
    }
    (rest.get(i).copied(), rest.get(i + 1).copied())
}

/// First non-option argument (and the argument after it) for a domain CLI: skips value options
/// (`--store`, `--sql-store`, `--now`, `--client`, with space or `=`) and flag options.
fn domain_verb_after<'a>(
    rest: &[&'a str],
    with_value: &[&str],
) -> (Option<&'a str>, Option<&'a str>) {
    let mut i = 0;
    while let Some(w) = rest.get(i) {
        if with_value.contains(w) {
            i += 2;
        } else if with_value.iter().any(|o| w.starts_with(&format!("{o}="))) {
            i += 1;
        } else if *w == "--" {
            i += 1;
            break;
        } else if w.starts_with('-') && *w != "-" {
            i += 1;
        } else {
            break;
        }
    }
    (rest.get(i).copied(), rest.get(i + 1).copied())
}

const AP_WRITES: [&str; 7] = [
    "request", "intent", "deliver", "run", "api", "resource", "measure",
];
const UNIT_WRITES: [&str; 9] = [
    "add", "amend", "ready", "drop", "review", "approve", "reject", "run", "write",
];
const ONT_READS: [&str; 7] = [
    "search",
    "get",
    "aggregate",
    "describe",
    "log",
    "around",
    "fn",
];
const GIT_WRITES: [&str; 4] = ["add", "commit", "mv", "rm"];
const GIT_READS: [&str; 10] = [
    "show",
    "log",
    "diff",
    "grep",
    "ls-tree",
    "status",
    "rev-parse",
    "cat-file",
    "ls-files",
    "blame",
];
const WRITERS: [&str; 8] = [
    "tee", "mv", "cp", "rm", "mkdir", "install", "chmod", "touch",
];
const READERS: [&str; 15] = [
    "cat",
    "sed",
    "grep",
    "rg",
    "head",
    "tail",
    "wc",
    "ls",
    "find",
    "awk",
    "jq",
    "diff",
    "sha256sum",
    "stat",
    "du",
];

/// What one `Bash` command counts (R7): each part once by its first words, and one file write more for a part that
/// is not `ap` or `ont` and redirects to a path.
pub fn of_bash(command: &str) -> Counts {
    of_bash_with(command, &DomainClis::new())
}

/// Like [`of_bash`], additionally counting configured `measure.domain_clis` calls by verb.
pub fn of_bash_with(command: &str, domain_clis: &DomainClis) -> Counts {
    let mut c = Counts::default();
    for part in parts(command) {
        let words = command_words(&part);
        let Some((first, rest)) = words.split_first() else {
            continue;
        };
        let program = first.rsplit('/').next().unwrap_or(first);
        match program {
            "ap" => {
                let (verb, sub) = (rest.first().copied(), rest.get(1).copied());
                match verb {
                    Some(v) if AP_WRITES.contains(&v) => c.store_writes += 1,
                    Some("unit") if sub.is_some_and(|s| UNIT_WRITES.contains(&s)) => {
                        c.store_writes += 1;
                    }
                    Some("status") => c.store_reads += 1,
                    _ => {}
                }
            }
            "ont" => match verb_after(rest, &VALUE_OPTIONS).0 {
                Some("action") => c.store_writes += 1,
                Some(v) if ONT_READS.contains(&v) => c.store_reads += 1,
                _ => {}
            },
            _ => {
                if let Some(cli) = domain_clis.get(program) {
                    let (v1, v2) = domain_verb_after(rest, &VALUE_OPTIONS);
                    let mut matched = false;
                    if let (Some(a), Some(b)) = (v1, v2) {
                        let two = format!("{a} {b}");
                        if cli.writes.iter().any(|x| x == &two) {
                            c.store_writes += 1;
                            matched = true;
                        } else if cli.reads.iter().any(|x| x == &two) {
                            c.store_reads += 1;
                            matched = true;
                        }
                    }
                    if !matched && let Some(a) = v1 {
                        if cli.writes.iter().any(|x| x == a) {
                            c.store_writes += 1;
                        } else if cli.reads.iter().any(|x| x == a) {
                            c.store_reads += 1;
                        }
                    }
                } else {
                    match program {
                        "git" => match verb_after(rest, &["-C", "-c"]).0 {
                            Some(v) if GIT_WRITES.contains(&v) => c.file_writes += 1,
                            Some(v) if GIT_READS.contains(&v) => c.file_reads += 1,
                            _ => {}
                        },
                        "sed"
                            if rest
                                .iter()
                                .any(|w| w.starts_with("-i") || w.starts_with("--in-place")) =>
                        {
                            c.file_writes += 1;
                        }
                        p if WRITERS.contains(&p) => c.file_writes += 1,
                        p if READERS.contains(&p) => c.file_reads += 1,
                        _ => {}
                    }
                }
                if redirects(&part) {
                    c.file_writes += 1;
                }
            }
        }
    }
    c
}

/// The objects of a JSON value that are refusals: `{"error":{...}}` with a string `code` (of `ap`) and an object with
/// a string `code` and `"status":"refused"` (of `ont`), as `(code, field)`.
fn collect(v: &Value, out: &mut Vec<(String, String)>) {
    match v {
        Value::Object(o) => {
            let field = |x: &Value| x["field"].as_str().unwrap_or_default().to_owned();
            if let Some(e) = o.get("error").filter(|e| e.is_object())
                && let Some(code) = e["code"].as_str()
            {
                out.push((code.to_owned(), field(e)));
            }
            if let Some(code) = o.get("code").and_then(Value::as_str)
                && o.get("status").and_then(Value::as_str) == Some("refused")
            {
                out.push((code.to_owned(), field(v)));
            }
            o.values().for_each(|x| collect(x, out));
        }
        Value::Array(a) => a.iter().for_each(|x| collect(x, out)),
        _ => {}
    }
}

fn found_in(text: &str) -> BTreeMap<(String, String), u64> {
    let mut out = vec![];
    let mut i = 0;
    while let Some(at) = text[i..].find('{') {
        let from = i + at;
        let opens = text[from + 1..].trim_start();
        if opens.starts_with('"') {
            let mut stream = serde_json::Deserializer::from_str(&text[from..]).into_iter::<Value>();
            if let Some(Ok(v)) = stream.next() {
                collect(&v, &mut out);
                i = from + stream.byte_offset().max(1);
                continue;
            }
        }
        i = from + 1;
    }
    let mut counted = BTreeMap::new();
    for k in out {
        *counted.entry(k).or_insert(0) += 1;
    }
    counted
}

/// The refusals one tool result's text shows (R7), by code and field: as the text is, or with its escaped quotes
/// read as quotes (a result that carries another's as a JSON string), whichever shows more of each.
pub fn refusals(text: &str) -> BTreeMap<(String, String), u64> {
    let mut plain = found_in(text);
    if text.contains("\\\"") {
        for (k, n) in found_in(&text.replace("\\\\", "\\").replace("\\\"", "\"")) {
            let e = plain.entry(k).or_insert(0);
            *e = (*e).max(n);
        }
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: specs/ap/measure.md#R7
    #[test]
    fn sql_store_option_is_skipped_before_the_verb() {
        let c = of_bash(
            "ont --sql-store /var/lib/ont/v2/academy search --type student; \
             ont --sql-store=/var/lib/ont/v2/academy action apply < x.json; \
             ont --now 2026-12-09T00:00:00Z --sql-store /s fn share",
        );
        assert_eq!(c.store_reads, 2);
        assert_eq!(c.store_writes, 1);
    }

    // spec: specs/ap/measure.md#R7
    #[test]
    fn domain_cli_verbs_count_as_store_calls() {
        let mut clis = DomainClis::new();
        clis.insert(
            "edu-academy-memory".into(),
            DomainCli {
                reads: vec![
                    "brief".into(),
                    "inquiry list".into(),
                    "inquiry".into(),
                    "show".into(),
                ],
                writes: vec![
                    "note".into(),
                    "remind open".into(),
                    "inquiry log".into(),
                    "day-close".into(),
                ],
            },
        );
        let c = of_bash_with(
            "/usr/local/bin/edu-academy-memory --store /var/lib/ont/v2/academy brief s1 && \
             edu-academy-memory --sql-store /s inquiry log --student s1 && \
             edu-academy-memory --now 2026-12-09T00:00:00Z inquiry list && \
             edu-academy-memory --json remind open s1 && \
             edu-academy-memory unknown-verb",
            &clis,
        );
        // brief (read), inquiry log (write, two-word beats one-word "inquiry"), inquiry list (read),
        // remind open (write), unknown-verb (none).
        assert_eq!(c.store_reads, 2);
        assert_eq!(c.store_writes, 2);
        assert_eq!(c.file_reads, 0);
        assert_eq!(c.file_writes, 0);
        // Without configured domain_clis, nothing is counted.
        let empty = of_bash("edu-academy-memory --store /s brief s1 && edu-academy-memory note s1");
        assert_eq!(empty, Counts::default());
    }

    // spec: specs/ap/measure.md#R7
    #[test]
    fn agy_tool_calls_count_reads_writes_commands_and_ont_mcp() {
        let clis = DomainClis::new();
        assert_eq!(
            of_agy_tool("read_file", &serde_json::json!({"Path": "/x"}), &clis),
            Counts {
                file_reads: 1,
                ..Counts::default()
            }
        );
        assert_eq!(
            of_agy_tool(
                "write_file",
                &serde_json::json!({"Path": "/x", "Content": "y"}),
                &clis
            ),
            Counts {
                file_writes: 1,
                ..Counts::default()
            }
        );
        assert_eq!(
            of_agy_tool("edit_file", &serde_json::json!({"Path": "/x"}), &clis),
            Counts {
                file_writes: 1,
                ..Counts::default()
            }
        );
        assert_eq!(
            of_agy_tool(
                "run_command",
                &serde_json::json!({"CommandLine": "cat a.txt && ont --sql-store /s search --type run && ont --sql-store /s action apply"}),
                &clis
            ),
            Counts {
                file_reads: 1,
                store_reads: 1,
                store_writes: 1,
                file_writes: 0,
            }
        );
        assert_eq!(
            of_agy_tool("mcp__ont__ont_get", &serde_json::json!({}), &clis),
            Counts {
                store_reads: 1,
                ..Counts::default()
            }
        );
        assert_eq!(
            of_agy_tool("mcp__ont__ont_action_apply", &serde_json::json!({}), &clis),
            Counts {
                store_writes: 1,
                ..Counts::default()
            }
        );
        assert_eq!(
            of_agy_tool("update_steps", &serde_json::json!({}), &clis),
            Counts::default()
        );
        assert_eq!(
            of_agy_tool("read_url_content", &serde_json::json!({}), &clis),
            Counts::default()
        );
    }
}
