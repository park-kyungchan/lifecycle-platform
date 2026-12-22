---
name: agy-print
description: One headless Antigravity run from Claude Code ("agy로", "helium/neon에게 시켜", "agy -p"): routes task class (extract, bounded, debug, review, design) to helium, neon or carbon and effort level separately via scripts/agy-pick, enforces configurable weekly floor, picks account; run, wait, read, report.
---

# agy-print

One prompt, one non-interactive run (unit stages use `ap run`).

1. **Route**: `scripts/agy-pick --task <extract|bounded|debug|review|design> [--family helium|neon|carbon] [--effort <level>] [--floor <frac>] [--account a|b]`. Primary route for Corpus SSoT deep designs (`neon`/`carbon`). Task routes defined in `scripts/agy-pick` (`extract`/`bounded`/`debug` -> `helium` low/med/high; `review`/`design` -> `neon` high). Override `--family`/`--effort` explicitly; `models.allowed` gates final slug (never silently downgrade); retired models refuse (`model_retired`, exit 2).
2. **Quota**: prints one JSON line; stops (`exhausted`, exit 3) at/below `--floor` / `AGY_PICK_MIN_WEEKLY` (default `0.0`) or unreadable quota.
3. **Run** (background, awaited, scratch dir):
   `HOME=<home> AGY_CLI_DISABLE_AUTO_UPDATE=true AP_REQUEST_STARTED_BY=agy-print timeout <s> agy -p "<prompt>" --model <model> --output-format stream-json --print-timeout <n>m > run.jsonl 2>&1`
   Add `--dangerously-skip-permissions` only when asked and bounded. Wrap in `bwrap` (`runtime-references/CLI-RUNTIMES.md` section 11) unless tool owns a lock (`edu-ops`). No commits, PRs, LMS writes, messages, or store actions.
4. **Prompt & report**: English prompt (goal, known facts, allowed/forbidden commands, output path, command bound; neutral framing, refute/test NO; zero creds/tokens/cookies/student names); read output (else last `result` event of `run.jsonl`), verify deciding claim once, report task/model/effort/account/duration/answer.
