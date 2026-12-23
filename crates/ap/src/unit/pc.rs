//! Whether a fresh stage asks for the PC (`specs/ap/run.md` R78, R84, `specs/ap/unit-run.md` R45, R59,
//! `specs/ap/unit-review.md` R36).
use crate::host::System;
use crate::run::Runtime;
use serde_json::Value;

/// Whether a fresh stage of this unit's code asks for the PC: the one asker of every stage that
/// `ap unit` places (`specs/ap/run.md` R78). The request is not a resume, the policy has
/// `hosts.pc.stages`, and `crate::run::pc::admitted` accepts the request's runtime (null is
/// Claude), its `role` and whether it is plain: no `mcp_config`, no `expect.file`, and every file
/// of `files` (its `limits.read_only`) a regular file of at most 1 MiB. The policy is read with
/// `crate::policy::policy` and `crate::check::hosts`; a policy that cannot be read means do not ask
/// rather than a refusal. Reachability, load and memory stay with `ap run`'s placement
/// (`specs/ap/run.md` R58), which may keep the stage here with its reason.
pub fn free(s: &impl System, req: &Value, files: &[String]) -> bool {
    asks(s, req, files, crate::run::pc::admitted)
}
/// Whether a fresh implementer or fixer round of `ap unit run` asks for the PC (`specs/ap/unit-run.md`
/// R59): as `free`, with `crate::run::pc::author_admitted`, `ap run`'s admission of an author whose
/// work comes back as one patch (`specs/ap/run.md` R84), in place of a look's.
pub fn author(s: &impl System, req: &Value, files: &[String]) -> bool {
    asks(s, req, files, crate::run::pc::author_admitted)
}
fn asks(
    s: &impl System,
    req: &Value,
    files: &[String],
    admitted: fn(Runtime, &str, bool) -> bool,
) -> bool {
    if !req["resume"].is_null() {
        return false;
    }
    let Some(pc) = crate::policy::policy(s)
        .ok()
        .flatten()
        .and_then(|v| crate::check::hosts(&v).ok().flatten())
    else {
        return false;
    };
    let small = |p: &String| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() <= 1 << 20);
    let plain =
        req["mcp_config"].is_null() && req["expect"]["file"].is_null() && files.iter().all(small);
    let runtime = Runtime::of(req.get("runtime").filter(|v| !v.is_null()));
    pc.stages.is_some()
        && runtime.is_some_and(|r| admitted(r, req["role"].as_str().unwrap_or_default(), plain))
}

/// The first command of a unit's `verifier_questions`, a backticked span, that the PC does not serve
/// (`specs/ap/unit-run.md` R67): the PC's `ap` serves `ap check` alone (`specs/ap/run.md` R61), and
/// it has no `ont`, `gh`, `herdr`, `systemctl`, `journalctl`, `sqlite3` or `psql` to run. A span's
/// first word is read as written; the command returned is the span's first line, cut at 200 bytes on a character boundary; a span of no word, or of another program, is no such command.
pub fn unserved(questions: &str) -> Option<String> {
    const NOT_HERE: [&str; 7] = [
        "ont",
        "gh",
        "herdr",
        "systemctl",
        "journalctl",
        "sqlite3",
        "psql",
    ];
    questions.split('`').skip(1).step_by(2).find_map(|span| {
        let mut words = span.split_whitespace();
        let first = words.next()?;
        let not_served = match first {
            "ap" => words.next().is_some_and(|second| second != "check"),
            _ => NOT_HERE.contains(&first),
        };
        not_served.then(|| {
            // One line, at most 200 bytes, cut on a character boundary: what `ap run` takes as `not_on_pc`.
            let line = span.trim().lines().next().unwrap_or_default().trim_end();
            let mut end = line.len().min(200);
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            line[..end].trim_end().to_owned()
        })
    })
}
