# Routing and failure policy excerpt (synthetic)

- The Claude pool is for the Lead (design, plan, judging) and its counsel, the Codex pool for cross-family review; do not assign or swap `implementer` or `fixer` work onto Claude or Codex.
- Never silently swap models on failure.
- Never retry the exact failing command unchanged; inspect the target/failure first and report `code@path:line` with one cause before choosing a corrected next step.
