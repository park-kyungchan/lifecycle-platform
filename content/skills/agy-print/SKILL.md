---
name: agy-print
description: One headless Antigravity run from Claude Code ("agy로", "neon/hydrogen에게 시켜", "agy -p"): the caller picks the model by task complexity, scripts/agy-pick picks the account with quota left unless the user names one; run, wait, read, report.
---

# agy-print

One prompt, one non-interactive run. Unit stages use `ap run`.

1. **Model.** You, the caller, choose by the task among slugs both `agy models` lists and the policy's `models.allowed` holds: hydrogen (low/medium) for extraction, transcription, one lookup; neon medium for read-only research with evidence; neon high (xhigh rarely) for hard reasoning, review, design. A model the user names wins. Say the choice in one line; never switch it silently after a failure.
2. **Account.** `scripts/agy-pick <model> [--account a|b]` answers one JSON line: `home` of the account whose weekly and 5-hour windows of the model's group both have quota, larger weekly share first (a = `/root/.agy-accounts/a`, b = `/root/.agy-accounts/b`). A user-named account is passed with `--account`; on its `warning` tell the user first. `exhausted` (exit 3): run nothing, report the reset times.
3. **Run** from a task scratch dir holding the prompt file, in the background, awaited in the same script: `HOME=<home> AGY_CLI_DISABLE_AUTO_UPDATE=true timeout <s> agy -p "<prompt>" --model <slug> --output-format stream-json --print-timeout <n>m > run.jsonl 2>&1`. Add `--dangerously-skip-permissions` only for a task the user asked for and a prompt that bounds it. Wrap in `bwrap` (`runtime-references/CLI-RUNTIMES.md` section 11) unless a host tool needs its own lock or state (`edu-ops` fails inside it). agy makes no commit, PR, LMS write, message or store action.
4. **Prompt** (English): goal; facts already known; allowed and forbidden commands; an output report file in the scratch dir (per finding: command, key fields, one-line conclusion; then what was not reached); a bound on commands; never print credentials, tokens, cookies or student names.
5. **Report.** Read the report (else the last `result` event of run.jsonl), verify the claim a decision rests on with one read of your own, then tell the user model, account, duration and answer.
