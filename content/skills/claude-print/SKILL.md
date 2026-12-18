---
name: claude-print
description: One headless Claude Code run from Antigravity or Codex ("claude -p", "설계 맡겨", "claude로 리뷰"): routes model and effort by task complexity via scripts/claude-pick, checks weekly and 5h quota (honors api_key_accounts hold), runs read-only plan mode by default.
---

# claude-print

One prompt, one non-interactive `claude -p` run. Unit stages use `ap run`; routine work uses helium in AGY.

1. **Route.** Run `scripts/claude-pick <low|medium|high|hard|design> [--account <label|home>]`.
   - `low`: light tier for trivial read-only checks.
   - `medium`: primary tier at medium effort for targeted review or bounded analysis.
   - `high`, `hard` or `design`: primary tier at high effort for hard architecture, redesign, specs or guarded review.
   - Excludes `api_key_accounts` (batch hold `act-rq-5803d722`). Stops (`exhausted`, exit 3) at or below the weekly floor set by `CLAUDE_PICK_MIN_WEEKLY` in `scripts/claude-pick`.
2. **Run** from a scratch dir with prompt on stdin, in background:
   `CLAUDE_CONFIG_DIR=<home> timeout <s> claude -p --model <model> --effort <effort> --permission-mode plan --allowedTools "Read,Bash" < prompt.md > out.md 2> run.err`
   Stdout buffers until exit (0 bytes while running is normal). Never switch model silently after failure. No repo or store writes unless asked.
3. **Prompt** (English): goal, exact file paths/line ranges (never scan all repos), deliverable format with `path:line` citations, zero filler; never print credentials, tokens, cookies or student names.
4. **Report.** Read the output file, verify the deciding claim against source, store or CI, then report model, effort, account, duration and answer.
