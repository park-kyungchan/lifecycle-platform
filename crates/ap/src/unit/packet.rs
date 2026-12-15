//! The stage packet (`specs/ap/unit-run.md` R61): the cited clauses, the read-first ranges and the public
//! signatures of the write set's exact files, read from the unit's worktree when a stage of `ap unit run`
//! starts, so that the stage does not search for them. Deterministic: the same page and the same files give
//! the same bytes. It reads no path outside the worktree, fails no launch, and never enters `ap unit page`
//! or `page_digest`.
use super::scan;
use serde_json::Value;
use std::path::Path;

/// The heading of the packet's section.
pub const HEADING: &str = "## Stage packet (auto-packed)";
/// The most bytes of the whole section, its heading and its last line included.
pub const BUDGET: usize = 16_000;
/// The last line of a section cut at the budget.
pub const REACHED: &str = "... (packet budget reached)";
/// The most lines of one read-first range.
pub const RANGE_LINES: usize = 60;
/// The most signature lines of one file of the write set.
pub const SIGNATURE_LINES: usize = 40;
/// The largest file the packet reads.
pub const FILE_BYTES: u64 = 512 * 1024;
const SENTENCE: &str = "Read from the worktree when this stage started, each line as `<line number>: <text>`; the files themselves stay the truth, and a line that holds a secret's form is withheld.";

/// A file of the worktree as the packet reads it.
enum File {
    Text(String),
    /// Absent: a file the unit is to make.
    Missing,
    /// Not read: the reason.
    Skipped(&'static str),
}

/// The section `## Stage packet (auto-packed)` of the unit `u` read from `worktree`, ending with a line
/// feed and at most `BUDGET` bytes; empty when the worktree cannot be read or nothing is to be packed.
pub fn build(u: &Value, worktree: &Path) -> String {
    let Ok(root) = worktree.canonicalize() else {
        return String::new();
    };
    if !root.is_dir() {
        return String::new();
    }
    let entries = |k: &str| -> Vec<&str> {
        let list = u[k].as_array().into_iter().flatten();
        list.filter_map(Value::as_str).collect()
    };
    let mut body: Vec<String> = Vec::new();
    let clauses = clauses(&root, &entries("specs"));
    let ranges = ranges(&root, &entries("read_first"));
    let signatures = signatures(&root, &entries("write_set"));
    for (heading, part) in [
        ("Cited clauses", clauses),
        ("Read first", ranges),
        ("Write set signatures", signatures),
    ] {
        if !part.is_empty() {
            body.push(String::new());
            body.push(format!("### {heading}"));
            body.extend(part);
        }
    }
    if body.is_empty() {
        return String::new();
    }
    let mut lines = vec![HEADING.to_owned(), String::new(), SENTENCE.to_owned()];
    lines.extend(body);
    bounded(&lines)
}

/// The lines joined, each ending with a line feed; past `BUDGET`, the whole lines that fit before
/// `REACHED`.
fn bounded(lines: &[String]) -> String {
    let all: usize = lines.iter().map(|l| l.len() + 1).sum();
    if all <= BUDGET {
        return lines.iter().map(|l| format!("{l}\n")).collect();
    }
    let room = BUDGET - (REACHED.len() + 1);
    let mut out = String::new();
    for l in lines {
        if out.len() + l.len() + 1 > room {
            break;
        }
        out.push_str(l);
        out.push('\n');
    }
    out.push_str(REACHED);
    out.push('\n');
    out
}

/// A relative path of components joined by single `/`, none empty, `.`, `..` or `.git`, holding no glob.
fn plain_path(t: &str) -> bool {
    !t.is_empty()
        && !t.chars().any(char::is_control)
        && t.split('/').all(|c| {
            !c.is_empty() && c != "." && c != ".." && c != ".git" && !c.contains(['*', '?', '['])
        })
}

/// The file `rel` below `root` (a canonical directory), read only when it resolves, links followed, to a
/// regular file below `root` of at most `FILE_BYTES`.
fn read(root: &Path, rel: &str) -> File {
    if !plain_path(rel) {
        return File::Skipped("path refused");
    }
    let at = root.join(rel);
    let Ok(real) = at.canonicalize() else {
        // A link that leads nowhere is refused; a path with nothing at it is a file still to make.
        return match at.symlink_metadata() {
            Ok(_) => File::Skipped("path refused"),
            Err(_) => File::Missing,
        };
    };
    if !real.starts_with(root) {
        return File::Skipped("path refused");
    }
    match real.metadata() {
        Ok(m) if !m.is_file() => File::Skipped("not a file"),
        Ok(m) if m.len() > FILE_BYTES => File::Skipped("larger than 512 KiB"),
        Ok(_) => match std::fs::read(&real) {
            Ok(bytes) => File::Text(String::from_utf8_lossy(&bytes).into_owned()),
            Err(_) => File::Skipped("unreadable"),
        },
        Err(_) => File::Skipped("unreadable"),
    }
}

/// One packed line: its number and its text, or the form that withholds it.
fn numbered(n: usize, line: &str) -> String {
    match scan::form(line.as_bytes()) {
        Some(form) => format!("{n}: (withheld: {form})"),
        None => format!("{n}: {line}"),
    }
}

/// (a) For each entry `<path>#R<n>`, the paragraph `- R<n>:` of the file: its line and the lines after it
/// up to an empty line, a heading or the next item.
fn clauses(root: &Path, specs: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in specs {
        let Some((path, anchor)) = entry.split_once('#') else {
            continue;
        };
        let Some(number) = anchor
            .strip_prefix('R')
            .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        let text = match read(root, path) {
            File::Text(t) => t,
            File::Missing => {
                out.push(format!("{entry} (no such file)"));
                continue;
            }
            File::Skipped(why) => {
                out.push(format!("{entry} ({why})"));
                continue;
            }
        };
        let lines: Vec<&str> = text.lines().collect();
        let (colon, draft) = (format!("- R{number}:"), format!("- R{number} ["));
        let Some(start) = lines
            .iter()
            .position(|l| l.starts_with(&colon) || l.starts_with(&draft))
        else {
            out.push(format!("{entry} (no such clause)"));
            continue;
        };
        out.push((*entry).to_owned());
        out.push(numbered(start + 1, lines[start]));
        for (i, l) in lines.iter().enumerate().skip(start + 1) {
            if l.trim().is_empty() || l.starts_with("- ") || l.starts_with('#') {
                break;
            }
            out.push(numbered(i + 1, l));
        }
    }
    out
}

/// The path and the range `a..=b` of a read-first entry `<path>:<a>-<b>` (or `<path>:<a>`), before any
/// words after a space.
fn range_of(entry: &str) -> Option<(&str, usize, usize)> {
    let first = entry.split_whitespace().next()?;
    let (path, range) = first.rsplit_once(':')?;
    let number = |t: &str| t.parse::<usize>().ok().filter(|n| *n > 0);
    let (a, b) = match range.split_once('-') {
        Some((a, b)) => (number(a)?, number(b)?),
        None => (number(range)?, number(range)?),
    };
    (a <= b).then_some((path, a, b))
}

/// (b) For each entry `<path>:<a>-<b>`, its lines `a..=b`, at most `RANGE_LINES` of them.
fn ranges(root: &Path, read_first: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in read_first {
        let Some((path, a, b)) = range_of(entry) else {
            continue;
        };
        let name = format!("{path}:{a}-{b}");
        let text = match read(root, path) {
            File::Text(t) => t,
            File::Missing => {
                out.push(format!("{name} (no such file)"));
                continue;
            }
            File::Skipped(why) => {
                out.push(format!("{name} ({why})"));
                continue;
            }
        };
        let last = b.min(a + RANGE_LINES - 1);
        let taken: Vec<(usize, &str)> = (text.lines().enumerate())
            .map(|(i, l)| (i + 1, l))
            .filter(|(n, _)| (a..=last).contains(n))
            .collect();
        match taken.last() {
            None => out.push(format!("{name} (no such lines)")),
            Some((end, _)) if *end < b => out.push(format!("{name} (lines {a}-{end} packed)")),
            Some(_) => out.push(name),
        }
        out.extend(taken.iter().map(|(n, l)| numbered(*n, l)));
    }
    out
}

/// Whether `line` is a top-level public signature of a file with the extension `ext`.
fn signature(ext: &str, line: &str) -> bool {
    let starts = |words: &[&str]| words.iter().any(|w| line.starts_with(w));
    match ext {
        "rs" => starts(&["pub fn ", "pub struct ", "pub enum ", "pub trait "]),
        "py" => starts(&["def ", "class "]),
        "md" => line.starts_with("## "),
        _ => false,
    }
}

/// (c) For each exact path of the write set of a kind that has signatures (`.rs`, `.py`, `.md`), its
/// top-level public signatures, at most `SIGNATURE_LINES` of them; a file still to make is `(new file)`.
fn signatures(root: &Path, write_set: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for path in write_set {
        if path.ends_with("/**") || path.contains('*') {
            continue;
        }
        let ext = Path::new(path).extension().and_then(|e| e.to_str());
        let Some(ext) = ext.filter(|e| matches!(*e, "rs" | "py" | "md")) else {
            continue;
        };
        let text = match read(root, path) {
            File::Text(t) => t,
            File::Missing => {
                out.push(format!("{path} (new file)"));
                continue;
            }
            File::Skipped(why) => {
                out.push(format!("{path} ({why})"));
                continue;
            }
        };
        let found: Vec<(usize, &str)> = (text.lines().enumerate())
            .filter(|(_, l)| signature(ext, l))
            .map(|(i, l)| (i + 1, l.trim_end()))
            .collect();
        match found.len() {
            0 => out.push(format!("{path} (no public signature)")),
            n if n > SIGNATURE_LINES => {
                out.push(format!(
                    "{path} (the first {SIGNATURE_LINES} of {n} signatures)"
                ));
            }
            _ => out.push((*path).to_owned()),
        }
        let shown = found.iter().take(SIGNATURE_LINES);
        out.extend(shown.map(|(n, l)| numbered(*n, l)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_entry_reads_its_path_and_numbers() {
        assert_eq!(
            range_of("crates/a.rs:1-120 page rendering"),
            Some(("crates/a.rs", 1, 120))
        );
        assert_eq!(range_of("a.md:7"), Some(("a.md", 7, 7)));
        assert_eq!(range_of("a.md"), None);
        assert_eq!(range_of("a.md:9-3"), None);
        assert_eq!(range_of("a.md:0-3"), None);
    }

    #[test]
    fn a_path_outside_the_grammar_is_refused() {
        for bad in [
            "../x",
            "a/../b",
            "/etc/passwd",
            ".git/config",
            "a//b",
            "a/*",
            "",
        ] {
            assert!(!plain_path(bad), "{bad}");
        }
        assert!(plain_path("crates/ap/src/unit.rs"));
    }

    #[test]
    fn the_budget_cuts_at_a_whole_line() {
        let lines: Vec<String> = (0..2000).map(|i| format!("line {i:05}")).collect();
        let out = bounded(&lines);
        assert!(out.len() <= BUDGET);
        assert!(out.ends_with(&format!("\n{REACHED}\n")));
        assert!(
            out.lines()
                .rev()
                .nth(1)
                .is_some_and(|l| l.starts_with("line "))
        );
    }
}
