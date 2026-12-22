---
name: claude-print
description: "One headless Claude Code run (\"claude -p\", \"claude로 리뷰\"): a review of work by another model family, a lookup, a design, a bounded authoring task, or a fresh counsel that judges a decision of the Lead before it reads the Lead's design."
---

# claude-print

One prompt, one Claude Code run that is not interactive. Use it from another CLI for a review, a lookup, a design or a bounded piece of writing, and from Claude Code for a counsel with a fresh context.

## Choose the model and the account

`scripts/claude-pick --task <review|lookup|check|design|author>` prints one JSON line with the model, the effort and the account home, chosen by the policy file and the quota that is left. `--model`, `--effort`, `--floor` and `--account` override it. It refuses what the policy does not admit, and stops with `exhausted` (exit 3) when no account has room; choose another admitted reviewer then, and say so. Claude reviews only work that another model family wrote. `claude-pick` leaves out the API-key account, which is on hold (`act-rq-5803d722`); do not name it by hand.

## Run it

Run it in the background from a scratch directory, with the prompt in a file:

```bash
AP_REQUEST_SKIP=1 CLAUDE_CONFIG_DIR=<home> timeout <seconds> claude -p \
  --model <model> --effort <effort> --permission-mode plan \
  --allowedTools "Read,Bash" --no-session-persistence \
  < prompt.md > report.md 2> run.err
```

`AP_REQUEST_SKIP=1` is not optional: without it the hook records your prompt in the store as words of the user, and a later session could take it for an order. `--permission-mode plan` keeps the run from writing. The output file stays empty until the run ends, so an empty file is no sign of failure.

A run that writes works in the task's own worktree, with `--permission-mode acceptEdits`, `--allowedTools "Read,Edit,Write,Bash"`, a `timeout`, and a prompt that names the files it may change. Any other run writes nothing to a repository or the store.

`ap-adhoc-run --runtime claude` does the read-only run in one call and keeps a record of it.

## The prompt

Write it in English. Give the goal, the exact sources (`path:line` where you know them), what the run may not do, and the form and length of the answer. Ask neutral questions, let the answer be "no", and do not say which result you expect. Put no credential, token, cookie or student name into it.

## A counsel

The skill `lead` says when a decision needs one. The counsel is worth its cost only while it is independent, so its prompt holds:

- the user's own words, by the keys of the requests and with the read-only command that prints them, not your summary of them;
- the raw sources: audits, code, live commands and the design sources;
- neutral questions, and for each the recommendation, the strongest argument against it, what would change the answer, and whether it can be undone;
- your own design last, to be read only after the counsel has written its answers, or not named at all;
- the request to say what was not verified.

Take the large model at high effort and allow 45 minutes (`timeout 2700`).

## Afterwards

Read the whole report and check the claim that decides the matter yourself, against the source, the store or the hosted check. Say which model, effort and account ran, for how long, and what it answered. After a failure, do not change the model silently.
