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
/// `crate::work::policy` and `crate::check::hosts`; a policy that cannot be read means do not ask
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
    let Some(pc) = crate::work::policy(s)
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
