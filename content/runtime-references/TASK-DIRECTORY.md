# The form of a task directory

One work, one directory `/root/workspace/work/<scope>-<topic>/`. A repair of an hour needs only `wt/`: the store holds the intent, the pull request holds the rest. A larger work takes a row of this table when it needs it, and nothing else stands at the top.

| Path | What belongs in it | Limit | Ends |
| --- | --- | --- | --- |
| **CLAUDE.md** | `@START.md`, no more | 1 line | with the work |
| **START.md** | the purpose, the key of the intent, a map of what lies where with the paths of the specs, what must not be done. No state, no copied words | 40 lines | with the work |
| **DESIGN.md** | only for work that is hard to undo, or a frame or contract shared by three or more orders | decision in first 30 lines; rest as needed | fixed at the first use |
| **PLAN.md** | only with several pull requests: their order, the test of each, the way back. No state | decision in first 30 lines; rest as needed | at the last landing |
| `interview/` | the files of the rounds (skill `interview`) | | kept |
| `research/` | dated facts, counsels, trials, earlier material | | kept |
| `orders/` | one file for each worker; what holds for all in **COMMON.md** | | at landing |
| `reviews/` | goals and findings of reviews | | at landing |
| `real/` | private data, mode 0700 | | on the user's word |
| `wt/` | worktrees | | after the merge |

## The road of a work

The size decides the rest:

- **S**: one pull request, and a revert undoes it.
- **M**: several pull requests, or a contract that two workers share.
- **H**: hard to undo: the list of the skill `lead`, step Design.
- **A**: a real act of the Academy, without code.

| Step | What it leaves | Where | Left out when |
| --- | --- | --- | --- |
| 1 Request | his words, verbatim | store | never |
| 2 Size | S, M, H or A | the first answer to him | never |
| 3 Interview | questions, answers, decisions | `interview/` | his words settle it |
| 4 Intent | the outcome, criteria with a case that passes and one that fails, one of them the first use | store | S, A: a standing intent holds them |
| 5 Design | the way, what it will not do | **DESIGN.md** | S, A; M unless three or more orders share a frame or contract |
| 6 Spec | numbered rules, each named by a test | `specs/` of the repository | no behaviour changes |
| 7 Plan | the pull requests in order, test and way back of each | **PLAN.md** | one pull request; A |
| 8 Order | what one worker does, may change, must prove | `orders/` | the Lead builds it alone; A |
| 9 Build | code and tests | `wt/`, then a pull request | A |
| 10 Check and review | the hosted check, a verdict, findings | GitHub, store, `reviews/` | A |
| 11 Merge | the commit on main, with its intent | repository, store | A |
| 12 Delivery | the installed version and its record, the Academy's too | the host | nothing to install |
| 13 First use | what one real use showed | its criterion in the store | never |
| 14 Close | met: each criterion passed with its evidence; retired: no finding left under it | store | never |

**Spec and code.** H, and a shared contract in M: the rules land first, alone, as `[draft]`, before any code is ordered; a fresh run of another model family accepts them, or Claude by his typed word. The code's pull request removes `[draft]` and brings the tests. All else: spec and code in one pull request. He sees what he will notice as cases on the design page, never rule text. A rule that the code shows to be wrong is corrected first, alone.

Research and counsel go before steps 4 to 7 and leave their files in `research/`. A finding of step 10 goes back to 9; an answer or a use that changes the outcome goes back to 4.

## Each thing has one home

| Thing | Home |
| --- | --- |
| The user's words, intent, criteria, decisions, the next step, holds, verdicts | the store (`ap request`, `ap intent`, `ap status`) |
| Rules that hold for every work | the principles in the store, and `AGENTS.md` |
| Spec | `specs/` of the repository |
| Design, plan | **DESIGN.md** and **PLAN.md** here; the intent names them |
| A tool that is used twice | a repository |
| An approach that failed | a decision in the store, or one dated line in `research/` |

So there is no STATE, HANDOFF, KICKOFF, RESULT, SETTLED or HISTORY file, and no copy of rules or of his words. Only while the store does not answer do his words wait in this directory.

## A cold start

`ap status --brief` (the hook runs it), then **START.md**, then `ap status <intent> --text`, then the one file that the next step names. Do not read the directory whole.

`ap status --brief` says in one line when a directory with a **START.md** has left this form. It refuses nothing.
