# DESIGN: the merge and CI/CD life cycle under many agents

Design Lead: Fable, session 3e9a40cc, 2026-12-09, named by request act-rq-eb9e37a8 (the user's kickoff word). Intent
`cicd-merge-lifecycle`, confirmed by request act-rq-d6b61eee (2026-12-09T16:55Z). Entry mode: design_first. Tier: High
(schema, deploy, guarded paths, GitHub settings). Revision 4. Execution is a later wave of an Opus Lead in a session of
its own. Corpus pinned at lifecycle-corpus 530a5ffb for `palantir/` (the cited files are byte-equal at 5368af2);
`github/` is read at 5368af2. Weight, the user's standing rule (principle corpus-weight-palantir-ontology, requests
act-rq-1a5b7e3d and act-rq-eb9e37a8): Palantir's Ontology decides; GitHub's documentation gives product facts; a talk
says what a team did and decides nothing. A statement marked (inferred) is the design Lead's reasoning; (estimate) is a
number not yet measured. Every schema claim was run on a scratch store: `docs/designs/cicd-merge-lifecycle/PROOF.md`
with its generator `make_v34.py`, the runner `run_proof.py` and the measuring scripts. Revision 1 was attacked once by a
reviewer of another model family (`<task>/design-review/a1.md` in the task directory
`/root/workspace/work/ws-cicd-merge-lifecycle`, verdict repair: 7 blocking, 5 major, 1 minor); revision 2 answered
each finding. The same reviewer's round 2 (`a2.md`, verdict repair) judged 8 of the 13 repaired or dropped and 5 open
in part, and found 7 blocking and 4 other new findings in the worker's order, the acceptance rule and the checks;
revision 3 answers each. The plan review of the units (round 1, verdict repair) found 7 blocking findings in the
order and the reach of the units; revision 4 answers each (section 8).

## 0. Verified facts (read 2026-12-09 between 16:24Z and 17:10Z; lifecycle-platform 41c8d019, store work@33)

W0 is 2026-12-07T14:30Z to 2026-12-09T14:30Z, the 48 hours the user meant. Sources: Git first-parent merges, `gh` pull
request and Actions run lists (frozen copies of 14:57Z), `/var/lib/agent-platform/checks.jsonl`, the journal of
`ap-deliver.service`, the store. The scripts are beside this record (`measure.py`, `overlap.py`, `mt.py`,
`lang.py`, `c5.py`, `sleeps.py`).

Measures:

- M1. Merges: lifecycle-platform 45, academy-platform 18, lifecycle-corpus 6; all by merge commit, none pushed directly.
  Peak 4 merges in an hour, mean 0.9 an hour, from at most 3 Lead sessions (branch prefixes mol 24, v2 14, lo 4, ctx 2,
  unit 1).
- M2. Merged to installed (lifecycle-platform, timer installs): p50 21.5 min, p90 618.6 min, max 726.6 min. The longest
  stop ran from 2026-12-08T06:12Z to 17:22Z: 13 merges (#502 to #514) had no accepting packet review, so every later tip
  was refused `not_accepted` (`no_accepting_review`, then `tree_differs`) until a Lead install with `past`. In
  W0: 24 `not_accepted`, 14 `pair_differs`, 7 `build_busy`, 1 `schema_differs` refusals of 268 runs; 2 installs
  with `past`. After the gate fixes (13:41Z to 16:35Z, 5 merges): p50 4.6 min, max 16.5 min.
- M3. Re-levels: 33 re-level commits for 45 merges (0.73 a merge), on 24 merges. `git merge-tree --write-tree` gives
  the tree of the commit for 30 of the 33; 3 were conflicts resolved by hand (06eeb86c, 906954dc, f73090eb). Of the 33,
  16 lie on merges whose files do not meet the files main changed meanwhile; 9 merges had such an overlap, in a few
  files (`crates/ap/tests/watch.rs` 4 times, `crates/ap/src/watch/detect.rs` 3). For all 45 merge commits of main
  and all 18 of academy-platform, the merge-tree of the two parents equals the commit's tree; for 42 of the 45 that tree
  is the second parent's, and 3 (#503, #516, #544) are merges of a moved base that GitHub made under `--admin`, with
  no check on the merged tree. The carry rule of `specs/ap/review.md` R3 (byte-identical diffs) fails on 8 of the 30
  clean re-levels, where both sides changed a file (attack a1, re-run): those need a new review today.
- M4. CI (lifecycle-platform): 137 runs: 83 pull-request runs that ended (71 success, 12 failure), 9 cancelled, 45 push
  runs on main. Queue time 0. Run p50 7.2 min. Pull-request minutes on superseded heads 283.5 of 630.0 (45%): 81.9 min
  after a re-level (14 runs), 201.5 min after a fix commit (31 runs). 42 of the 45 push runs (341.8 min for the 45)
  checked a tree equal to the merged head's. By job: `test` 957 of 1,533 job minutes (p50 416 s: about 58 s compile, then 28 test binaries one
  after another: `run.rs` 88 s, `unit_run.rs` 83 s, `check.rs` 66 s), `python` 290, `lint` 193, `engine` 85.
  `test` ran for all 45 merges; 15 changed no Rust and no engine file, and by the steps of `./check test` 10 of
  those 15 needed no step of it (attack a1). Of the 12 failures at least 6 were bound to the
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
  `host/scripts/install-etc.sh:249-269` and also requires the subject `Merge pull request #N from`. `ap deliver` takes no
  argument but `check` (R10) and calls no hosting service. The timer runs 10 minutes after each run ends
  (`deploy/ap-deliver.timer`).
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
criterion 3 needs section 2.5's rule for draft pull requests too, and may still miss 10% (section 7); (d) the user's
answer 8 named "an Automate rule" for the Lead's waiting: the queued worker of 2.3 is that automation, and
`ap status --wait` reads the store (2.7), because `ap orchestrate` runs no action (F5).

## 1. Use

First users: the Opus execution Lead and the Lead sessions merging beside it. The first real run is the wave that builds
this design: from unit 6 on its own pull requests merge through the train. The proof runs are (1) that wave's merges measured
by `sql_merge_flow` and `sql_ci_flow` beside `measure.py` within 5%, and (2) one drill of 5 pull requests ready
at once (criterion 9, unit 15). The same mechanism then serves academy-platform and lifecycle-corpus (wave 3).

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
| A head may land | `merge` (queued): trunk, pull request, head, review, unit, requester | criteria: the closed accepting packet review of exactly this head and pull request, by another family than the author's, families both recorded; this head not landed before; no open merge of the pull request; no hold on the trunk, the unit or the intent; a unit accepted, approved where its class asks, reviewed after its last amendment; an approval only by the Lead with its reason | `request_merge` | roles lead and dispatch |
| It is this merge's turn | `trunk`: repository, branch, tip, `active_merge` | criteria: the trunk has no active merge; the trunk's tip is the candidate's base; no older queued merge; the review is still the accept; no hold; the unit is accepted at this head; a guarded overlap is approved. The start writes the trunk | `start_merge` | role train (a criterion; the Lead holds every grant by `specs/ap/roles.md` R2) |
| It may still land | merge: `permitted_at` | criteria, read again right before the landing: the review is still the closed accept; no hold; the unit is accepted at this head | `permit_landing` | train |
| It landed, or not | merge: outcome, merged commit, check, seconds; trunk: tip, active merge cleared | landed follows a permit, names its commit and a passed check, and for a machine merge is the recorded candidate; a close is landed, check_failed, base_moved, review_missing, held or failed | `close_merge`, `refuse_merge`, `withdraw_merge` | train; the requester or the Lead withdraws |
| Main moved outside | trunk: tip | no merge holds the trunk | `sync_trunk` | train |
| Stop merging here | `hold` on the trunk (the trunk is a subject) | an active hold refuses request and start | `set_hold`, `lift_hold` (unchanged) | lead; the lift needs the owner's word |
| It is installed | merge: installed at, install seconds, the install when `ap deliver` made one | a landed merge not yet marked; an install, when named, closed and installed | `mark_merge_installed` | role deliver |
| A check ran | `check_run` with host `github`: repository, pull request, head, event, conclusion, queued seconds, run or job | none | `record_check_run` (more optional parameters) | role measure |
| How the flow is | `sql_merge_queue`; `sql_merge_flow` (a repository or all: by outcome and mode; seconds queued, checking, landing, to install; installs over 15 and 30 minutes; overlaps; re-levels); `sql_ci_flow` (seconds by event and conclusion, by job, and of pull-request runs whose head is not the landed head); `sql_write_set_overlap` (open units of two intents whose write sets meet; its form is proven, its rows are not) | native SQL | none | read by lead, measure, train |

Why these shapes:

- The trunk is the single shared object of B2. `start_merge` reads its tip and writes its `active_merge`, so two
  starts write the same object under any isolation level; on this engine an action is one immediate transaction, and of
  two starts at once exactly one is applied (PROOF M6). A candidate built on an old tip is refused `base_moved`
  (PROOF M2: #544 as a refusal). The engine needs no new construct.
- What may change between the start and the landing (a review revoked, a hold set, a unit reopened while the check
  runs) is read again by `permit_landing`, and `close_merge` accepts landed only after it (PROOF M4).
- `request_merge` is the decision (B6); taking the trunk, checking and landing need no judgement, so they are the
  effects of an automation, run by one worker with queued executions (B2). The requester returns at once.
- The merge follows the install's effect shape: the attempt is recorded before the effect, the effect runs once, and
  the close follows a read of the real branch (B5). The landing is idempotent: main either has the candidate or not.
- A check on GitHub and a check on the PC are the same entity, a check of a tree (B6); `check_run` gains a host
  `github` and eight optional properties instead of a second type. Whether a run's head was superseded is not
  stored: `sql_ci_flow` joins the run to the landed merge of its pull request.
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
   no merge started: `sync_trunk`. A moved head, a closed pull request, a lost review, or a head the tip
   already holds: `refuse_merge`.
2. Build the candidate in a scratch clone: tree = `git merge-tree --write-tree <tip> <head>` under the fixed
   configuration of 2.4. A conflict: `refuse_merge conflict`; the branch's owner resolves it on the branch, which is
   a new head and a new review, as today. Mode `up_to_date` when the tip is an ancestor of the head (the tree is the
   head's), else `machine_merge`. The candidate commit has the parents tip and head, that tree, the subject
   `Merge pull request #N from <owner>/<branch>` (F3), a trailer that names the merge, a fixed identity, the
   head's committer date and no signature (the branch name is recorded at the request): a restart builds the same commit
   and compares it with the recorded one, and another merge of the same head gets another commit and its own check. Count the files changed on both sides since the merge base; when one
   matches a guarded pattern of the policy and the merge carries no approval: `refuse_merge needs_approval`, and the
   Lead reads the overlap and approves (B4: a protected resource changed on both sides).
3. `start_merge` with mode, base, candidate and candidate tree; it reads the review, the holds and the unit, so a
   merge that could not land does not take the trunk for a check. Refused `trunk_busy` or `base_moved`: back to 1.
4. The required check for the candidate tree. Mode `up_to_date`: the head's own passed check stands for the same tree
   and is reused. Mode `machine_merge`: push the candidate to `refs/heads/train/<merge>` (when the branch already
   holds it, after a restart, nothing is pushed); the workflow checks that commit. The pull request's branch is not
   touched and no review is carried: the review is of the head, and the head is the candidate's second parent.
5. `permit_landing` (the review, the holds and the unit read again; for a unit also `merge_unit` validated). Then
   land. `up_to_date`: post `lead-review` on the head through the App, as the unit path does today, and call
   `gh pr merge --merge --match-head-commit` without `--admin`; GitHub's strict policy is the compare-and-set on
   its side. `machine_merge`: post `lead-review` on the candidate (the App vouches: the review of the head plus a
   reproduced machine merge that passed the check), then `git push origin <candidate>:main`, a fast-forward that
   GitHub refuses when main moved.
6. Read the branch back and look for the landing on the first-parent line from the recorded base to the tip: the
   candidate itself (mode `machine_merge`), or the two-parent commit of base and head with the head's tree (mode
   `up_to_date`). Found: `close_merge landed` with that commit (the store refuses another commit for a machine
   merge, and a landing without a passed check); when the tip is beyond it, `sync_trunk`. Then, for a unit,
   `merge_unit` as an action of its own: a refusal there opens a finding and stops the unit, and the trunk is already
   free. Start `ap-deliver.service`; delete the train branch. A failed check or a refused permit: `close_merge`
   with `check_failed`, `review_missing` or `held`, and `lead-review` `failure` on a commit that got the
   status from this merge; the trunk is free and nothing landed.

One landing mechanism a mode, and none that changes a pull request's branch. Revision 1's first strategy (push the
candidate to the pull request's branch and carry the review) is dropped: it fails on the carry rule for 8 of 30 clean
re-levels, on the parent order the carry needs, and on the head the unit and GitHub expect (section 8, finding 1).

Crash walk: after 3 and before the push of 4 the trunk is held and nothing is pushed; a restarted worker finds the
started merge, builds the same candidate commit and goes on. After the push of 4 it finds the train branch at the
recorded candidate and waits for its check. After a permit, it looks for the landing as step 6 does and closes
`landed` when it is there. A started merge that was never permitted and finds the trunk moved, even to a commit of
its own head (the pull request merged outside the train), closes `base_moved`, then `sync_trunk` and a finding:
the store never closes landed what the train did not permit. A started merge older than the policy's limit with the
base as tip closes `failed`. Two requests of the same second have no order between them; the trunk still admits
one.

Capacity (estimate): one merge holds the trunk for one check. At 8 merges an hour a 7.2-minute check uses 96% of the
line and a 4-minute check 53% (mean wait about 2 minutes); so the faster check of 2.5 is part of the scale target, and
batching or speculation is not built. It is named in section 5 as the next step if queued seconds grow.

### 2.4 Acceptance and install

The tree test is one function: a first-parent commit of main has two parents and its tree equals the merge-tree of its
first and second parent, run in the caller's clone with every setting that changes the answer pinned on the command
line (renames, rename limits, directory renames, renormalize, autocrlf, the diff algorithm, no replace objects) and no
global or system configuration. It answers one of three: the second parent's tree (today's R25), a machine merge, or
differs. The train calls it before a landing and when it reads the branch back; `ap deliver`'s two call sites call
it; `install-etc.sh` asks it through `ap deliver accepts --clone <dir> <commit>` (R10 gains that form) and keeps
its own tests of the subject and of the review. A tree no machine reproduces (a hand-resolved merge, an edit in the
merge commit) stays refused `tree_differs`.

Acceptance for an install is R25 with that tree test, and one more test for a machine merge only, made by `ap deliver`
and by `install-etc.sh` after the landing: the store holds a merge closed landed with this commit and a passed check
(`no_checked_merge` otherwise). That is the record that the required check passed on that exact commit (the user's
answer 6); the store refuses to write it for another commit or without the check (2.2). An up-to-date merge asks the
store nothing new. All 63 merges of M3 have the tree the rule asks for; the 3 machine merges among them (#503, #516,
#544) carry no checked merge and stay refused, as R25 refuses them today. A break-glass merge of a moved base is such a
commit too: as today's `tree_differs`, it is passed with `past` under the owner's word once a later accepted merge
is the tip, never as the tip itself.

No head-of-line stop by construction: what the train lands, deliver accepts. What can still stop installs is a merge
outside the train, and section 2.6 closes that door on GitHub's side. After a landing the train starts the deliver
service, so the lag is the build, not the timer (B7: the latest state that passes the constraints). `ap deliver`
applies `mark_merge_installed` at the end of every run, installed or current, for each landed merge not yet marked
whose commit the installed chain or one of its checkouts holds, with the seconds since the merge's close.

### 2.5 The checks: once for a tree, the test job only when a test input changed, in parallel

- C1. A push to main whose tree already passed is not checked again: the first step of each job ends the job with
  success when the commit itself has a passed `rust` check of GitHub Actions (a landed candidate), or is a two-parent
  merge whose tree equals its second parent's and that parent has one. It runs in full all the same when the push
  changed `Cargo.lock`, `rust-toolchain.toml` or `engine/`, and every fifth day by schedule, because only runs of
  main save the caches every pull request restores (each shard under its own cache key). W0: 341.8 minutes, less
  those runs.
- C2. The job `test` runs as shards: `./check test --shard <name>` reads `ci/test-shards.json` (three sets of
  test binaries, and the tail with the unit tests, the installer test, the rehearsal, the engine-backed tests and
  suites and the guards of mode test); `./check test` without a shard stays whole, on a host and in CI. A check fails
  when a test binary is in no shard or in two. From 416 s to about 170 s for the longest shard (estimate).
- C3. The job `test` is skipped only when every changed path lies in a named set that no step of `./check test`
  reads: `docs/`, `content/`, `specs/` but `specs/ap/roles.md` and `specs/evals/questions.md`, and the
  root `README.md`. Everything else, a path nobody classified and every other README included, runs it, and so does a
  run without a base to compare (the schedule). A test fails when a Rust source or a step of mode test reads a path of
  that set (round 2 found four such reads in revision 2's wider set). W0: at most 7 of 45 merges by file class. The jobs `python` and `lint` always run (they hold the checks of
  content and specs).
- C4. A draft pull request runs no job and gets no `rust` check at all (the aggregate job does not run for a draft);
  marking it ready always runs the jobs. A unit's stage opens its pull request as a draft; the verifier's round starts on a passed
  `ap check` of the head (its record names the repository, the head and the exit; academy-platform's workflow already
  rests on that evidence for drafts) instead of the hosting service's check; the unit path marks the pull request ready
  when the verifier accepts, and the gate then waits for `rust` on that head before the merge is requested. A merged
  head still has the hosting service's check and the review, both on the same head. This aims at the 201.5 minutes of M4 that the train does not touch; its effect is
  unmeasured (section 7).
- C5. Every Actions run and job of the three repositories becomes a `check_run` of host `github` in the hourly
  measure pass, keyed by the run's id; criteria 3, 7 and 8 are then `sql_ci_flow`.
- C6. The workflow also runs for `refs/heads/train/**` (the candidates of 2.3).

The required check keeps its name `rust` (the aggregate job), so C1 to C6 change no ruleset.

### 2.6 Who may write main

Today the Admin bypass of F2 lets the host's login do anything to main. The drill (unit 3) reads, on a scratch branch
under a copy of the rules, what a direct push of a checked candidate needs. Target, after it: the ruleset of main is
split in two. Ruleset A (no bypass actor): no deletion, no force-push, the required checks `rust` and
`lead-review` by their sources. Ruleset B: the pull-request rule, with the bypass the drill shows the direct push
needs, or none. Until unit 11 applies them, a landing by push may pass through the Admin bypass of the pull-request
rule; the train has then itself verified the check and the review, and the merge object records it. The Admin bypass
ends with unit 11 (from then on `ap gate merge`, which needs `--admin`, is no fallback), which answers the user's review of 2026-12-22; `--admin` stays in no tool, and a break-glass merge
is a Lead's act under an owner's word of class `bypass_merge`, followed by `sync_trunk` and, for the install,
`past`. GitHub then holds, without the store: the exact commit on main passed `rust` and carries `lead-review`
from the App. The store holds: who asked, which review, which base, which outcome. Honest limit: the App's key and the
role train are readable and claimable by any root process of this host; the controls stop mistakes and leave a
record, they do not isolate agents from each other.

### 2.7 The Lead's waiting and the review rounds

- `ap status --wait` reads the store as it does today and also ends when a merge of the intent closes or is marked
  installed; a Lead asks for a merge and waits in the one blocking call the skill already names. Nothing goes through
  `ap orchestrate` (F5). The loop of `ap gate merge` is removed after 20 merges by the train.
- Open units of all intents whose write sets meet are listed in the brief (`sql_write_set_overlap`): the brief reads with
  the role watch, which is granted that read and the queue's; two Leads see a collision before they build (B2: run edits of the same object one at a time; M3: the overlaps sit in a few files).
- The round cap and the difference-only round exist in the unit path today (`specs/ap/unit-run.md#R21` stops at the
  third repair; a second look reads the difference with the earlier report): the plan review found revision 3's unit for
  them a repeat, and it is dropped. What the reviewers cost (section 0) stays an open point of section 6.
- One drill of 5 pull requests ready at once closes criterion 9 (unit 15).

### 2.8 Rejected

| Alternative | Why not |
| --- | --- |
| GitHub's merge queue | Its availability for a user-owned repository is not established (F7) and the user keeps the personal account; the train gives the same guarantee (B8) with the decision in the store. If GitHub's plan matrix shows the queue for user-owned public repositories, the landing by push can be replaced by it without changing the store's objects. |
| The candidate pushed to the pull request's branch, the review carried (revision 1's first strategy) | Section 8, finding 1: the carry's byte-identical diff fails on 8 of 30 clean re-levels; the head the unit, the review and GitHub expect changes under them. |
| Loose required checks | Fewer builds, but main can break after a merge (B8), and installs follow main within minutes. |
| Squash or rebase merges | The reviewed head would not be a parent of the merge: R25 and the install record rest on the second parent. |
| Batches, speculative candidates, conflict relaxation | Needed at hundreds of lands an hour (B9); here one merge a check is enough once the check takes 4 minutes (2.3). |
| A file-level rule: no machine merge when both sides changed a file | It would keep 9 of 45 merges on the old path where git merges the text cleanly; the guarded-path approval keeps the review where the policy already asks for one (B4). |
| A new object type for runs of the hosting service | One entity, one type (B6). |
| The train as an `ap orchestrate` rule | Its engine allows one effect and writes no store (F5); making it a general action runner is a larger change than one worker. |
| Self-hosted runners for the check | GitHub advises against them for public repositories (`github/docs/secure-use.md:198-200`). |

## 3. Invariants and their checks

- I1. At most one started merge a trunk, by a write to the trunk. Check: PROOF M2 and M6; a test applies two starts at
  once.
- I2. A merge starts only on the trunk's tip. Check: PROOF M2 (`base_moved`); the worker's test moves the branch
  between build and start.
- I3. Every commit the train lands passes the acceptance function, and `ap deliver` uses the same function. Check: one
  Rust function with both callers; a test over a fixture chain with an up-to-date merge, a machine merge with and
  without its checked merge object, a hand-edited merge (refused), a conflict-resolved merge (refused), and a clone
  whose local configuration sets a rename limit (same answer); `mt.py` over the real chain (63 of 63 trees).
- I4. Nothing lands without `permit_landing`, the store closes landed only a permitted merge with a passed
  check, and a machine merge only as its candidate; the close follows a read of the branch. Check: PROOF M2
  and M4; the crash-walk tests of 2.3 (killed after the start, after the candidate's push, after the landing).
- I5. A trunk is never left held: every started merge is closed by the worker that started it or by the next one, and
  `close_merge` depends on no other action. Check: the worker's tests with `merge_unit` refused after a landing,
  with a revoked review and with a hold set during the check.
- I6. A queued merge that cannot start does not block the ones behind it. Check: PROOF M3; the worker's test with a
  conflicting first merge.
- I7. No tool calls `gh pr merge --admin`. Check: a grep test over `crates/` and `content/` after unit 16.
- I8. The shard list covers every test binary once; no step of mode test reads a path of the no-test set; a draft
  pull request has no `rust` check. Check: the tests of C2 and C3; the workflow's condition on the aggregate job.
- I9. A store measure and its Git count agree within 5%. Check: `sql_merge_flow` and `sql_ci_flow` beside
  `measure.py` over the wave.

## 4. Units in order

This record and the draft requirements merge first, by their own pull request with a cross-family review. Sizes are
changed non-test lines (estimate). Units 1 to 17 are in lane objective on lifecycle-platform, 18 on academy-platform and 19
on lifecycle-corpus. The numbers are names; the order is the dependencies of the pages, given below the tables. A unit that changes a
workflow, GitHub settings or the host needs the owner's word for that act (section 6). The unit pages hold each write
set; the files a unit must change outside its own module are named here because rounds 1 and 2 found them missing.

Wave 1 (the store, the drill, the train, the checks):

| # | Unit | Class, kind | Makes usable | Lines |
| --- | --- | --- | --- | --- |
| 1 | `cml-schema` | contract, schema | work@34 as `make_v34.py` proves it (one version, with `sql_write_set_overlap` and `sql_ci_flow`); also `ontology/migrate`, `ontology/rehearsal.sh`, `ontology/README.md`, `specs/ap/roles.md`, `crates/ap/tests/roles.rs` and `status.rs` (the version), `deploy/roles.json` (role train), `content/runtime-references/ONTOLOGY-USE.md` with `content/SHA256SUMS` (every new action and view named, for the schema-use check), `map.json` | 500 |
| 2 | `cml-accept` | contract, rust | the tree test and the checked-merge test; `ap deliver accepts` (R10 and its tests); `install-etc.sh` with `test-install-etc.sh` | 350 |
| 3 | `cml-drill` | effect, config | on a scratch branch with a copy of the rules and checks posted by hand: does a checked candidate push through as a fast-forward, by which identity and with which bypass; is the pull request shown merged | 80 |
| 4 | `cml-ci-once` | contract, config | C1 and C6 | 180 |
| 5 | `cml-merge` | contract, rust | `ap merge` request, run, status, withdraw, approve; both modes; the crash walk; the deliver start after a landing; `crates/ap/src/policy.rs` reads the member `merge` with a default (the policy file itself changes in no unit of wave 1); `ap review start` records the author's family for a pull request without a unit | 600 |
| 6 | `cml-train-service` | effect, config | the worker's service and timer installed (`deploy/` with the confinement lines of R52, `deploy/deliver.json`, the service test of `crates/ap/tests/roles.rs`); the three trunks declared; first real merge by `ap merge request` | 150 |
| 7 | `cml-unit-land` | contract, rust | the unit path requests a merge and waits for its close (after the train runs on the host) | 250 |
| 8 | `cml-ci-shards` | contract, config | C2 | 250 |
| 9 | `cml-ci-inputs` | contract, config | C3 and C4's rule in the workflow | 200 |
| 10 | `cml-measure` | contract, rust | C5; `mark_merge_installed` at every deliver run; I9 read back | 400 |

Wave 2 (the branch rules, the Lead's side, the proofs):

| # | Unit | Class, kind | Makes usable | Lines |
| --- | --- | --- | --- | --- |
| 11 | `cml-rules` | effect, config | rulesets A and B applied on the three repositories; the Admin bypass removed | 60 |
| 12 | `cml-wait` | contract, rust | `ap status --wait` ends on a closed or installed merge; the Lead skill names `ap merge` | 200 |
| 13 | `cml-overlap` | contract, rust | the brief lists write sets that meet | 100 |
| 14 | `cml-unit-draft` | contract, rust | C4 in the unit path: the implementer's draft, the verifier after a passed `ap check` of the head, ready after the accept, then the gate (`crates/ap/src/unit/drive.rs`, `gate.rs`, the frames of the implementer and the verifier) | 250 |
| 15 | `cml-scale-drill` | effect, config | 5 pull requests ready at once, all installed within 30 minutes (criterion 9) | 0 |
| 16 | `cml-gate-retire` | contract, removal | `ap gate merge` removed after 20 train merges; I7 | 150 |
| 17 | `cml-rollback` | effect, config | one rehearsed rollback of `ap` from the wave's last install (criterion 11) | 0 |

Wave 3 in name, before unit 11 in order (the other two repositories, each a unit of its own repository):

| # | Unit | Class, kind | Makes usable | Lines |
| --- | --- | --- | --- | --- |
| 18 | `cml-academy` | contract, config | academy-platform: C1 and C6 in its workflow; its merges requested through the train | 120 |
| 19 | `cml-corpus` | contract, config | lifecycle-corpus: C1 and C6 in its workflow; an import gets its packet review by the policy's `import` row before the merge (M5: 0 of 6 today) | 120 |

Criteria and units: 1 and 3 by units 5 to 7 and 9; 2 and 4 by 2, 5, 6 and 10; 5 by the criteria of unit 1's
`request_merge`, for the other two repositories with units 11, 18 and 19; 6 by 1, 6 and 10, for the other two
repositories with 18 and 19; 7 by 8; 8 by 4, 9 and 14; 9 by 15; 10 by 12; 11 by 17; 12 by 11 and 16.

Order (a unit comes after the units named; two units with no path between them share no file of their write sets): 1
and 3 first; 2 and 4 after 1; 5 after 2, 3 and 4; 6 after 5; 7 after 6; 8 after 4 and 6; 9 after 8; 10 after 7; 14 after
7, 9, 10 and 13; 18 and 19 after 6; 11 after 3, 6, 18 and 19, so that no repository loses the Admin bypass before its own
workflow serves the train and its merges have a review path; 13 after 10; 12 after 5 and 13; 15 after 8, 9, 11 and 12; 16
after 7, 11, 12, 14 and 15, and after 20 merges closed landed by the train; 17 last, after every other unit.

## 5. Undo

Every unit is one pull request and is undone by its revert, with these notes. work@34 is additive (plan: 35 changes,
breaking none); the engine installs no lower version, so its undo is the tools not using it. The train service stops
with `systemctl disable --now`; while it is stopped the paths of F1 merge as before (the gate's loop until
unit 11 removes the bypass it needs, the unit path's own merge until unit 7). A workflow
change is undone by its revert; the rulesets by the saved file of `github/apply --undo-dir`. Past unit 16 the old
loop returns only by reverting it. If the drill shows that no identity the owner accepts can push a checked candidate,
unit 5 lands mode `up_to_date` only, a moved base keeps today's re-level through `ap gate merge`, and the design
returns to its owner with the drill's record. If queued seconds grow past the check's time at the target rate, the
next step is two candidates checked at once (the second built on the first), not a wider batch.

## 6. Open points only the user can decide (deferred to the end of the work unless urgent)

1. The typed acceptance of the schema proposal (work@34) before unit 1's pull request is made ready, in the form of
   the skill ontology-engineering; the proposal is in the Lead's closing report.
2. The owner's word for each High act of the execution wave, asked by the execution Lead at the act: the drill's
   scratch ruleset (unit 3), the workflow changes (4, 8, 9), the train service on the host (6), the rulesets (11), the
   rollback rehearsal (17). The schema install is `ap deliver`'s and needs none.
3. The review of the Admin bypass on 2026-12-22: this design's answer is to remove it with unit 11.
4. Whether the Lead's App gets `contents: write` (and `workflows: write` for a pull request that changes a
   workflow), a change in the App's settings in the browser: only if the drill shows the push must be the App's.
5. The page to add to the corpus: GitHub's availability of the pull request merge queue by plan and owner type (F7).
6. Three of W0's re-levels were conflicts resolved by hand, and three merges of W0 were machine merges made under
   `--admin` with no check on the merged tree (M3): the user may want those six looked at.

## 7. Least sure of

1. GitHub's behaviour for a direct push of a checked merge candidate under a pull-request rule (B8 gives two sentences
   that point both ways), and which identity pushes. Unit 3 decides before unit 5 builds on it.
2. `git merge-tree` as the definition of the machine merge: it reproduces the tree of 63 of 63 merges and 30 of 30
   clean re-levels of W0 on git 2.43. The pinned settings of 2.4 are the known ones; an attribute file in the tree that
   names a merge driver is not pinned. The test of I3 runs on the PC and on the runner.
3. Criterion 3 (superseded CI at most 10%): 201.5 of the 283.5 minutes come from fix commits, and C4's effect is
   unmeasured. The honest forecast is 45% to about 30% by the train alone (estimate).
4. The accepted risk of a clean text merge whose two sides interact in one file: the candidate's check is the control,
   and guarded paths add a Lead's read. A semantic clash outside guarded paths that tests miss would land.
5. The moment between `permit_landing` and the landing is not zero: a hold set in those milliseconds lands.
6. The shard estimate of C2, whether four compiles cost more runner minutes than they save wall time, and whether
   the run every fifth day and the exemptions of C1 keep the caches warm.
7. Unit 7 touches `crates/ap/src/unit/drive.rs`, the most guarded file of the pipeline that builds this design: the
   wave's units merge by the old path until unit 6 has landed a real merge through the train.
8. The worker's order was attacked twice and repaired twice; its tests (I4 to I6) are where a third fault would show.
   The page of unit 5 names each event order of section 8 as a test.

## 8. The attack of revision 1 and its answers

Reviewer of another model family, one pass, `<task>/design-review/a1.md`; verdict repair. Each finding and what
revision 2 does:

| # | Finding (tag) | Answer |
| --- | --- | --- |
| 1 | The first strategy (candidate on the pull request's branch) breaks the carry rule for 8 of 30 clean re-levels, the parent order, the head of the unit and of GitHub, the grants of train; mode up_to_date posts no `lead-review` (blocking) | Strategy dropped: one landing a mode, no change of a pull request's branch (2.3); `lead-review` is posted before the merge in mode up_to_date; the drill moves to the head of wave 1 |
| 2 | A landed merge whose `merge_unit` is refused leaves the trunk held for ever; a revoked review or a hold after the start still lands; a restart pushes a second candidate (blocking) | `close_merge` stands alone and `merge_unit` follows it; `permit_landing` reads review, holds and unit again before the landing; the candidate commit is deterministic and recorded (2.2, 2.3, I4, I5; PROOF M4) |
| 3 | A draft pull request gets a green `rust`, and marking it ready then skips every job (blocking) | The aggregate job does not run for a draft, so no check exists; ready runs the jobs (C4, `specs/ap/ci.md` R4, R5) |
| 4 | The input map of the job test misses what only `./check test` runs (5 of the 15 merges) (blocking) | No map of inputs: the job is skipped only for a named no-test set, and everything else runs it (C3) |
| 5 | A stage could set the approval of an overlap; the reason was dropped (blocking) | The approval and its reason are admitted from the role lead only, by a criterion; refuse records the overlap (PROOF M1, M3) |
| 6 | The candidate schema broke `specs/ap/roles.md` R2, the schema-use check, the migrate step and three version assertions (blocking) | The Lead holds every grant and a criterion keeps the train's actions to the train; train stands with the service roles; unit 1's write set names every file (section 4) |
| 7 | The merge-tree could be changed by local configuration; a machine merge under `--admin` passed without a check; `ap deliver accepts` contradicted R10 (blocking) | Every setting pinned on the command line in `ap`'s own clone; a machine merge needs the store's checked merge; R10 gains the form (2.4, `specs/ap/deliver.md` R75) |
| 8 | `start_merge` wrote the merge, not the trunk, against B2 (major) | It writes `trunk.active_merge` (2.2) |
| 9 | Skipping every push run on main starves the caches (major) | C1's exemptions and a run by schedule (every fifth day since round 2) |
| 10 | The shards duplicated `./check test` in the workflow (major) | `./check test --shard`, one implementation (C2) |
| 11 | Criteria 6, 9 and 10 reached by no unit; runs and jobs summed twice; superseded could not change (major) | `sql_merge_flow` by repository with re-levels, `sql_ci_flow` with run or job and the superseded head by a join, installs of the three repositories, the scale drill (unit 15), unit 12 on installed (2.2, 2.4, 2.7) |
| 12 | Units missed files, a second schema version, an App permission; small guardrails (major) | Section 4 and the unit pages; one schema version; section 6 point 4; the trunk is declared once, a close takes its own outcomes, the queue orders by key within a second |
| 13 | Facts: the push runs, 28 test binaries, the branch prefixes; text types; the review of another pull request (minor) | Section 0 corrected; required texts are nonempty; the review's pull request is a criterion; the proposal form goes to the user (section 6 point 1) |

Round 2, the same reviewer, `<task>/design-review/a2.md`; verdict repair. Of round 1's findings it judged 1 dropped,
2, 3, 5, 7, 8, 9, 10 and 13 repaired, and 4, 6, 11 and 12 open in part. Its new findings and what revision 3 does:

| # | Finding (tag) | Answer |
| --- | --- | --- |
| 1 | A merge of the head outside the train before the permit left the trunk held; the store closed landed any commit, with any check; a landing was lost when another commit followed; a head could land twice (blocking) | A never-permitted merge closes base_moved; landed needs a passed check and, for a machine merge, the candidate; the landing is looked for on the line from base to tip; a landed head is refused again, and a head the tip holds is refused (2.2, 2.3; PROOF M2) |
| 2 | The one acceptance function asked the train for a checked merge that cannot exist yet; `ap deliver accepts` did not fit `install-etc.sh`; a break-glass machine merge at the tip could not install (blocking) | The tree test is the one function; the checked merge is asked only after the landing, by deliver and the script; the command takes a clone; a break-glass tip waits for the next merge, as a differing tree does today (2.4) |
| 3 | Four files of the no-test set are read by tests (blocking) | The set is narrowed to what round 2 verified; every other README runs the job (C3) |
| 4 | Marking a draft ready twice contradicted the aggregate's rule (blocking) | Ready always runs the jobs (C4) |
| 5 | The unit path was switched before the train ran on the host (blocking) | Units 6 and 7 swapped |
| 6 | Merges of the other two repositories were never marked installed; no unit for them; a review without recorded families passed (blocking) | Marking at every run, with or without an install object; units 18 and 19; both families required, and `ap review start` records the author's (2.2, 2.4, section 4) |
| 7 | The train's functions unsorted; `sql_waste` counted a run and its jobs; unit 1's files (blocking) | Sorted; a run of the hosting service counts once (PROOF M7b); section 4 names the files |
| 8 | Two merges could share a candidate; a restart could build another (major) | The trailer, the recorded branch name, no signature, the comparison at a restart (2.3) |
| 9 | The weekly run met the caches' seven days; one cache key for four shards; a run without a base (major) | Every fifth day; a key a shard; no base runs the job (C1, C3) |
| 10 | The start did not read review and unit; the request missed two of `merge_unit`'s criteria; `lead-review` stayed green after a refusal (major) | Both read at the start; the two criteria mirrored; failure posted on a close that did not land (2.2, 2.3) |
| 11 | The rollback before the last install; the deliver start too late; the fallback after unit 11; who withdraws (minor) | Unit order; the start in unit 5; section 5; the requester or the Lead (PROOF M5) |

The plan review, round 1 (another model family, the units as pages of the store against revision 3); verdict repair:

| # | Finding (kind) | Answer |
| --- | --- | --- |
| 1 | No unit for the other two repositories, so two criteria of the intent are unreached there (unreached_criterion) | Units 18 and 19 have pages |
| 2 | The rulesets of unit 11 reach repositories whose workflow does not serve the train (unguarded_effect) | 11 comes after 18 and 19 |
| 3 | The draft of C4 contradicts the gate before the verifier, and its unit could not change the frames (conflict) | C4 says what the verifier starts on; unit 14 builds the unit path; unit 9 keeps the workflow |
| 4 | The brief reads as watch, which had no grant for the overlaps (conflict) | watch is granted the two reads (PROOF M9) |
| 5 | Units with no order between them shared files (dependency) | The order above; write sets completed |
| 6 | The scale drill did not wait for the faster checks (dependency) | 15 after 8 and 9 |
| 7 | The rollback could run before the wave's last install (dependency) | 17 after every other unit |
