---
name: claude-print
description: One headless Claude Code run from Antigravity or Codex ("claude -p", "claude로 리뷰"): reserved for cross-family review by default (override for owner-directed tasks) via scripts/claude-pick with configurable weekly floor and api_key_accounts hold; runs read-only plan mode.
---

# claude-print

One prompt, one non-interactive `claude -p` run. Unit stages use `ap run`; routine work uses helium in AGY.

1. **Route.** Run `scripts/claude-pick --task <review|lookup|check|design|arch> [--effort <level>] [--floor <frac>] [--allow-non-review] [--account <label|home>]`.
   - Default policy reserves Claude for `review`; use `agy-print` (`neon`/`carbon`) for Corpus SSoT deep designs and plans. Non-review tasks require `--allow-non-review` at the owner's direction.
   - Task class selects tier and effort separately: `lookup` (light tier, low), `check` (primary tier, medium), `review` and `design` (primary tier, high), `arch` (primary tier, top effort).
   - `review`, `design` and `arch` always use the primary tier. Excludes `api_key_accounts` (batch hold `act-rq-5803d722`). Stops (`exhausted`, exit 3) at or below `--floor` / `CLAUDE_PICK_MIN_WEEKLY` (default `0.0`, pool exhaustion only) or when quota is unreadable (auto or named `--account`).
2. **Run** from a scratch dir with prompt on stdin, in background:
   `CLAUDE_CONFIG_DIR=<home> timeout <s> claude -p --model <model> --effort <effort> --permission-mode plan --allowedTools "Read,Bash" < prompt.md > out.md 2> run.err`
   Stdout buffers until exit (0 bytes while running is normal). Never switch model silently after failure. No repo or store writes unless asked.
3. **Prompt** (English): goal, exact file paths and line ranges (never scan all repos), deliverable format with `path:line` citations, zero filler; never print credentials, tokens, cookies or student names.
4. **Report.** Read the output file, verify the deciding claim against source, store or CI, then report task, model, effort, account, duration and answer.
