---
name: agy-print
description: One headless Antigravity run from Claude Code ("agy로", "helium/neon에게 시켜", "agy -p"): routes helium (default) or neon and effort (low, medium or high) by task complexity via scripts/agy-pick, picks the account with quota left; run, wait, read, report.
---

# agy-print

One prompt, one non-interactive run. Unit stages use `ap run`.

1. **Route.** Run `scripts/agy-pick --tier <low|medium|high|hard> [--family helium|neon] [--account a|b]` (or `<slug> [--account a|b]` if the user names one).
   - `helium` (default): `low` extraction/lookup; `medium` research/bounded fixes; `high` or `hard` reasoning/review/debug.
   - `neon` (`--family neon`): independent cross-check or fallback at the same tiers.
   - No `xhigh` or retired hydrogen defaults. Never switch model silently after failure.
2. **Account.** `agy-pick` prints one JSON line (`model`, `effort`, `tier`, `family`, `account`, `home`, `weekly`, `five_hour`). `exhausted` (exit 3): stop and report resets. On a named `--account` `warning`, ask first.
3. **Run** from a scratch dir holding the prompt file, in background, awaited:
   `HOME=<home> AGY_CLI_DISABLE_AUTO_UPDATE=true timeout <s> agy -p "<prompt>" --model <model> --output-format stream-json --print-timeout <n>m > run.jsonl 2>&1`
   Add `--dangerously-skip-permissions` only when asked and bounded. Wrap in `bwrap` (`runtime-references/CLI-RUNTIMES.md` section 11) unless a tool needs its own lock (`edu-ops`). No commits, PRs, LMS writes, messages or store actions.
4. **Prompt** (English): goal, known facts, allowed/forbidden commands, output path, command bound; never print credentials, tokens, cookies or student names.
5. **Report.** Read the output file (else last `result` event of run.jsonl), verify the deciding claim with one read, and report model, effort, account, duration and answer.
