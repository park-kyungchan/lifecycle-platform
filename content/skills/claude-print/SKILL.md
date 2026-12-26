---
name: claude-print
description: "One headless Claude Code run (\"claude -p\", \"claude로 리뷰\"): a fresh Opus 5.6 review of any other run's work, a counsel or a proposal with a fresh context, an attack on a design, or a lookup."
---

# claude-print

One prompt, one non-interactive Claude Code run, usually one file as the answer. [forms.md](../lead/references/forms.md) says when a one-off run is the right way, and what a counsel, a proposal, an attack and a review need in their prompt. This page holds only how to run it.

## Choose the model and the account

`scripts/claude-pick --task <review|lookup|check|design|author>` prints the model, effort and account home; policy and remaining quota admit or refuse them (`exhausted`, exit 3: wait). `--model`, `--effort`, `--floor` and `--account` override it. Every review is a fresh Opus 5.6 run of any other run's work, never ranked above it in `reviews.rank`; a counsel is no review, so a Claude session may take counsel from a fresh Claude run. `claude-pick` leaves out the API-key account, on hold (`act-rq-5803d722`); do not name it by hand.

`opus` and `sonnet` move to the newest model by themselves, and effort levels do not mean the same on the next (`anthropic/writing/blog/getting-the-most-out-of-opus-5-6.md:433`, below `/root/workspace/external/reference-docs/`). A request about security, cryptography, biology or LLM training can be answered by an older model or refused (`anthropic/writing/news/claude-opus-5-6-and-sonnet-5-6.md:399-441`); when refused, say so, let Helium check the facts, and continue only with what can be undone.

## Run it

`ap-adhoc-run` is the one way to start a headless Claude run—for a review (`--task review`), a counsel (`--task design --role counsel`), or a lookup (`--task lookup`)—because a bare `claude -p` start counts to no series. Run it in the background with `--prompt-file`, `--out`, `--runtime claude`, and `--read-dir <dir>` for each further directory the prompt names; the wrapper sets `FORCE_PROMPT_CACHING_5M=1` (set `0` when one run takes over five minutes), and `--restricted --strict-mcp-config --tools Read,Glob,Grep`. `AP_REQUEST_SKIP=1` is not optional: without it the prompt is recorded in the store as words of the user. The output file stays empty until the run ends. Put no credential, token, cookie or student name into the prompt.

A series of headless Claude runs ends at 20 (`series_limit`), unless `--lead-decision <key>` is given. A third review look at one act is refused (`look_limit`), unless `--lead-decision <key>` is given. A bounded piece of writing works in the task's own worktree with `--permission-mode acceptEdits`, `--allowedTools "Read,Edit,Write,Bash"`, a `timeout`, and a prompt naming the files it may change; any other run writes nothing to a repository or the store.
