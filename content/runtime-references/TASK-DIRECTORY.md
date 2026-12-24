# The form of a task directory

One work, one directory `/root/workspace/work/<scope>-<topic>/`. A repair of an hour needs only `wt/`: the store holds the intent, the pull request holds the rest. A larger work takes a row of this table when it needs it, and nothing else stands at the top.

| Path | What belongs in it | Limit | Ends |
| --- | --- | --- | --- |
| **CLAUDE.md** | `@START.md`, no more | 1 line | with the work |
| **START.md** | the purpose, the key of the intent, a map of what lies where, what must not be done. No state, no copied words | 40 lines | with the work |
| **DESIGN.md** | only for work that is hard to undo | 150 lines | fixed at the first use |
| **PLAN.md** | only with several pull requests: their order, the test of each, the way back. No state | 80 lines | at the last landing |
| `interview/` | the files of the rounds (skill `interview`) | | kept |
| `research/` | dated facts, counsels, trials, earlier material | | kept |
| `orders/` | one file for each worker; what holds for all in **COMMON.md** | | at landing |
| `reviews/` | goals and findings of reviews | | at landing |
| `real/` | private data, mode 0700 | | on the user's word |
| `wt/` | worktrees | | after the merge |

## Each thing has one home

| Thing | Home |
| --- | --- |
| The user's words, intent, criteria, decisions, the next step, holds, verdicts | the store (`ap request`, `ap intent`, `ap status`) |
| Rules that hold for every work | the principles in the store, and `AGENTS.md` |
| Spec | `specs/` of the repository, changed in the pull request that changes the code |
| Design, plan | **DESIGN.md** and **PLAN.md** here; the intent names them |
| A tool that is used twice | a repository |
| An approach that failed | a decision in the store, or one dated line in `research/` |

So there is no STATE, HANDOFF, KICKOFF, RESULT, SETTLED or HISTORY file, and no copy of rules or of his words. Only while the store does not answer do his words wait in this directory.

## A cold start

`ap status --brief` (the hook runs it), then **START.md**, then `ap status <intent> --text`, then the one file that the next step names. Do not read the directory whole.

`ap status --brief` says in one line when a directory with a **START.md** has left this form. It refuses nothing. Directories from before 2026-12-25 stay as they are; bring one into the form when its work goes on.
