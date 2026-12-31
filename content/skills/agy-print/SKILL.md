---
name: agy-print
description: "One headless Antigravity run (\"agy로\", \"helium에게 시켜\", \"agy -p\"), or a swarm that reads or drafts: a lookup, an extraction, the checking of facts; never a review, a counsel, a design or a front end."
---

# agy-print

One prompt, one Antigravity run that is not interactive, one file as the answer: the usual way to have Helium read, extract and check facts in bulk. Work that writes files into a repository goes by [orders.md](../lead/references/orders.md), a finished plan by [plan.md](../lead/references/plan.md).

## Choose the model and the account

`scripts/agy-pick --task <extract|bounded|debug>` prints one JSON line with the model, the effort and the account home. `extract`, `bounded` and `debug` default to helium; `--family neon` selects neon, which otherwise only leads a swarm. `--family helium|neon|carbon`, `--effort`, `--floor` and `--account` override it. The policy file decides which models are admitted and how much quota must stay; the script refuses the rest and never takes a weaker model silently. With `exhausted` (exit 3) no account has room.

## Run it

`ap-adhoc-run --runtime agy --task <class> --trace-id <id> --prompt-file <file> --out <file>` picks, runs and keeps a record. `ap-adhoc-run --help` has the rest.

Three things lose an answer, all measured. A headless run ends without an answer when one read or command is refused: give every source with `--read-dir <directory>`, say in the prompt that it runs no command, and put the output of a command it needs into a file it may read. The default time is 300 seconds; pass a larger `--timeout` for long fact-checks or extractions. A prompt over 120 KiB is refused: split it by files.

A bare `agy -p` leaves no record, so its tokens are lost to every measure; do not use it. A review or a design run is never started with an option that skips permission prompts. The run makes no commit, pull request, message, store action or write to the learning system. Put no credential, token, cookie or student name into the prompt.

**What any Gemini worker may see**, a single run, a swarm or the maker of a plan: no credential, no pupil's data, and never a worktree, a clone or an old branch of a repository that holds or ever held such data. Of such a repository it gets only the files the work needs, exported without history into a new repository. The one exception is a batch job with `--academy` ([CLOUD-CREDITS.md](../../runtime-references/CLOUD-CREDITS.md)), by the user's word.

## Many pieces at once: a swarm

Use a swarm when reading or drafting spans many sources, splits into independent pieces, and a sample can judge it. For one bounded question, a single run is cheaper.

Fill [swarm-brief.md](assets/swarm-brief.md) as `swarm.brief.md` in a new directory and copy only safe sources into `src/`. Start it with `herdr tab create --cwd <dir> --label <name> --no-focus`, then run:
`herdr pane run <pane> "AP_REQUEST_SKIP=1 ag-a --sandbox --model gemini-4-neon-high -i '/swarm Read swarm.brief.md in this directory and do exactly that. every worker you add runs on model gemini-helium-high; only you and one worker named verifier stay on Neon; no narrator'"`
`AP_REQUEST_SKIP=1` is not optional: without it all that you type into that pane is stored as words of the user, verified. Send Enter for the trust prompt of the directory you made.

Take the draft only when `refuted` in `draft/verdict.json` is `0` and `sha256sum` of the draft equals `sha256` in that verdict. Then try it once on the real thing yourself.
