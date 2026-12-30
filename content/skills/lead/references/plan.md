# A plan that leaves your hands

You (Opus 5.6) make the plan; [plan](../scripts/plan) gives it to the hands and takes back only what a second machine finds green. Nobody watches it.

`plan check <plan.json>`, then `plan out <plan.json>` in the background, then `plan back <plan.json>`. Exit 0: finished. 1: something is yours now, the ledger says what. 2: refused, nothing was done. 75: not finished, call the same again. Every call may be cut off and made again. One `out` or `back` works on a plan at a time, and meanwhile nobody changes the plan. Why a hand failed stands in `errors.txt` and `record.json` of its lease. The refusals and their sentences, the ledger's events and the files of a lease stand in `scripts/plan_parts/words.py`.

## plan.json

It lies outside the repository, in your task directory; its state lies beside it in `<plan.json>.d/`.

```json
{"outcome": "a lost phone loses no list",
 "repo": "/w/wt/lists",
 "base": "0123456789abcdef0123456789abcdef01234567",
 "rows": ["ride"],
 "promises": ["web/app/store.d.ts"],
 "tests": ["web/test/**"],
 "untouched": ["web/app/faces/**", "table.json"],
 "pieces": [{"id": "store", "files": ["web/app/store/**"], "after": [], "needs": ["gemini"],
             "make": "Write the store that store.d.ts promises. Read web/test/store.mjs first.",
             "test": ["node", "--test", "web/test/store.mjs"],
             "red": ["not ok 1 - the same act twice leaves one row"],
             "green": ["ok 1 - the same act twice leaves one row"]}],
 "sealed": {"dir": "/w/sealed", "sha256": "<64 hex>", "test": ["node", "--test", "web/test/sealed.mjs"],
            "red": ["not ok 1 - a second phone"], "green": ["ok 1 - a second phone"]},
 "read_by": "/w/reading.md",
 "stop": ["a test wants what the promise does not hold", "a file outside my piece is needed"],
 "minutes": 60,
 "back": "git revert"}
```

Every field is there, no other. **outcome**: one sentence, what a person has from it. **repo**: a clone or worktree on this server. **base**: the full commit that holds promises, stubs and tests. **rows**: the rows of table.json it touches, or none. **promises**: files that hold what the pieces promise each other. **tests**: every file that judges, helpers too. **untouched**: what nobody may change; name here also what you made yourself for the same landing (a screen, a finished piece), for the receipt covers it. Patterns are an exact path, or `dir/**`.
**pieces**: *id* (small letters, digits, `-`); *files* it alone owns; *after*, the pieces whose result it needs; *needs*, what a hand must be able to do; *make*, what to do, for one who cannot ask; *test*, the command, from the root of the repository; *red*, whole lines it prints now; *green*, whole lines that prove later that it ran and passed. Name one line for each case, because a test that did not run also ends without a fault; keep warnings out of the output, for one of them can break such a line in two.
**sealed**: tests the maker never sees, in a directory laid out like the repository, with their hash (`cd <dir> && find . -type f -printf '%P\n' | LC_ALL=C sort | xargs -d '\n' sha256sum | sha256sum`). They are laid over the whole when every piece is back. **read_by**: the record of the fresh Opus, which holds the lines `Reader: opus`, `Verdict: ripe` and `Plan: <digest>`; `plan check` prints the digest. **stop**: the signs on which the maker hands back. **minutes**: a hand's time for a piece, above 0; then the piece goes to the next. **back**: how the landed result is undone.

## hands.json

[hands.json](../assets/hands.json) has one line for each hand; a further machine is one more line. **name**. **machine**: what a tester must not share with the maker. **can**: gemini, tests, database, browser, windows, load, or another word that a piece needs. **never**: repositories, as owner/name, for which it makes nothing. It may test them: no model runs in a test. **at_once**: how many pieces at once; 0 makes nothing. **test**: the command that gets `<directory> --timeout <test_seconds> -- <command>` (the directory is always a clean copy of its own with everything committed, since `ap check` sends no ignored file), streams its output and ends with its exit, or 75 when no machine took it. **test_seconds**: at least 1,050 for the cloud machine, which has to wake. **until**: seconds since 1970 when the machine ends, or null. **won_an_hour**: its price. Only for a hand that makes: **make**, the command that gets a request as `ap run` takes it on standard input and leaves the change in `cwd`; **request**, the members that are always the same; **one** and **many**, the members for one piece and for several; **slack_seconds**, added to the piece's time for waiting, sending and fetching.

## check

1. The form. All its faults are told at once, and no test runs while there is one. Several pieces, files or tests of one fault are several faults; *where* is `pieces.<id>.<field>` or the field.
2. `owns_test`, `owns_promise`, `owns_untouched`, `file_owned_twice`: patterns that overlap. `owns_face`, `owns_door`: an owned path, or a file of base below an owned `dir/**`, is a face, or is the *file* of a line of *doors* in table.json at base. `test_not_held`: no word of the command, of a piece or of the sealed, is owned by *tests* (for the sealed: is a file of their directory).
3. `pupils_data`: the repository is one of `PUPILS`, or in *never* of **any** hand that can gemini, and a piece needs gemini or needs only what such a hand can, *needs* `[]` too. Name there what only another hand can.
4. Then every test, the sealed ones too, runs once on a clean copy of base, by the first hand that can tests: red passes; green or silent is `test_not_red`, elsewhere is `red_elsewhere`, not_run is `test_not_run`.
5. Without a fault it writes `checked`, prints `ready <digest>` and ends 0.

## out

1. Refuses `not_checked` unless the last `checked` has today's digest, and `already_out` while another one lives (`common.hold`).
2. A piece is ready when all of *after* are taken and it is neither taken, nor Opus', nor out. Ready pieces are spread evenly over the hands that make, can what they need, do not name this repository in *never* and have room; a hand that can gemini gets nothing of a repository of `PUPILS`, whatever its line says. One piece for a hand is one run with *one*; several are one run with *many*, a swarm. First goes a hand that has not lost this piece yet; one that lost it twice in this call (failed or vanished) gets it no more.
3. A lease is `L<n>`, the first number without a directory. It holds a clean copy of base with the files of the taken pieces laid in and committed; the order; the request (*request*, *one* or *many*, `cwd`, `prompt`, `out`, `timeout_seconds`, a whole number, rounded up; `limits.scratch`, a path beside the copy where nothing is). Every path in it is absolute and without links, also when *plan.json* was named by a relative path, and the order never holds the name of the answer's file: `ap run` refuses both. `given` is written, then the hand is started, in a session of its own, so that it outlives `plan out`.
4. It ends when its exit file is there (0 is answered, else failed) or at *until* (vanished), which is the time it was given, the piece's *minutes* and *slack_seconds*: then the piece goes to the next hand. What a vanished hand still brings is judged like any other as long as the piece is not taken: the first that passes wins.
5. An answered lease is judged by `back.take`; a red piece goes out once more, with the ledger's code and detail in its order. When `take` says False, no machine could test: the lease waits for the next call, is judged no more in this one, and its unjudged pieces do not go out again.
6. A shortage is a line and not a wait: `3 ready, 1 hands, missing: 2 with gemini` (pieces ready, pieces that found room, and what the others need: each kind once, its words in the order of the alphabet and joined by `+`, the kinds in that order too), printed when it changes. When nothing is out and nothing can go out: exit 0 if all are taken, 1 if a piece is Opus', else 75.

**The order** holds these lines, each by itself: `FRONT END: none` (for several pieces `/swarm FRONT END: none`), which comes first; `Outcome: ...`; for each piece `Piece: <id>`, `Files: <patterns, joined by a comma and a blank>`, `Make: ...`, `Test: <the command>`, and after a red `Red before: <code>: <detail>`; `Never touch: <tests, promises, untouched>`; `Stop: <sign>` for each sign, and that a maker who stops answers with the line `STOP <id>: <sign>`. A swarm is also told: one worker for each piece on the model of *one*, one verifier who runs the tests, no narrator. That there are sealed tests is never said.

## back

`take` judges one answered lease. A line `STOP <id>: ...` in the answer (a missing answer holds none): the piece is Opus' (`stop`). Then the files of the copy are walked and compared with a clean one that holds the pieces of *stands_on*: something changed among tests, promises or untouched is `touched_test`, outside the pieces of the lease or a link `foreign_file`, a face `touched_face`; each of these is red for every piece of the lease, because nobody can say whose hand it was. Then each piece alone, in the order of the plan: base, the pieces taken by now and its own files, never those of a neighbour in the same lease, tested by the first hand that can tests on another machine than the maker's. Green: its files go to `taken/<id>/`, then `taken` is written. Red or elsewhere is `test_red`, silent `test_silent`. The second red is also `yours` with `red_twice`; two `red` lines alone, after a crash between them and `yours`, mean the same everywhere.

`plan back` refuses `not_checked` and `already_out` as out does, and `sealed_changed` as check does. It judges answered leases that nobody has judged, and refuses `not_all_back` while a piece is not taken (75 when only a machine was missing). Then the whole: base and all taken files; every piece's test and the sealed ones, laid over, each by a hand on a machine that made none of it (if there is none, by the first that can tests). All green: `back.patch` (`git diff --binary` against base, without the sealed), the receipt, the event `back`, exit 0. Red: it says which on standard error, writes no receipt and ends 1: the seam between the pieces is Opus' work: mend it in `taken/<id>/` and call `back` again. No machine: 75.

**The receipt** `<AP_PLANS_DIR>/<digest>.json`: `{"digest", "repository", "base", "outcome", "at", "files": {"<path>": "<Git blob id, or null for a deleted file>"}}` for every file of the pieces, promises, tests and untouched in the whole, and null for a file of a piece that base has and the whole has not. The blobs are written into *repo*, so that `lead-review` can count how far a later mend went.

**When a piece is yours**, make it and commit it in *repo*; take it out of *pieces* and of every *after*, name its files in *untouched* and the new commit in *base*; have the plan read and checked again, and go on with the same file. What was taken stays taken, and lines of the ledger about a piece that the plan no longer names count for nothing.
