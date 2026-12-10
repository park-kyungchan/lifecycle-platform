//! Whether a fresh look asks for the PC (`specs/ap/unit-run.md` R45, `specs/ap/unit-review.md` R36).
use crate::host::System;
use serde_json::Value;

/// Whether the look of a fresh session asks for the PC: the look is not a resume, the policy has
/// `hosts.pc.stages`, the runtime is null or `claude`, and every `read_only` entry is a regular
/// file of at most 1 MiB. This is the same test as `drive.rs` `pc_free` (with the `!resume`
/// check) so a later unit can make `drive.rs` call it; it reads the policy with
/// `crate::work::policy` and `crate::check::hosts`, and a policy that cannot be read means do not
/// ask rather than a refused look. Reachability, load and memory stay with `ap run`'s placement
/// (`specs/ap/run.md` R58).
pub fn free(s: &impl System, req: &Value, files: &[String]) -> bool {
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
    let claude = req["runtime"].is_null() || req["runtime"] == "claude";
    pc.stages.is_some() && claude && files.iter().all(small)
}
