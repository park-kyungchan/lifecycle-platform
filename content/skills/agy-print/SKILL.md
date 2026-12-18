---
name: agy-print
description: One headless Antigravity run from Claude Code ("agy로", "helium/neon에게 시켜", "agy -p"): routes task class (extract, bounded, debug, review, design) to helium, neon or carbon and effort level separately via scripts/agy-pick, enforces configurable weekly floor, picks account; run, wait, read, report.
---

# agy-print

One prompt, one non-interactive run. Unit stages use `ap run`.

1. **Route.** Run `scripts/agy-pick --task <extract|bounded|debug|review|design> [--family helium|neon|carbon] [--effort <level>] [--floor <frac>] [--account a|b]` (or `<slug> [--floor <frac>] [--account a|b]`).
   - Primary route on AI Ultra for Corpus SSoT deep designs and plans (`neon`/`carbon`).
   - Task class selects family and effort separately: `extract` (`helium`, low), `bounded` (`helium`, medium), `debug` (`helium`, high), `review` and `design` (`neon`, high).
   - Override `--family` or `--effort` explicitly; `models.allowed` gates the final slug (never silently downgrade). Retired model families are refused (`model_retired`, exit 2).
2. **Account.** `agy-pick` prints one JSON line (`model`, `effort`, `task`, `family`, `account`, `home`, `weekly`, `five_hour`, `min_weekly`). Stops (`exhausted`, exit 3) at or below `--floor` / `AGY_PICK_MIN_WEEKLY` (default `0.0`, pool exhaustion only) or when quota is unreadable (auto or named `--account`).
3. **Run** from a scratch dir holding the prompt file, in background, awaited:
   `HOME=<home> AGY_CLI_DISABLE_AUTO_UPDATE=true timeout <s> agy -p "<prompt>" --model <model> --output-format stream-json --print-timeout <n>m > run.jsonl 2>&1`
   Add `--dangerously-skip-permissions` only when asked and bounded. Wrap in `bwrap` (`runtime-references/CLI-RUNTIMES.md` section 11) unless a tool needs its own lock (`edu-ops`). No commits, PRs, LMS writes, messages or store actions.
4. **Prompt** (English): goal, known facts, allowed/forbidden commands, output path, command bound; never print credentials, tokens, cookies or student names.
5. **Report.** Read the output file (else last `result` event of run.jsonl), verify the deciding claim with one read, and report task, model, effort, account, duration and answer.
