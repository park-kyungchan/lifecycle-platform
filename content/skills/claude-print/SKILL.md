---
name: claude-print
description: "One headless Claude Code run (\"claude -p\", \"claude로 리뷰\"): a fresh Opus 5.6 review of any other run's work, a counsel or a proposal with a fresh context, an attack on a design, or a lookup."
---

# claude-print

One prompt, one Claude Code run that is not interactive, usually one file as the answer. [forms.md](../lead/references/forms.md) says when a one-off run is the right way, and what a counsel, a proposal, an attack and a review need in their prompt. This page holds only how to run it.

## Choose the model and the account

`scripts/claude-pick --task <review|lookup|check|design|author>` prints one JSON line with the model, the effort and the account home. The task sets the model and the effort; the policy file and the quota that is left admit them or refuse. `--model`, `--effort`, `--floor` and `--account` override it. It refuses what the policy does not admit, and stops with `exhausted` (exit 3) when no account has room; say so and wait. Every review is a fresh Opus 5.6 run of any other run's work, never an author ranked above it in `reviews.rank`; a counsel is no review, so a Claude session may take the counsel of a fresh Claude run. `claude-pick` leaves out the API-key account, which is on hold (`act-rq-5803d722`); do not name it by hand.

The names `opus` and `sonnet` move to the newest model by themselves, and a level of effort does not mean the same on the next one (`anthropic/writing/blog/getting-the-most-out-of-opus-5-6.md:433`, below `/root/workspace/external/reference-docs/`): compare again before you rely on a level. Start counsel, proposals and attacks on Opus 5.6 at `medium` effort, use `low` where the result is quickly checked, and raise to `high` only where a mistake cannot be undone. A request about security, cryptography, biology or the training of language models can be answered by an older model or refused (`anthropic/writing/news/claude-opus-5-6-and-sonnet-5-6.md:399-441`); when a review or an attack on a design is refused, say so, let Helium check the facts, and go on only with what can be undone.

## Run it

For counsel, a proposal or an attack, hand Opus 5.6 the whole problem, the goal, how it is scored, what must stay the same, the real limits and the autonomy paragraph in [forms.md](../lead/references/forms.md), with no prescribed steps, no fixed number of points and no word limit (`anthropic/writing/blog/getting-the-most-out-of-opus-5-6.md:63-65, 87-117, 417-423`).

Run `ap-adhoc-run --runtime claude` in the background from a scratch directory for every run that only reads: a review (`--task review`), a counsel (`--task design --role counsel`), or a lookup (`--task lookup`), with `--trace-id`, `--prompt-file`, `--out`, `--session`, and `--read-dir <dir>` for each directory that the prompt names. It sets the switches itself (reading tools only, no MCP servers, the prompt kept out of the store's words of the user), keeps a record with tokens and cost, and counts the run to its series; a bare `claude -p` does none of that. The output file stays empty until the run ends, so an empty file is no sign of failure. Put no credential, token, cookie or student name into the prompt.

The 21st run of a series (`series_limit`) and the third completed review of one act (`look_limit`) are refused, where an act is the trace id without its trailing commit and a series also drops the round and part. `--lead-decision <key>` opens both.

When a counsel, proposal or attack needs read-only shell inspection of Git, the store or pull requests without changing anything, run it in safe mode with an explicit read-only tool allowlist (`AP_REQUEST_SKIP=1` is not optional, since without it the hook records the prompt in the store as words of the user):

```bash
AP_REQUEST_SKIP=1 CLAUDE_CONFIG_DIR=<home> timeout 1800 claude -p --safe-mode --model opus --effort medium --output-format json --add-dir <dirs> --tools Read,Grep,Glob,Bash --allowedTools "Read,Grep,Glob,Bash(git show:*),Bash(git log:*),Bash(git diff:*),Bash(git grep:*),Bash(ap status:*),Bash(gh pr view:*),Bash(gh pr diff:*)" < prompt.md > answer.json
```

A bounded piece of writing works in the task's own worktree, with `--permission-mode acceptEdits`, `--allowedTools "Read,Edit,Write,Bash"`, a `timeout`, and a prompt that names the files it may change. Any other run writes nothing to a repository or the store. Because `ap-adhoc-run` cannot write to a worktree, this is the one start by hand, where `AP_REQUEST_SKIP=1` is not optional, since without it the hook records the prompt in the store as words of the user.

```bash
AP_REQUEST_SKIP=1 CLAUDE_CONFIG_DIR=<home> timeout <seconds> claude -p --model <model> --effort <effort> --permission-mode acceptEdits --allowedTools "Read,Edit,Write,Bash" < prompt.md > report.md 2> run.err
```

Home, model and effort are what `claude-pick` prints; `FORCE_PROMPT_CACHING_5M=1` writes the prompt cache for five minutes instead of one hour, so leave it out when a single command runs longer than five minutes.
