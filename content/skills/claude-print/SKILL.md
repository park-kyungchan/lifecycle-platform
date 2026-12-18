---
name: claude-print
description: One headless Claude Code run from Antigravity or Codex ("claude -p", "설계 맡겨", "claude로 리뷰"): routes task class (lookup, check, review, design, arch) separately from effort level via scripts/claude-pick, enforces weekly floor and api_key_accounts hold, runs read-only plan mode.
---

# claude-print

One prompt, one non-interactive `claude -p` run. Unit stages use `ap run`; routine work uses helium in AGY.

1. **Route.** Run `scripts/claude-pick --task <lookup|check|review|design|arch> [--effort <level>] [--account <label|home>]`.
   - Task class selects tier and effort separately: `lookup` (light tier, low), `check` (primary tier, medium), `review` and `design` (primary tier, high), `arch` (primary tier, top effort).
   - `review`, `design` and `arch` always use the primary tier. Excludes `api_key_accounts` (batch hold `act-rq-5803d722`). Stops (`exhausted`, exit 3) at or below `CLAUDE_PICK_MIN_WEEKLY` in `scripts/claude-pick` (auto or named `--account`).
2. **Run** from a scratch dir with prompt on stdin, in background:
   `CLAUDE_CONFIG_DIR=<home> timeout <s> claude -p --model <model> --effort <effort> --permission-mode plan --allowedTools "Read,Bash" < prompt.md > out.md 2> run.err`
   Stdout buffers until exit (0 bytes while running is normal). Never switch model silently after failure. No repo or store writes unless asked.
3. **Prompt** (English): goal, exact file paths and line ranges (never scan all repos), deliverable format with `path:line` citations, zero filler; never print credentials, tokens, cookies or student names.
4. **Report.** Read the output file, verify the deciding claim against source, store or CI, then report task, model, effort, account, duration and answer.
