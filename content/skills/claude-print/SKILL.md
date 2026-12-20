---
name: claude-print
description: One headless Claude Code run from Antigravity or Codex ("claude -p", "claude로 리뷰"): reserved for cross-family review by default (override for owner-directed tasks) via scripts/claude-pick with configurable weekly floor and api_key_accounts hold; runs read-only plan mode.
---

# claude-print

One non-interactive `claude -p` run (unit stages use `ap run`; routine work uses `agy`).

1. **Route**: `scripts/claude-pick --task <review|lookup|check|design|arch> [--effort <level>] [--floor <frac>] [--allow-non-review] [--account <label|home>]`. Default policy reserves Claude for `review`; non-review tasks need `--allow-non-review` **and** explicit owner direction in this task (policy: Claude review-only). Excludes `api_key_accounts` (hold `act-rq-5803d722`); stops (`exhausted`, exit 3) at/below floor (default `0.0`) or unreadable quota.
2. **Run** (background, stdin prompt, scratch dir):
   `CLAUDE_CONFIG_DIR=<home> timeout <s> claude -p --model <model> --effort <effort> --permission-mode plan --allowedTools "Read,Bash" < prompt.md > out.md 2> run.err`
   Stdout buffers until exit (0 bytes while running is normal). Never silently swap models after failure. No repo/store writes unless asked.
3. **Prompt & report**: English prompt with exact `path:line` ranges (never scan all repos; zero filler; deliverable cites `path:line`; neutral framing, refute/test NO; zero creds/tokens/cookies/student names); verify deciding claim against source/store/CI, report task/model/effort/account/duration/answer.
