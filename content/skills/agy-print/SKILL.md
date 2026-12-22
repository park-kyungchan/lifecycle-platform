---
name: agy-print
description: "One headless Antigravity run (\"agy로\", \"helium/neon에게 시켜\", \"agy -p\"): extraction, a bounded task, debugging, a review or a design by a Gemini model; scripts/agy-pick chooses family, effort and account by policy and quota."
---

# agy-print

One prompt, one Antigravity run that is not interactive. It is the usual way to get a review by another family for work that Claude wrote, and the first choice for a deep design from the design sources.

## Choose the model and the account

`scripts/agy-pick --task <extract|bounded|debug|review|design>` prints one JSON line with the model, the effort and the account home. `extract`, `bounded` and `debug` go to helium, `review` and `design` to neon. `--family helium|neon|carbon`, `--effort`, `--floor` and `--account` override it. The policy file decides which models are admitted and how much quota must stay; the script refuses the rest and never takes a weaker model silently. With `exhausted` (exit 3) no account has room.

## Run it

`ap-adhoc-run --runtime agy --task <class> --trace-id <id> --prompt-file <file> --out <file>` picks, runs and keeps a record. For a review add `--author-family <family>`. `ap-adhoc-run --help` has the rest.

By hand, in the background and from a scratch directory:

```bash
AP_REQUEST_SKIP=1 HOME=<home> AGY_CLI_DISABLE_AUTO_UPDATE=true timeout <seconds> \
  agy -p "<prompt>" --model <model> --output-format stream-json \
  --print-timeout <minutes>m > run.jsonl 2>&1
```

A review or a design run is never started with an option that skips permission prompts. For another run, add `--dangerously-skip-permissions` only when the user asked for it and the task is bounded. The run makes no commit, pull request, message, store action or write to the learning system.

## The prompt and the answer

Write the prompt in English. Give the goal, the facts that are known, the commands that are allowed and forbidden, where the answer goes, and its form. Ask neutral questions, let the answer be "no", and do not say which result you expect. Put no credential, token, cookie or student name into it.

Read the answer (the last `result` event of `run.jsonl` when it was not written to a file), check the claim that decides the matter yourself, and say which model, effort and account ran, for how long, and what it answered.
