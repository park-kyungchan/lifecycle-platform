---
name: agy-print
description: "One headless Antigravity run (\"agy로\", \"helium에게 시켜\", \"agy -p\"): a lookup, an extraction, the checking of facts; never a review, never a front end, and no counsel; scripts/agy-pick chooses family, effort and account by policy and quota."
---

# agy-print

One prompt, one Antigravity run that is not interactive, one file as the answer. It is the usual way to have Helium read, extract and check facts in bulk. Counsel over a work comes from a fresh Opus (skill [claude-print](../claude-print/SKILL.md)), and nothing that a person sees or handles is designed, proposed, repaired or judged here (skill [front-end](../front-end/SKILL.md)). For interactive AGY Leads (not headless `agy-print`), see [agy-lead.md](../lead/references/agy-lead.md) (`act-rq-1573c8f8d965fdf110c89186ec2b1e3f`, until `2026-12-29T15:00Z`). [forms.md](../lead/references/forms.md) says what each form needs in its prompt, and which way to take for work that writes files or takes many steps. This page holds only how to run it.

## Choose the model and the account

`scripts/agy-pick --task <extract|bounded|debug>` prints one JSON line with the model, the effort and the account home. `extract`, `bounded` and `debug` go to helium; headless `agy-print` handles only lookups, extractions and fact checks — reviews go only to a fresh Opus 5.6 run, and no design proposal or counsel goes to headless Gemini (skill [lead](../lead/SKILL.md); interactive AGY Leads follow [agy-lead.md](../lead/references/agy-lead.md)). `--family helium|carbon`, `--effort`, `--floor` and `--account` override it. The policy file decides which models are admitted and how much quota must stay; the script refuses the rest and never takes a weaker model silently. With `exhausted` (exit 3) no account has room.

## Run it

`ap-adhoc-run --runtime agy --task <class> --trace-id <id> --prompt-file <file> --out <file>` picks, runs and keeps a record. `ap-adhoc-run --help` has the rest.

Three things lose an answer, all measured. A headless run ends without an answer when one read or command is refused: give every source with `--read-dir <directory>`, say in the prompt that it runs no command, and put the output of a command it needs into a file it may read. The default time is 300 seconds: give a review or a counsel `--timeout 1800`. A prompt over 120 KiB is refused: split it by files.

A bare `agy -p` leaves no record, so its tokens are lost to every measure; do not use it. A review or a design run is never started with an option that skips permission prompts. The run makes no commit, pull request, message, store action or write to the learning system. Put no credential, token, cookie or student name into the prompt.
