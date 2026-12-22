---
name: claude-print
description: One headless Claude Code run from Antigravity or Codex ("claude -p", "claude로 리뷰") for a cross-family review, a lookup, a design or a bounded authoring task, routed by scripts/claude-pick with a configurable weekly floor and the api_key_accounts hold.
---

# claude-print

One non-interactive `claude -p` run (unit stages use `ap run`; routine work uses `agy`).

1. **Route**: `scripts/claude-pick --task <review|lookup|check|design|author> [--model <name>] [--effort low|medium|high] [--floor <frac>] [--account <label|home>]`. The script's header lists the model names and routes; the default is the large model at medium effort, and `lookup` uses the small one at low effort. Authors and reviewers are those the policy file admits, so a model or account it does not list is refused; review only work of another model family than Claude. Excludes `api_key_accounts`, the interactive API-key accounts that are on hold (`act-rq-5803d722`); stops (`exhausted`, exit 3) at or below the floor (default `0.0`) or when the quota is unreadable.
2. **Run** (background, stdin prompt, scratch dir):
   `CLAUDE_CONFIG_DIR=<home> AP_REQUEST_STARTED_BY=claude-print timeout <s> claude -p --model <model> --effort <effort> --permission-mode plan --allowedTools "Read,Bash" < prompt.md > out.md 2> run.err`
   An authoring run is bounded: it runs in the task's own Git worktree with the same `timeout`, a `--max-turns` limit, `--permission-mode acceptEdits` in place of `plan` and `--allowedTools "Read,Edit,Write,Bash"`, and its prompt names the files it may change.
   Stdout buffers until exit (0 bytes while running is normal). Never silently swap models after failure. Apart from an authoring run, write nothing to a repository or the store unless asked.
3. **Prompt & report**: English prompt with exact `path:line` ranges (never scan all repos; zero filler; deliverable cites `path:line`; neutral framing, refute/test NO; zero creds/tokens/cookies/student names); verify deciding claim against source/store/CI, report task/model/effort/account/duration/answer.
