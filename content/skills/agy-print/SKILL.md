---
name: agy-print
description: "One headless Antigravity run (\"agy로\", \"helium/neon에게 시켜\", \"agy -p\"): a review of work by another model family, a proposal or a counsel by a Gemini model, an attack on a design, a lookup or an extraction; scripts/agy-pick chooses family, effort and account by policy and quota."
---

# agy-print

One prompt, one Antigravity run that is not interactive, one file as the answer. It is the usual way to have work that Claude wrote reviewed by another family. [DELEGATION.md](../../runtime-references/DELEGATION.md) says when a one-off run is the right way, and what each form needs in its prompt. For work that writes files or takes many steps, start a worker with the skill `herdr` instead. This page holds only how to run it.

## Choose the model and the account

`scripts/agy-pick --task <extract|bounded|debug|review|design>` prints one JSON line with the model, the effort and the account home. `extract`, `bounded` and `debug` go to helium, `review` and `design` to neon; take `design` for a counsel or a proposal. `--family helium|neon|carbon`, `--effort`, `--floor` and `--account` override it. The policy file decides which models are admitted and how much quota must stay; the script refuses the rest and never takes a weaker model silently. With `exhausted` (exit 3) no account has room.

## Run it

`ap-adhoc-run --runtime agy --task <class> --trace-id <id> --prompt-file <file> --out <file>` picks, runs and keeps a record. For a review add `--author-family <family>`. `ap-adhoc-run --help` has the rest.

By hand, in the background and from a scratch directory:

```bash
AP_REQUEST_SKIP=1 HOME=<home> AGY_CLI_DISABLE_AUTO_UPDATE=true timeout <seconds> \
  agy -p "<prompt>" --model <model> --output-format stream-json \
  --print-timeout <minutes>m > run.jsonl 2>&1
```

The answer is the last `result` event of `run.jsonl`. A review or a design run is never started with an option that skips permission prompts. For another run, add `--dangerously-skip-permissions` only when the user asked for it and the task is bounded. The run makes no commit, pull request, message, store action or write to the learning system. Put no credential, token, cookie or student name into the prompt.
