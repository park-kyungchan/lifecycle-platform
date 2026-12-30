---
name: agy-print
description: "One headless Antigravity run (\"agy로\", \"helium에게 시켜\", \"agy -p\"): a lookup, an extraction, the checking of facts; never a review, never a front end, and no counsel; scripts/agy-pick chooses family, effort and account by policy and quota."
---

# agy-print

One prompt, one Antigravity run that is not interactive, one file as the answer. It is the usual way to have Helium read, extract and check facts in bulk. Counsel over a work comes from a fresh Opus (skill [claude-print](../claude-print/SKILL.md)), and nothing that a person sees or handles is designed, proposed, repaired or judged here (skill [front-end](../front-end/SKILL.md)). [forms.md](../lead/references/forms.md) says what each form needs in its prompt, and which way to take for work that writes files or takes many steps. This page holds only how to run it.

## Choose the model and the account

`scripts/agy-pick --task <extract|bounded|debug>` prints one JSON line with the model, the effort and the account home. `extract`, `bounded` and `debug` default to helium; `--family neon` selects neon, which otherwise only leads a swarm. Reviews go only to a fresh Opus 5.6 run, and no design, proposal or counsel goes to Gemini (skill [lead](../lead/SKILL.md)). `--family helium|neon|carbon`, `--effort`, `--floor` and `--account` override it. The policy file decides which models are admitted and how much quota must stay; the script refuses the rest and never takes a weaker model silently. With `exhausted` (exit 3) no account has room.

## Run it

`ap-adhoc-run --runtime agy --task <class> --trace-id <id> --prompt-file <file> --out <file>` picks, runs and keeps a record. `ap-adhoc-run --help` has the rest.

Three things lose an answer, all measured. A headless run ends without an answer when one read or command is refused: give every source with `--read-dir <directory>`, say in the prompt that it runs no command, and put the output of a command it needs into a file it may read. The default time is 300 seconds; pass a larger `--timeout` for long fact-checks or extractions. A prompt over 120 KiB is refused: split it by files.

A bare `agy -p` leaves no record, so its tokens are lost to every measure; do not use it. A review or a design run is never started with an option that skips permission prompts. The run makes no commit, pull request, message, store action or write to the learning system. Put no credential, token, cookie or student name into the prompt.

## Many pieces at once: a swarm

Use a swarm when work spans many sources or files, splits into independent pieces, and a sample can judge it. For one bounded change, a single run is cheaper.

A swarm also carries out a finished plan of Opus (skill [lead](../lead/SKILL.md), Orders). Its directory is then a clean worktree that no other worker uses, on this server, and the plan stands there as `swarm.brief.md`. The limit of the sources holds for the whole worktree: no credential, no pupil's data, and never a worktree or clone of a repository that holds or ever held such data. Of such a repository it gets only the files the plan needs, exported without history into a new repository. Each worker owns the files of its pieces, and those files take the place of `draft/`. The verifier runs the test of each piece and writes command, exit code and the hash of `git diff` into `verdict.json`, where `refuted` counts the pieces whose test fails. The swarm changes neither the plan nor a test, stops at the signs the plan names, and commits nothing; you compare the hash, run the tests once more and commit.

Fill [swarm-brief.md](assets/swarm-brief.md) as `swarm.brief.md` in a new directory and copy only safe sources into `src/`. A pupil's data, a clone or an old branch of a repository that ever held such data never goes into `src/`.

Start it with `herdr tab create --cwd <dir> --label <name> --no-focus`, then run:
`herdr pane run <pane> "ag-a --sandbox --model gemini-4-neon-high -i '/swarm Read swarm.brief.md in this directory and do exactly that. every worker you add runs on model gemini-helium-high; only you and one worker named verifier stay on Neon; no narrator'"`
Send Enter for the trust prompt of the directory you made.

Take the draft only when `refuted` in `draft/verdict.json` is `0` and `sha256sum` of the draft equals `sha256` in that verdict. Then try it once on the real thing yourself.
