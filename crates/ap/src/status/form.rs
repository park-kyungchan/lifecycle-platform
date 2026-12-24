//! The form of a task directory, as one line of the brief (`specs/ap/status.md` R68).
use super::one;
use std::path::{Component, Path};

/// What a task directory may hold at its top; names that begin with a dot are not looked at.
/// The same list stands in `content/runtime-references/TASK-DIRECTORY.md`.
const NAMES: [&str; 11] = [
    "AGENTS.md",
    "CLAUDE.md",
    "START.md",
    "DESIGN.md",
    "PLAN.md",
    "interview",
    "research",
    "orders",
    "reviews",
    "real",
    "wt",
];
/// The most lines of a START.md: every start of a session loads it whole.
const START_LINES: usize = 40;
const GUIDE: &str = "see TASK-DIRECTORY.md in /root/.agents/runtime-references";

/// One line of at most `max` bytes when the task directory that holds `dir` has left the form, else
/// None. Only a directory with a START.md took the form on; every other one is left alone. It reads
/// the names at the top and the length of START.md, nothing else, and what it cannot read is no finding.
pub(super) fn line(work: &Path, dir: &str, max: usize) -> Option<String> {
    let mut parts = Path::new(dir).strip_prefix(work).ok()?.components();
    let Component::Normal(name) = parts.next()? else {
        return None;
    };
    let at = work.join(name);
    let start = at.join("START.md");
    if !std::fs::metadata(&start).ok()?.is_file() {
        return None;
    }
    let bytes = std::fs::read(&start).ok()?;
    let long = String::from_utf8_lossy(&bytes).lines().count();
    let mut outside: Vec<String> = (std::fs::read_dir(&at).ok()?.flatten())
        .map(|e| one(&e.file_name().to_string_lossy()))
        .filter(|n| !n.starts_with('.') && !NAMES.contains(&n.as_str()))
        .collect();
    outside.sort();
    let length = match long > START_LINES {
        true => format!("START.md has {long} lines, at most {START_LINES}; "),
        false => String::new(),
    };
    if outside.is_empty() && length.is_empty() {
        return None;
    }
    let mut shown = outside.len();
    loop {
        let names = match (outside.len(), outside.len() - shown) {
            (0, _) => String::new(),
            (_, 0) => format!("outside it {}; ", outside.join(", ")),
            (all, _) if shown == 0 => format!("{all} names outside it; "),
            (_, left) => format!(
                "outside it {} (+{left} more); ",
                outside[..shown].join(", ")
            ),
        };
        let line = format!("form of this directory: {length}{names}{GUIDE}");
        if line.len() <= max || shown == 0 {
            return Some(line);
        }
        shown -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn work(name: &str) -> std::path::PathBuf {
        let at = std::env::temp_dir().join(format!("ap-form-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&at);
        fs::create_dir_all(at.join("one/wt/tree")).unwrap();
        at
    }

    // spec: specs/ap/status.md#R68
    #[test]
    fn r68_a_directory_in_the_form_or_without_a_start_file_gives_no_line() {
        let w = work("quiet");
        let one = w.join("one");
        fs::write(one.join("STATE.md"), "x").unwrap();
        let dir = one.to_str().unwrap().to_owned();
        assert_eq!(line(&w, &dir, 232), None);
        fs::remove_file(one.join("STATE.md")).unwrap();
        fs::write(one.join("START.md"), "a line\n".repeat(40)).unwrap();
        for name in &NAMES[5..] {
            fs::create_dir_all(one.join(name)).unwrap();
        }
        fs::create_dir_all(one.join(".claude")).unwrap();
        assert_eq!(line(&w, &dir, 232), None);
        for other in [w.to_str().unwrap(), "/somewhere/else", "relative"] {
            assert_eq!(line(&w, other, 232), None);
        }
        assert_eq!(line(&w, &format!("{}/../x", w.display()), 232), None);
        fs::remove_dir_all(&w).unwrap();
    }

    // spec: specs/ap/status.md#R68
    #[test]
    fn r68_names_outside_the_form_and_a_long_start_file_are_named_within_the_bound() {
        let w = work("loud");
        let one = w.join("one");
        fs::write(one.join("START.md"), "a line\n".repeat(41)).unwrap();
        fs::write(one.join("SETTLED.md"), "x").unwrap();
        fs::create_dir_all(one.join("earlier")).unwrap();
        // A worktree below the directory belongs to it.
        let dir = one.join("wt/tree").to_str().unwrap().to_owned();
        let said = line(&w, &dir, 232).unwrap();
        assert_eq!(
            said,
            format!(
                "form of this directory: START.md has 41 lines, at most 40; \
                 outside it SETTLED.md, earlier; {GUIDE}"
            )
        );
        for n in 0..30 {
            fs::write(one.join(format!("RESULT-{n:02}.md")), "x").unwrap();
        }
        let said = line(&w, &dir, 232).unwrap();
        assert!(said.len() <= 232 && said.contains(" more); "), "{said}");
        fs::remove_dir_all(&w).unwrap();
    }
}
