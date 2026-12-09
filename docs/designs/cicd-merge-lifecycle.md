# DESIGN: the merge and CI/CD life cycle under many agents

Design Lead: Fable, session 3e9a40cc, 2026-12-09, named by request act-rq-eb9e37a8 (the user's kickoff word). Intent
`cicd-merge-lifecycle`, confirmed by request act-rq-d6b61eee (2026-12-09T16:55Z). Entry mode: design_first. Tier: High
(schema, deploy, guarded paths, GitHub settings). Revision 1. Execution is a later wave of an Opus Lead in a session of
its own. Corpus pinned at lifecycle-corpus 530a5ffb for `palantir/` (the cited files are byte-equal at 5368af2);
`github/` is read at 5368af2. Weight, the user's standing rule (principle corpus-weight-palantir-ontology, requests
act-rq-1a5b7e3d and act-rq-eb9e37a8): Palantir's Ontology decides; GitHub's documentation gives product facts; a talk
says what a team did and decides nothing. A statement marked (inferred) is the design Lead's reasoning; (estimate) is a
number not yet measured. Every schema claim was run on a scratch store: `docs/designs/cicd-merge-lifecycle/PROOF.md`
with its generator `make_v34.py`, the runner `run_proof.py` and the measuring scripts.

## 0. Verified facts (read 2026-12-09 between 16:24Z and 17:10Z; lifecycle-platform 41c8d019, store work@33)

W0 is 2026-12-07T14:30Z to 2026-12-09T14:30Z, the 48 hours the user meant. Sources: Git first-parent merges, `gh` pull
request and Actions run lists (frozen copies of 14:57Z), `/var/lib/agent-platform/checks.jsonl`, the journal of
`ap-deliver.service`, the store. The scripts are beside this record (`measure.py`, `overlap.py`, `mt.py`,
`lang.py`, `c5.py`, `sleeps.py`).

Measures:

- M1. Merges: lifecycle-platform 45, academy-platform 18, lifecycle-corpus 6; all by merge commit, none pushed directly.
  Peak 4 merges in an hour, mean 0.9 an hour, from at most 3 Lead sessions (branch prefixes mol 24, v2 14, lo 4, ctx 2).
- M2. Merged to installed (lifecycle-platform, timer installs): p50 21.5 min, p90 618.6 min, max 726.6 min. The longest
  stop ran from 2026-12-08T06:12Z to 17:22Z: 13 merges (#502 to #514) had no accepting packet review, so every later tip
  was refused `not_accepted` (`no_accepting_review`, then `tree_differs`) until a Lead install with `past`. In
  W0: 24 `not_accepted`, 14 `pair_differs`, 7 `build_busy`, 1 `schema_differs` refusals of 268 runs; 2 installs
  with `past`. After the gate fixes (13:41Z to 16:35Z, 5 merges): p50 4.6 min, max 16.5 min.
- M3. Re-levels: 33 re-level commits for 45 merges (0.73 a merge), on 24 merges. `git merge-tree --write-tree` gives
  the tree of the commit for 30 of the 33; 3 were conflicts resolved by hand (06eeb86c, 906954dc, f73090eb). Of the 33,
  16 lie on merges whose files do not meet the files main changed meanwhile; 9 merges had such an overlap, in a few
  files (`crates/ap/tests/watch.rs` 4 times, `crates/ap/src/watch/detect.rs` 3). For all 45 merge commits of main
  and all 18 of academy-platform, the merge-tree of the two parents equals the commit's tree.
- M4. CI (lifecycle-platform): 137 runs: 83 pull-request runs that ended (71 success, 12 failure), 9 cancelled, 45 push
  runs on main. Queue time 0. Run p50 7.2 min. Pull-request minutes on superseded heads 283.5 of 630.0 (45%): 81.9 min
  after a re-level (14 runs), 201.5 min after a fix commit (31 runs). The 45 push runs (341.8 min) checked trees equal to
  a reviewed head's. By job: `test` 957 of 1,533 job minutes (p50 416 s: about 58 s compile, then 27 test binaries one
  after another: `run.rs` 88 s, `unit_run.rs` 83 s, `check.rs` 66 s), `python` 290, `lint` 193, `engine` 85.
  `test` ran for all 45 merges; 15 changed no Rust and no engine file. Of the 12 failures at least 6 were bound to the
  runner (5 GnuPG home path length, 1 test that assumed root). academy-platform already scopes its three jobs by input
  paths (`.github/workflows/rust.yml` of that repository, lines 36-56 and 127-146).
- M5. Review before merge: a closed accepting packet review of the merged head existed before the merge for 30 of 45
  (lifecycle-platform), 6 of 18 (academy-platform), 0 of 6 (lifecycle-corpus). A unit stood behind 7, 3 and 0 of them.
- M6. Lead waiting: the meta-opt-loop Lead made 436 tool calls that sleep, poll `gh` or wait, with 368 minutes of
  sleep, for 24 merges (`sleeps.py` over its session record).
- M7. Cost at list price, `ont fn cost` 2026-12-03..09: USD 1,794.60, 73 merged, `usd_a_pr` 24.58 (Lead 9.67,
  stages 12.70); reviewers 543.80, implementers 333.84. A wave's cap is 10 x 24.58 = USD 245.80.
- M8. Store against Git: `sql_relevels` for W0 answers merged_units 10, carried_reviews 1, against 45 merges and 33
  re-levels in Git; `unit.merged_at` is set on 1 of those 10 units (the property is of work@33). `sql_waste`
  `checks_by_host` equals `checks.jsonl` (235 checks; seconds differ by 0.02%) after the first ingest of 16:50Z.

Mechanisms (code and settings):

- F1. Two code paths merge. `ap gate merge` (`crates/ap/src/gate.rs:724-1154`) re-levels the branch, carries the
  review, waits and calls `gh pr merge --merge --admin --match-head-commit` (`:1101-1116`); it writes no merge
  record. The unit path (`crates/ap/src/unit/drive.rs:3421-3491`) posts `lead-review`, calls `gh pr merge` with
  `--merge --match-head-commit` and without `--admin`, and applies `merge_unit`; when main moved it reopens the
  unit. No code pushes to main. Leads also merged by hand (M5).
- F2. The ruleset of main (`github/ruleset-main.json`): no deletion, no force-push, pull request with merge commits
  only, required checks `rust` (GitHub Actions, 15368) and `lead-review` (the Lead's App, 5863852) with the strict
  policy (up to date before merging), and one bypass actor, the role Admin, switched on 2026-12-08 and reviewed by the
  user on 2026-12-22 (`github/README.md`). `lead-review` is posted with an installation token of that App limited
  to `statuses: write` (`crates/ap/src/review.rs:964-1090`); the App's key is a host file every root process reads.
- F3. `ap deliver` accepts a tip by `specs/ap/deliver.md` R25 (`crates/ap/src/deliver.rs:860-916`): every
  first-parent commit after the installed one is a two-parent merge whose tree is its second parent's tree and whose
  second parent has a closed accepting packet review; the first that fails refuses the whole call, so nothing later
  installs, and only a Lead's call carries `past`. A third copy of the rule is in
  `host/scripts/install-etc.sh:249-269` and also requires the subject `Merge pull request #N from`. The timer runs
  10 minutes after each run ends (`deploy/ap-deliver.timer`).
- F4. The store has no object for a pull request, a merge, a branch tip or a run of the hosting service; the wave 1 and
  wave 2 records kept merges as Git facts (`docs/designs/lifecycle-ontology.md:343`). `merge_unit` exists for
  units only. An install is already modelled as an attempt that holds its target: `start_install` refuses while a
  running install links to the target (`running_in`, link `running_installs`), and `close_install` follows a
  read of the target.
- F5. `ap orchestrate` keeps its rules in a state file, allows the one effect `notify:local`
  (`crates/ap/src/orchestrate.rs:35`) and never writes the store; the store type `automation_rule` is written by no
  `ap` code. `ap gate` polls GitHub every 30 s; `ap status --wait` wakes on unit states and findings, not on a
  check or a merge.
- F6. The workflow runs on `pull_request` and on pushes to main only; its one scope rule is "documents only". Rust
  tests read outside `crates/` and `engine/`: `ontology/work.schema.json`, `deploy/`,
  `host/etc/agent-platform/policy.json`, `evals/prices.tsv`, `evals/engineering/evaluate`,
  `scripts/pc-pull.sh`, `check`, `specs/ap/roles.md`.
- F7. GitHub: the owner is a user account (`owner.type: User`); auto-merge and update-branch are off. The corpus copy
  of the merge queue page does not say on which plans and owner types the queue exists, and the live page read on
  2026-12-09 does not either; the page to add is GitHub's plan matrix for the pull request merge queue.

User decisions on this topic: the ten answers of the intent's two clarify rounds (requests act-rq-47128a84 and
act-rq-d6b61eee): the three measures and their targets; 5 Lead sessions and 8 merges an hour; the repositories stay
under the personal account and the train is built on the host; the ruleset, the workflow, R25 and `--admin` may
change, each as a High unit under the owner's own word; a clean machine merge that the required check passed is
accepted without a new review; the wave order; the cap; the review rules. Acts only the user can do are collected in
section 6 and deferred to the end unless urgent (act-rq-d6b61eee).

Corrections to the intent's card of 16:54Z, found after it: (a) the status `lead-review` already has a pinned source,
the Lead's App (F2), so criterion 12's baseline "posted with the shared user token" is wrong and the open part is the
Admin bypass and the App key's reach; (b) 30, not 33, of the re-levels were clean machine merges (M3); (c) the train
removes the 81.9 minutes of superseded CI that follow re-levels, not the 201.5 that follow fix commits (M4), so
criterion 3 needs section 2.5's rule for draft pull requests too, and may still miss 10% (section 7).

## 1. Use

First users: the Opus execution Lead and the Lead sessions merging beside it. The first real run is the wave that builds
this design: from unit 5 on its own units merge through the train. The proof runs are (1) that wave's merges measured
by `sql_merge_flow` beside `measure.py` within 5%, and (2) one drill of 5 pull requests ready at once (criterion
9). The same mechanism then serves academy-platform and lifecycle-corpus (wave 3).

## 2. Decision

### 2.1 The corpus basis

- B1. The Ontology models decisions as data, logic, action and security together
  (`palantir/docs/foundry/architecture-center/ontology-system.md:25-33`). A merge is such a decision: this reviewed
  head becomes this commit of main, by this actor, under these checks. Today it is a side effect of two tools and a
  button.
- B2. The stale-base merge of #544 is write skew: an action reads data, decides on it and writes elsewhere, and the
  invariant lives on what it only read. The documented cure is to "express the invariant as a write to a single shared
  object" (`palantir/docs/foundry/action-types/consistency-guarantees.md:130-148`). Actions that edit the same object
  run one at a time, and an automation queues its effect executions
  (`palantir/docs/foundry/action-types/debug-conflict-errors.md:98-106`).
- B3. A branch is mergeable when its resources merge with the latest main; non-conflicting changes are resolved
  automatically at a rebase, and only a true conflict, the same property of the same resource edited on both sides,
  needs a person (`palantir/docs/foundry/global-branching/core-concepts.md:83-89`). A branch without Ontology changes
  rebases automatically (`palantir/docs/foundry/ontologies/branching-ontology.md:92-94`). Checks run on each resource
  and all must pass (`palantir/docs/foundry/global-branching/core-concepts.md:77-81`).
- B4. Merging "only applies pre-authored and approved changes"; whoever merges needs no edit right, the approvals and
  checks carry the control, and a "Do not merge" setting stops a proposal
  (`palantir/docs/foundry/global-branching/branch-security.md:44-62`). A protected resource changes only through a
  branch and an approval by the project's policy
  (`palantir/docs/foundry/global-branching/resource-protection-and-approval-policies.md:11-17`, `:32-36`).
- B5. An external system is written before the Ontology by a writeback webhook: when the call fails nothing changes, yet
  the call may succeed and the edits fail (`palantir/docs/foundry/action-types/webhooks.md:35-43`); an action with an
  external call is retried only when the call is safe to repeat
  (`palantir/docs/foundry/action-types/consistency-guarantees.md:191-210`); an automation's effects run at least once
  and must be idempotent (`palantir/docs/foundry/automate/effect-settings.md:55-65`).
- B6. An action is for a decision that needs judgement; what reacts to a change without a person is an automation
  (`palantir/docs/foundry/ontology/ontology-anti-patterns.md:306-315`, `:351-356`). An action is one business
  operation, not one edit of one property (`palantir/docs/foundry/ontology/ontology-anti-patterns.md:363-363`). One
  object type stands for one real-world entity whatever system reports it
  (`palantir/docs/foundry/ontology/ontology-anti-patterns.md:53-60`, `:72-75`).
- B7. Delivery follows the branch: release management takes merged changes to the environments
  (`palantir/docs/foundry/global-branching/overview.md:25-31`). Apollo issues a Plan only when its constraints hold,
  shows why no work is done, brings an Entity to the latest state that passes, and suppresses one Entity after a failed
  Plan while a rollback stays allowed (`palantir/docs/apollo/core/plans-and-constraints.md:32-32`, `:48-51`,
  `:81-86`, `:115-119`).
- B8. GitHub's facts: the strict policy needs more builds, the loose one may fail after the merge
  (`github/docs/about-protected-branches.md:94-100`); a merge queue gives the strict guarantee without updating the
  branch by checking a temporary merge of the base, the changes ahead and the change
  (`github/docs/managing-a-merge-queue.md:21`, `:94-106`); once the required checks passed, a commit may be pushed
  directly to the protected branch (`github/docs/about-protected-branches.md:90`), but a rule that requires a pull
  request may need a bypass for a locally merged commit (`github/docs/available-rules-for-rulesets.md:68`, `:78`);
  a required check counts for the latest commit, and skipped counts as passed
  (`github/docs/troubleshooting-required-status-checks.md:37-47`, `github/docs/about-protected-branches.md:86`).
- B9. Practice (what teams said): Anthropic's Claude Code repository keeps a merge queue that re-runs every check
  against main with the change applied, an approval covers one commit unless a system can vouch for the new one, and
  after three rounds a reviewer asks for another approach
  (`anthropic/writing/blog/solving-code-review-at-anthropic.md:134-138`, `:168-173`); its monorepo at 30,000 merges
  a day dropped the queue for post-merge checks (`anthropic/writing/engineering/redesigning-source-control.md:120`).
  Uber speculates, batches and relaxes conflicts at 300 lands an hour and accepts a main that can break
  (`youtube/aidotengineer/2026-11-09-hX140a5klW0.md:29-33` [03:43], `:85-87`). A talk on parallel agents names the
  cost measured here: every merge makes the others rebase and test again
  (`youtube/aidotengineer/2026-11-10-fTUinMqA1XQ.md:21-25` [01:34]). This host lands 0.9 merges an hour: it needs the
  queue's guarantee, not Uber's machinery (inferred).

### 2.2 The life cycle on the Ontology

One table; each row is a decision with its four parts. Proven on the engine (PROOF) unless marked.

| Decision | Data | Logic | Action | Security |
| --- | --- | --- | --- | --- |
| A head may land | `merge` (queued): trunk, pull request, head, review, unit, requester | criteria: the closed accepting packet review of exactly this head; no open merge of the pull request; no hold on the trunk | `request_merge` | roles lead and dispatch |
| It is this merge's turn | `trunk`: repository, branch, tip; `merge.landing_on` | criteria: no merge holds the trunk; the trunk's tip is the candidate's base; no older queued merge; a guarded overlap is approved | `start_merge` | role train only |
| It landed, or not | merge: outcome, merged commit, check, seconds; trunk: tip | landed names its commit; another outcome names none | `close_merge`, `refuse_merge`, `withdraw_merge` | train; the requester withdraws |
| Main moved outside | trunk: tip | no merge holds the trunk | `sync_trunk` | train |
| Stop merging here | `hold` on the trunk (the trunk is a subject) | an active hold refuses request and start | `set_hold`, `lift_hold` (unchanged) | lead; the lift needs the owner's word |
| It is installed (not proven: needs an indexed install) | merge: install, install seconds | a landed merge without an install; a closed install that installed | `mark_merge_installed` | role deliver |
| A check ran | `check_run` with host `github`: repository, head, event, conclusion, queued seconds, superseded | none | `record_check_run` (more optional parameters) | role measure |
| How the flow is | `sql_merge_queue`, `sql_merge_flow` (by outcome and mode; seconds queued, checking, landing, to install; installs over 15 and 30 minutes; overlaps) | native SQL | none | read by lead, measure, train |

Why these shapes:

- The trunk is the single shared object of B2. `start_merge` reads its tip and takes it by the reference
  `merge.landing_on`, the pattern installs already use (F4); the engine applies an action in one immediate
  transaction, so of two starts at once exactly one is applied (PROOF M5) and a candidate built on an old tip is refused
  `base_moved` (PROOF M2: #544 as a refusal). The engine needs no new construct.
- `request_merge` is the decision (B6); taking the trunk, checking and landing need no judgement, so they are the
  effects of an automation, run by one worker with queued executions (B2). The requester returns at once.
- The merge follows the install's effect shape: the attempt is recorded before the effect, the effect runs once, and
  the close follows a read of the real branch (B5). The landing is idempotent: main either has the candidate or not.
- A check on GitHub and a check on the PC are the same entity, a check of a tree (B6); `check_run` gains a host
  `github` and seven optional properties instead of a second type.
- GitHub stays the owner of pull requests and of the branch; the store owns the decision and mirrors the tip. This is
  the class Mirror of the wave 1 record, section 2.2: external truth written only through an action with writeback.

Engine differences (`content/skills/ontology-engineering/references/engine-map.md`): a role is a claim within one OS
user, so `train` guards against a mistake, not against a process that names itself train (engine-security, differs);
the automation is a worker of `ap`, not an engine trigger (language-action, differs). Neither is built around: the
branch rules of GitHub are the second, independent control (2.6).

### 2.3 The train

`ap merge request` applies `request_merge` and starts the worker; `ap merge run` is the worker (a systemd service
started by the request and by a one-minute timer; one instance by a lock file). For the oldest queued merge of a trunk:

1. Read the real branch and pull request (`git ls-remote`, `gh pr view`). A tip that differs from the trunk's with
   no merge started: `sync_trunk`. A moved head, a closed pull request or a lost review: `refuse_merge`.
2. Build the candidate in a scratch clone: tree = `git merge-tree --write-tree <tip> <head>` under a fixed merge
   configuration. A conflict: `refuse_merge conflict`; the branch's owner resolves it on the branch, which is a new
   head and a new review, as today. Mode `up_to_date` when the tip is an ancestor of the head (the tree is the
   head's), else `machine_merge`. Count the files changed on both sides since the merge base; when one matches a
   guarded pattern of the policy and the merge has no `approved_by`: `refuse_merge needs_approval`, and the Lead
   reads the overlap and requests again with its approval (B4: a protected resource changed on both sides).
3. `start_merge` with mode, base and candidate tree. Refused `trunk_busy` or `base_moved`: go back to 1.
4. The required check for the candidate tree. Mode `up_to_date`: the head's own passed check stands for the same tree
   and is reused. Mode `machine_merge`: by the policy's landing strategy,
   - `branch` (first, needs no GitHub change): push the candidate commit to the pull request's branch; the
     pull-request run checks it; the review stands by the carry rule of `specs/ap/review.md` R2 and R3 (the diff of
     the pull request is byte-identical). One re-level commit, made once, while the train holds the trunk: never wasted.
   - `push` (after the drill of unit 10): push the candidate as `refs/heads/train/<n>`; the workflow runs for that
     branch; the pull request's branch is not touched.
5. Land. `up_to_date` and `branch`: `gh pr merge --merge --match-head-commit` without `--admin`; GitHub's strict
   policy is then the compare-and-set on its side. `push`: post `lead-review` on the candidate (the App vouches:
   review of the head plus a reproduced machine merge), then `git push origin <candidate>:main`, a fast-forward that
   GitHub refuses when main moved; the commit's subject keeps the form `Merge pull request #N from <branch>` (F3).
6. Read the branch back; `close_merge landed` with the merged commit, in one batch with `merge_unit` for a unit;
   start `ap-deliver.service`; emit the event `merge_closed`. A failed check: `close_merge check_failed`, the
   trunk free.

Crash walk: after 3 and before 5 the trunk is held and main unchanged; a restarted worker finds the started merge, reads
the branch (tip is the base) and goes on from 4, or closes it `failed` after the check's limit. After 5 and before 6
main holds the candidate; the restarted worker reads that and closes `landed`. A merge by hand in between shows as a
tip that is neither the base nor the candidate: `close_merge base_moved`, then `sync_trunk` and a finding.

Capacity (estimate): one merge holds the trunk for one check. At 8 merges an hour a 7.2-minute check uses 96% of the
line and a 4-minute check 53% (mean wait about 2 minutes); so the faster check of 2.5 is part of the scale target, and
batching or speculation is not built. It is named in section 5 as the next step if queued seconds grow.

### 2.4 Acceptance and install

One rule, evaluated twice by one function: a first-parent commit of main is accepted when it has two parents, its tree
equals the merge-tree of its first and second parent under the fixed configuration, and the second parent has a closed
accepting packet review. Where the first parent is an ancestor of the second this is today's R25 (the tree is the second
parent's); all 63 merges of M3 pass it. The train evaluates it before it lands, `ap deliver` after; the two call
sites of `deliver.rs` and `install-etc.sh` call the one function (`ap deliver accepts <commit>` for the script).
A tree no machine reproduces (a hand-resolved merge, an edit in the merge commit) stays refused `tree_differs`.

No head-of-line stop by construction: what the train lands, deliver accepts. What can still stop installs is a merge
outside the train; `past` under the owner's word stays the way out, and section 2.6 closes the door on GitHub's side.
After a landing the train starts the deliver service, so the lag is the build, not the timer (B7: the latest state that
passes the constraints). `ap deliver` applies `mark_merge_installed` for the landed merges of the chain it walked,
with the seconds since their close.

### 2.5 The checks: once for a tree, only the jobs whose inputs changed, in parallel

- C1. A push to main whose tree already passed is not checked again: the first step of each job ends the job with
  success when the commit is a two-parent merge whose tree equals its second parent's and that parent has a passed
  `rust` check of GitHub Actions, or when the commit itself has one (strategy `push`). W0: 341.8 minutes.
- C2. The job `test` runs as three shards of test binaries plus the tail (rehearsal, engine tests), from one list
  `ci/test-shards.json`; a check fails when a test binary is in no shard or in two. `./check test` on a host stays
  whole. From 416 s to about 170 s for the longest shard (estimate: 58 s compile, 88 s tests, setup).
- C3. Each job runs when its inputs changed, as academy-platform does. The input map is a file; for `test` it holds
  the paths of F6 beside the Rust sources, and a test fails when a Rust test reads a path outside it. W0: `test` ran
  for 15 merges that changed none of its inputs by file class (to be confirmed against the map).
- C4. A pull request opened as a draft runs no job until it is marked ready (academy-platform's rule); a unit's stage
  opens its pull request as a draft and the unit path marks it ready when the verifier accepts. This aims at the 201.5
  minutes of M4 that the train does not touch; its effect is unmeasured (section 7).
- C5. Every Actions run and job of the three repositories becomes a `check_run` of host `github` in the hourly
  measure pass, with `superseded`; criteria 3, 7 and 8 are then store functions.

The required check keeps its name `rust` (the aggregate job), so C1 to C4 change no ruleset.

### 2.6 Who may write main

Target, after the drill: the ruleset of main is split in two. Ruleset A (no bypass actor): no deletion, no force-push,
the required checks `rust` and `lead-review` by their sources. Ruleset B: the pull-request rule, with the bypass
the drill shows the direct push needs, or none. The Admin bypass of F2 ends with the user's review of 2026-12-22;
`--admin` stays in no tool, and a break-glass merge is a Lead's act under an owner's word of class `bypass_merge`,
followed by `sync_trunk` and, for the install, `past`. GitHub then holds, without the store: the exact commit on
main passed `rust` and carries `lead-review` from the App. The store holds: who asked, which review, which base,
which outcome. Honest limit: the App's key and the role train are readable and claimable by any root process of this
host; the controls stop mistakes and leave a record, they do not isolate agents from each other.

### 2.7 The Lead's waiting and the review rounds

- `ap status --wait` wakes on `merge_closed` of the intent's merges; a Lead asks for a merge and waits in the one
  blocking call the skill already names. The loop of `ap gate merge` is removed after 20 merges by the train.
- Open units of all intents whose write sets meet are listed in the brief (`sql_write_set_overlap`): two Leads see a
  collision before they build (B2: run edits of the same object one at a time; M3: the overlaps sit in a few files).
- A packet review after the first reads the difference since the reviewed head with the earlier report; a fourth round
  stops the unit for redesign (B9). Who reviews does not change.

### 2.8 Rejected

| Alternative | Why not |
| --- | --- |
| GitHub's merge queue | Its availability for a user-owned repository is not established (F7) and the user keeps the personal account; the train gives the same guarantee (B8) with the decision in the store. If GitHub's plan matrix shows the queue for user-owned public repositories, strategy `push` can be replaced by it without changing the store's objects. |
| Loose required checks | Fewer builds, but main can break after a merge (B8), and installs follow main within minutes. |
| Squash or rebase merges | The reviewed head would not be a parent of the merge: R25 and the install record rest on the second parent. |
| Batches, speculative candidates, conflict relaxation | Needed at hundreds of lands an hour (B9); here one merge a check is enough once the check takes 4 minutes (2.3). |
| A file-level rule: no machine merge when both sides changed a file | It would keep 9 of 45 merges on the old path where git merges the text cleanly; the guarded-path approval keeps the review where the policy already asks for one (B4). |
| A new object type for runs of the hosting service | One entity, one type (B6). |
| The train as an `ap orchestrate` rule | Its engine allows one effect and writes no store (F5); making it a general action runner is a larger change than one worker. |
| Self-hosted runners for the check | GitHub advises against them for public repositories (`github/docs/secure-use.md:198-200`). |

## 3. Invariants and their checks

- I1. At most one started merge a trunk. Check: PROOF M2 and M5; a test applies two starts at once.
- I2. A merge starts only on the trunk's tip. Check: PROOF M2 (`base_moved`); the worker's test moves the branch
  between build and start.
- I3. Every commit the train lands passes the acceptance function, and `ap deliver` uses the same function. Check: one
  Rust function with both callers; a test over a fixture chain with an up-to-date merge, a machine merge, a hand-edited
  merge (refused) and a conflict-resolved merge (refused); `mt.py` over the real chain (63 of 63).
- I4. The close of a merge follows a read of the branch. Check: the crash-walk tests of 2.3 (kill after start, after
  push, before close).
- I5. A queued merge that cannot start does not block the ones behind it. Check: PROOF M3; the worker's test with a
  conflicting first merge.
- I6. No tool calls `gh pr merge --admin`. Check: a grep test over `crates/` and `content/` after unit 17.
- I7. The shard list covers every test binary once; the input map covers every path a Rust test reads. Check: the two
  tests of C2 and C3.
- I8. A store measure and its Git count agree within 5%. Check: `sql_merge_flow` beside `measure.py` over the wave.

## 4. Units in order

This record and the draft requirements merge first, by their own pull request with a cross-family review. Sizes are
changed non-test lines (estimate). All units are in lane objective on lifecycle-platform unless named.

Wave 1 (the store, the train with strategy `branch`, the checks):

| # | Unit | Class, kind | Makes usable | Lines |
| --- | --- | --- | --- | --- |
| 1 | `cml-schema` | contract, schema | work@34 as `make_v34.py` proves it; role train in `deploy/roles.json` | 450 |
| 2 | `cml-accept` | contract, rust | the one acceptance function; `ap deliver accepts`; `install-etc.sh` calls it | 300 |
| 3 | `cml-merge` | contract, rust | `ap merge` request, run, status, withdraw with both modes and strategy `branch`; the crash walk | 600 |
| 4 | `cml-unit-land` | contract, rust | the unit path requests a merge; the train's close applies `merge_unit` | 250 |
| 5 | `cml-train-service` | effect, config | the worker's service and timer installed; the trunks declared; first real merge | 120 |
| 6 | `cml-ci-once` | contract, config | C1 on the three repositories | 150 |
| 7 | `cml-ci-shards` | contract, config | C2 | 200 |
| 8 | `cml-ci-inputs` | contract, config | C3 and C4 | 250 |
| 9 | `cml-measure` | contract, rust | C5; `mark_merge_installed`; the deliver start after a landing; I8 read back | 400 |

Wave 2 (the direct landing, the branch rules, the Lead's side):

| # | Unit | Class, kind | Makes usable | Lines |
| --- | --- | --- | --- | --- |
| 10 | `cml-drill` | effect, config | on a scratch branch with a copy of the rules: does a checked candidate push through, with which bypass; is the pull request shown merged | 80 |
| 11 | `cml-push` | contract, rust | strategy `push`, the workflow's trigger for `train/**`, `lead-review` on the candidate, the guarded-overlap approval | 450 |
| 12 | `cml-rules` | effect, config | rulesets A and B applied; the Admin bypass removed | 60 |
| 13 | `cml-wait` | contract, rust | `ap status --wait` wakes on a closed merge; the Lead skill names `ap merge` | 200 |
| 14 | `cml-overlap` | contract, schema | `sql_write_set_overlap` in the brief | 150 |
| 15 | `cml-review-rounds` | contract, rust | the round cap and the difference-only round for packet reviews | 250 |
| 16 | `cml-rollback` | effect, config | one rehearsed rollback of `ap` (criterion 11) | 0 |
| 17 | `cml-gate-retire` | contract, removal | `ap gate merge` removed after 20 train merges; I6 | 150 |

Wave 3: academy-platform and lifecycle-corpus take the train and C1; a corpus import gets its packet review by the
policy's `import` row before the merge (M5: 0 of 6 today). Planned after wave 1's read-back.

Departure from the confirmed wave order: the landing without a re-level commit (strategy `push`) opens wave 2 instead
of closing wave 1, because it needs a rule drill and a workflow trigger under the owner's own word. Wave 1 already ends
the races, the stale-base merge and the head-of-line stop; criterion 1 is reached in wave 2.

## 5. Undo

Every unit is one pull request and is undone by its revert, with these notes. work@34 is additive (plan: 30 changes,
breaking none); the engine installs no lower version, so its undo is the tools not using it. The strategy is a policy
value: `push` back to `branch` is one edit and one install. The train service stops with
`systemctl disable --now`; while it is stopped the unit path of F1 merges as before (kept until unit 17). The
rulesets are undone by the saved file of `github/apply --undo-dir`. Past unit 17 the old loop returns only by
reverting it. If queued seconds grow past the check's time at the target rate, the next step is two candidates checked
at once (the second built on the first), not a wider batch.

## 6. Open points only the user can decide (deferred to the end of the work unless urgent)

1. The owner's word for each High act of the execution wave, asked by the execution Lead at the act: the schema install
   is `ap deliver`'s and needs none; the train service install (unit 5), the workflow changes (6 to 8, 11), the
   drill's scratch ruleset (10), the rulesets (12), the rollback rehearsal (16).
2. The review of the Admin bypass on 2026-12-22: this design's answer is to remove it with unit 12.
3. Whether the Lead's App gets `contents: write` (a change in the App's settings in the browser), only if the drill
   shows the direct push must be the App's.
4. The page to add to the corpus: GitHub's availability of the pull request merge queue by plan and owner type (F7).
5. Three of today's re-levels were resolved by hand (M3): whether such a resolution is reviewed again is today's rule
   (a new head, a new review); the user may want those three looked at.

## 7. Least sure of

1. GitHub's behaviour for a direct push of a checked merge candidate under a pull-request rule (B8 gives two sentences
   that point both ways). Unit 10 decides before unit 11 builds on it; strategy `branch` needs none of it.
2. `git merge-tree` as the definition of the machine merge: it reproduces 63 of 63 merges and 30 of 30 clean
   re-levels of W0 on git 2.43; another git version or rename settings could differ. The function pins its
   configuration and the test of I3 runs on the PC and on the runner.
3. Criterion 3 (superseded CI at most 10%): 201.5 of the 283.5 minutes come from fix commits, and C4's effect is
   unmeasured. The honest forecast is 45% to about 30% by the train alone (estimate).
4. The accepted risk of a clean text merge whose two sides interact in one file: the candidate's check is the control,
   and guarded paths add a Lead's read. A semantic clash outside guarded paths that tests miss would land.
5. The shard estimate of C2, and whether three compiles cost more runner minutes than they save wall time.
6. The unit path's change (unit 4) touches `crates/ap/src/unit/drive.rs`, the most guarded file of the pipeline that
   builds this design: the wave uses the old path for its own units until unit 5 has merged one of them.
