# DESIGN: a unit reaches merged without a stop it did not cause (unit-pipeline-trust)

Design Lead: Fable, session 6c6bcf42, 2026-12-11, named by request act-rq-64be95bd. Intent `unit-pipeline-trust`,
drafted on 2026-12-11 and confirmed by request act-rq-c249cf7c (11:37Z). Entry mode: design_first. Tier: High (guarded
paths of `ap`, the schema, policy). Revision 4: section 9 answers a second evaluation and holds wherever it differs
from an earlier section. Revision 3: the user's decisions of the interview rounds 7 to 9 (12:33Z to 13:03Z)
are in sections 2.9 to 2.12 and 6. Revision 2 followed one adversarial evaluation by a reviewer of another model family
(gemini-4-carbon-high, verdict unsound: 6 blocking, 1 major and 1 minor finding on this intent; section 8 answers
each, and every finding acted on was first verified in the code). Execution is a later wave of an Opus Lead in
a session of its own (request act-rq-e9457fa6). Corpus pinned by `ci/corpus-pin.txt`. Palantir's documentation decides
method; a talk says what a team did and decides nothing. (inferred) marks the design Lead's reasoning, (estimate) a
number not yet measured. The second wave of the merge train is not designed again here: it follows
`docs/designs/cicd-merge-lifecycle.md`, revision 4.

## 0. Verified facts (read 2026-12-11 between 11:02Z and 11:48Z; lifecycle-platform c8209510, store work@38)

Window: units merged from 2026-11-27 to 2026-12-11, 257 units. Sources: `ap status --indicators`, the store's
`unit`, `review` and `run` objects read in bulk, `ont fn cost`, `flow`, `sql_waste`, `sql_ci_flow`,
`sql_merge_flow`, the review reports under the policy's review directory.

Stops:

- M1. 116 stops on 86 units, 0.45 a merged unit: `no_pull_request` 35, `check_failed` 31,
  `cited_requirement_changed` 9, `acceptance_failed` 8, `repair_refused` 8, `stage_refused` 5, `lead_rejected` 5,
  `secret_in_diff` 3, `head_not_seen` 3, `repair_limit` 2, six others once each. On 2026-12-11: 14 stops over 25
  merged units, 9 of them `check_failed`.
- M2. `no_pull_request` is not one cause. It stores the first bytes of the implementer's answer
  (`specs/ap/unit-run.md` R11; `crates/ap/src/unit/drive.rs` line 2407). Of the 25 units whose last stop it is,
  12 answers name `page_cannot_hold`, 7 say the repository's check did not pass before a push, 2 ended in a timeout,
  2 failed, 2 say something else. A page defect and a failing check are recorded as the same free text.
- M3. A failed local check stops the unit at once: `local_check` runs `ap check` once and stops `check_failed` with
  the tail of the output (`drive.rs` lines 2605 to 2632). A failed required check of the hosting service is sent back
  to the implementer as a repair (`specs/ap/unit-run.md` R17). No rule runs a check again or on the base.
- M4. No record says whether a stop's cause lies in the unit's diff. The share outside the diff is at most 0.34 a
  merged unit (every cause of M1 but `acceptance_failed`, `repair_refused`, `repair_limit`, `lead_rejected`,
  `secret_in_diff`, `path_outside_write_set`, `diff_unread`), and by M2 part of that is a defect of the page.

Looks:

- M5. 736 page looks and 340 plan looks against 458 packet reviews: 2.59, 1.32 and 1.44 a merged unit. At list
  price: page USD 602.93, plan 199.45, packet 302.06. 56 of 239 units had more than 3 page looks (most: 12).
- M6. Looks grow with the page. Units by the size of their page text, in four equal groups: up to 3,504 characters
  2.07 looks (6 of 59 over 3); to 5,927: 2.72 (12 of 60); to 14,427: 2.87 (14 of 60); above: 3.45 (24 of 60, mean
  estimate 756 lines, mean 14.2 acceptance checks). Correlation of the logarithm of size with looks: 0.30.
- M7. What a look blocks on. In the 104 page reports of verdict repair closed since 2026-12-08, the blocking lines
  are labelled `contradiction` 107 times, `unbuildable` 21, `check` 8; `decision needed` stands in most
  contradictions: the page holds a decision the design did not make, or two of its points disagree.
- M8. `ready` asks an accepting page look of every unit of class `contract` or `effect`
  (`specs/ap/unit.md` R21; `crates/ap/src/unit/object.rs` lines 1491 to 1494). A risk tier exists in code
  (`crates/ap/src/unit/risk.rs`, `classify`: High for kinds schema, engine, security, deploy, class effect, or a
  write set that meets the policy's guarded patterns) and is used only to choose which drafts get a page writer
  (`crates/ap/src/work.rs` line 904). Of the merged units with a look, 174 contract units were guarded (2.79 looks
  each) and 55 were not (2.85 each).
- M9. The cap of three looks is passed by `again` with any reason (`specs/ap/unit-review.md` R34).
- M10. The plan digest covers the line `Depends on:`, so a changed dependency key makes a plan look stale
  (`specs/ap/unit.md` R52). `cited_requirement_changed` compares the whole text after the colon of a requirement,
  its `Tests:` sentence included (R63).

Preflight and checks:

- M11. `ready` does not judge the policy's accounts (`specs/ap/unit.md` R22); `account_not_mapped` is raised by the
  run (`drive.rs` line 1111) and `unknown_trunk` at the merge (`crates/ap/src/merge.rs` line 108).
- M12. `sql_write_set_overlap` compares units by state only; it does not read the status of their intents
  (`ontology/work.schema.json`). At 11:02Z all 5 of its rows named a unit of a retired intent.
- M13. A check that cannot run is a declared skip, and a head that changes a path a skip row covers is guarded, so
  the Lead runs what it owes before the approval (`specs/ap/unit-run.md` R49; `specs/ap/check.md` R22, R32). On this
  host the citation check
  runs: 135 citations in 43 files at 11:46Z, the corpus is a Git checkout that holds the pin. It skips where the
  corpus is absent, with the row `citations-corpus` owed to this host. Whether the owed row ran for a given head is
  not shown on the unit: unmeasured.

What the evaluation found in the code (each verified on 2026-12-11 at 12:18Z):

- M15. The store itself asks the page look: the action `ready_unit` of `ontology/work.schema.json` carries the
  criterion `page_not_reviewed` for every unit of class contract or effect. A change of `ap` alone cannot lift it.
- M16. `ap check` refuses a directory whose remote `origin` is no GitHub address (`crates/ap/src/check.rs` line
  678, `origin_not_github`), and the throwaway copy `ready` makes removes `origin`
  (`crates/ap/src/unit/object.rs` lines 1863 to 1869).
- M17. A unit run acts with the role `dispatch` (`specs/ap/unit-run.md` R1), which the schema grants
  `open_finding` and neither `see_finding_again` nor `reopen_finding`.
- M18. The risk tier is not safe to lean on. Three of its four High kinds (`engine`, `security`, `deploy`) are no
  value of `unit_kind`; a change of at most 300 lines under `specs/` is Low; the classifier itself, the secret scan,
  `ready`, the review, the merge, the gate and the policy reader are not in the policy's guarded patterns, and the
  policy lets the verifier approve an unguarded contract unit. Reach of a look asked of High units only, over the
  239 merged units with a look: with today's patterns 67 units and 183 of 664 looks are not High; with the patterns
  widened by `specs/**`, `crates/ap/src/unit/**` and the five control files, 12 units and 36 looks (5.4%).
- M19. `specs/ap/unit-run.md` R3 lists the members of the policy's `units` as a closed set: a new member is
  `policy_invalid` until R3 names it.
- M20. Where looks could fall, estimated from the window: 149 of the 664 page looks are a fourth or later look of
  their unit (0.62 a unit); the largest quarter of pages would save 0.18 a unit at the second quarter's rate; six
  intents account for 189 of 340 plan looks, one of them for 73.

The merge train's first wave (2026-12-10, 21 merges, from the criteria of cicd-merge-lifecycle):

- M14. Merge to install p50 2.4 min, p90 40.8, 5 over 30 min; head to merged p50 8.5 min; 0.67 re-levels a merge;
  2.86 Lead waits a merge; academy-platform 0 of 7 merges through the train and 7 bypass pushes; 26.8% of
  pull-request check minutes on superseded heads.

User decisions:

- U1. The bottleneck is reliability, not concurrency (act-rq-ed4a95f8). U2. The loss that hurts most is Lead and
  user attention; success is stops not caused by the unit's own diff, target 0.1 a merged unit; a test that fails
  without the unit touching it is quarantined with a finding once a rerun passes, and the unit goes on; plan and
  design re-reviews are skipped by rule when only `depends_on` or `depends_delivered` change; slots stay 4 until
  author stages run on the PC (act-rq-76d6461f).
- U3. One follow-up intent; cicd-merge-lifecycle is retired into it (act-rq-64be95bd). U4. The card is confirmed
  with the targets 1.5 document looks a merged unit and a first page look that accepts for 70% of units
  (act-rq-c249cf7c). U5. Design and first pages by the Fable Lead, an adversarial evaluation by another model
  family, execution by an Opus Lead (act-rq-e9457fa6).

Departures: design, plan and first pages are the Fable Lead's and the first real runs are the execution Lead's
(U5). Criterion 3 was written with the baseline "the citation check passes unchecked on this host"; M13
corrects it for this host. Criterion 1 speaks of the unit's own diff; M2 shows a third place a cause can lie, the
page, and section 2.1 counts it apart.

## 1. Use

First user: the Lead of the next execution wave on lifecycle-platform. The real run that proves use: that wave's
`ap status --indicators` and `ont fn flow`, read against M1 and M5, after the units of wave 1 are installed and
`units.check_rerun` is 1. The Academy Leads follow when academy-platform merges through the train.

## 2. Decision

Trust in a unit comes from what can be verified about it, and what is deterministic is taken out of the agent's
hands: the talk on the Agent Stack names trust as the bottleneck and puts logic that must happen before the agent
runs into configuration, not into the prompt (palantir/talks/devcon7/devcon7-02-ZZEv9ZwtVXw.md:67 and :99-103, a
talk). The documentation says the same of the record: typed context items and a session's event history are what
make an agent's work inspectable (palantir/docs/foundry/aip/agent-stack.md:19-21). A static check does not replace
a review of meaning; this design removes no review (section 2.7).

2.1 Every stop says where its cause lies. A stop gets a member `scope` in its detail: `diff`, `page`, `base`,
`flaky` or `platform`, set by the run from evidence, never by an agent's judgement. Criterion 1 counts every scope
but `diff`: a page that cannot hold wakes the Lead as a flaky test does, so `page` is in the count and is also
shown apart.

- A failed local check is run once more on the same head. When the first output holds lines that end `FAILED` and
  the rerun passes, the scope is `flaky`: the run opens the finding `flaky-check-<12 hex>-<unit>` (the hash of the
  repository's name and those lines, sorted, with temporary paths and numbers of time removed) and the unit goes on
  (U2); the verifier's text names the tests that failed once. The key holds the unit, so the run needs
  `open_finding` alone (M17): a key that exists already is the second quarantine of the same tests on the same
  unit, and stops it `check_failed`, scope `flaky`. A first output without such lines is never quarantined.
- When the rerun fails, the check is run on the base, in a throwaway copy made as `ready` makes one but with
  `origin` kept at the repository's address (M16); nothing is fetched or pushed from it. It fails there: the unit
  stops `base_check_failed`, scope `base`, no repair is counted, and the finding
  `base-check-failed-<12 hex of the repository and the base commit>` is opened once (a key that exists is left).
  It passes there: `check_failed`, scope `diff`.
- An implementer that cannot hold a rule of its page ends with a first line `Stop: page_cannot_hold: <point>`; the
  run stops the unit `page_cannot_hold`, scope `page`, instead of `no_pull_request`.
- The other causes take their scope from a fixed table (`cited_requirement_changed`, `stage_refused`,
  `head_not_seen`, `fetch_failed`, `push_failed`: `platform`; `acceptance_failed`, `secret_in_diff`: `diff`).

2.2 The cap of looks holds, for pages and for plans. A fourth look of one subject needs, beside `again`, a plan
digest that changed since the third look or the key of a user's request routed to the unit's intent; else
`review_round_cap`. By M20 this is the largest measured lever: 0.62 page looks a unit and more than half of the plan
looks lie past the third round. A subject stopped by the cap goes back to design, as the Lead's instructions say.

2.3 A page that is too large is split before it is reviewed. `add` and `amend` refuse `page_over_budget` when the
contract fields pass 6,000 bytes, the acceptance checks pass 6 or the estimate passes 600 lines.

2.4 Bookkeeping does not ask for a look (U2). An amendment that changes only `depends_on` keeps the stored plan
digest; a requirement's wording is compared without its `Tests:` sentence.

2.5 `ready` refuses what the run would refuse: a tier whose runtime and model the policy's `accounts` do not
map (`account_not_mapped`), a repository without a declared trunk (`unknown_trunk`), and a write set that meets
that of an open unit of another open intent (`write_set_overlap`, passed only with a member that names the reason).
`sql_write_set_overlap` reads open intents only: a change of the schema's function text, proposed in the form of the
skill ontology-engineering.

2.6 A check that cannot check (criterion 3). The declared skip and the guarded head of M13 are the mechanism, and
they exist. What is missing is the proof on the unit: one later unit makes `ap status <unit>` show the skip rows a
head owed and where each ran, and adds the test that a head owing the row `citations-corpus` is not approved before
that row ran on its host.

2.7 Not built: a look asked of High units only. Revision 1 proposed it; the evaluation showed that the store asks
the look itself (M15), that the tier misses the paths that decide trust (M18), and that once those paths are
guarded the rule frees 5.4% of the looks. The repair of the tier stays a unit of its own, because the page writer's
dispatch reads it: valid kinds only, and the control paths of M18 guarded in the tracked policy
(`host/etc/agent-platform/policy.json`), which also puts those units under the Lead's approval.

2.8 The eight criteria carried from cicd-merge-lifecycle keep their design. Its units not yet built are added by
the execution Lead from that record: the other two repositories on the train, re-levels made by the train and not
by the unit's branch, one wait a merge, the install bound, hosted checks cancelled on a superseded head, no bypass.

Rejected: no page look for any unit; a look by tier (2.7); a model that lints pages (a bottlenecked workflow is not
repaired with itself); more slots (U1); leaving `page_cannot_hold` out of criterion 1's count; quarantining a
failure whose failing tests cannot be named.

Non-goals: where author stages run (pc-first-placement); rules that wake a Lead (lead-event-driven-ops).

Ontology: "stop a unit" gains data (the scope) and uses an action the run's role already has. "Make a unit ready"
gains logic in later units (the budget, the preflight). Schema changes: the function text of 2.5, and none in wave 1.

2.9 The Lead's brake (decided in round 9). `ap unit reject` is refused on a unit whose approved head equals its
head (`specs/ap/unit-run.md` R34), so after an approval by the policy (R47) the only brake is a hold, and the lift
of a hold needs the owner's word: 8 holds in 14 days, one unit still waiting on 2026-12-11. Decision: `reject`
clears an approval whose `approved_by` is `policy` while no merge of that head is queued or landed; an approval the
Lead gave stays as R34 says. A hold on a unit stops its landing only: the run reads a moved head under the hold,
runs its verifier round, and the accepted head waits for the lift. Palantir's method is the same shape: a protected
resource changes only through an approval whose policy its project sets
(palantir/docs/foundry/global-branching/resource-protection-and-approval-policies.md:34); that a reviewer can
withdraw before the merge is the design Lead's reading (inferred).

2.10 Private values (decided in round 9). Facts: a unit page's part `For` gives the intent's outcome and first user
to the implementer and the verifier; the run posts the whole report of a closed round as one comment on the pull
request (`specs/ap/unit-run.md` R43); real values reached a public repository three times. Decision, four parts
in this order. (a) Schema: an intent can be marked private and holds a list of private values, each with a label;
the values are read by the roles `lead` and `dispatch` only and are in no view, proposed in the form of the skill
ontology-engineering. A marking is a mandatory control on who reads the data
(palantir/docs/foundry/object-link-types/mandatory-control-properties.md:62). (b) `ap unit page` prints the texts
of a marked intent with each value replaced by its label, for every role. (c) The unit run scans the diff of a
head, after its secret scan, for the values and stops with a cause of its own whose detail names the label and the
line, never the value; it scans a report before it posts it; on a public repository the comment is the verdict,
the count of blocking lines by kind and the report's place on the host, never its body. (d) A unit of a marked
intent in a public repository is never approved by the policy. The values are never in Git, in a finding, in a log
line or in a stop's detail.

2.11 Academy fixes (decided in round 9). Fact: of 40 pull requests merged into academy-platform from 2026-12-08, 34
belong to no unit, and none of that repository's 100 units is of the lane `small`: that work is outside the looks,
the approvals, the cost a merged unit and the scan of 2.10. Decision: the instructions say that a revertible fix
there is a unit of the lane `small`; a direct pull request is for an urgent fix during a lesson only, and the Lead
opens an incident finding that names it afterwards. One store function matches merged pull requests against
`unit.branch` and `unit.pull_request` and is the check of the criterion. Rejected: a required status that refuses
a pull request without a unit, because it would block the urgent path.

2.12 Execution while other families are short (decided in round 8: `routing.cross_family` stays true). The policy
admits a same-family verifier while every other family reads under `quota_routing.min_remaining_percent`
(`crates/ap/src/unit/routing.rs:371-379`, `specs/ap/routing.md` R5, `specs/ap/policy.md` R22): 31 packet reviews were
admitted so on
2026-12-11, and all 72 page and plan looks of that day ran on Anthropic models. When another family has quota
again, a unit whose implementer and verifier are both `claude` waits `verifier same family` until the Lead amends
its verifier tier, which is outside the page's digest.

## 3. Invariants, each with its check

- I1. Every stop of a unit run holds exactly one `scope` of the five. Check: a test a cause of the table, and a
  test that an unknown cause is `platform`.
- I2. A unit is never stopped `check_failed` with scope `diff` unless the same check passed on its base, and never
  `base_check_failed` unless `ap check` ran on the base copy and failed there. Check: three tests of the fake
  system, and one test that calls the real `check::worktree` on a copy made by the new function (it must find the
  repository, M16).
- I3. With `units.check_rerun` absent or 0, a failed local check stops as today. Check: the existing tests of R17
  pass unchanged.
- I4. A quarantine is visible and bounded: one finding a unit and a set of tests; the second stops the unit; an
  output without named tests is never quarantined. Check: one test each, reading the applied action.
- I5. No rule of this design skips a review: page looks, plan looks, packet reviews and the Lead's approval of a
  guarded head stay where they are. Check: the tests of `ready`, of the verifier round and of the merge clearance
  pass unchanged.
- I6. The run applies no action its role lacks. Check: the tests run against the roles of the tracked schema, and a
  test fails if the run applies `see_finding_again`.

Crash walk of 2.1. Killed during the rerun: the resume finds no passed check for the head and runs the local check
again. Killed after the finding and before the unit goes on: the resume's rerun passes or fails anew; if it fails
with the same tests the key exists and the unit stops `flaky`, which the Lead reads as one flake and one crash.
Killed during the base check: the resume repeats it and removes the earlier copy by its name.

## 4. Pull requests in order

Wave 1 (pages written; lifecycle-platform), in this order, one after the other:

1. `upt-rules-spec`: draft requirements for 2.1's check rerun, base check and scope, the policy member
   `units.check_rerun` as a requirement of its own, and R3's list of members; about 60 lines.
2. `upt-check-rerun`: 2.1 for the local check in the unit run; about 380 lines (guarded path: the Lead approves).

Then, objectives only, added by the execution Lead with their pages, each after the one before it has merged where
they share a file: `upt-stop-scope` (the typed `page_cannot_hold`, the table, the scope in
`ap status --indicators`; the measure of criterion 1), `upt-again-cap` (2.2), `upt-page-budget` (2.3),
`upt-bookkeeping` (2.4), `upt-ready-preflight` and `upt-overlap-open-intents` (2.5), `upt-skip-proof` (2.6),
`upt-tier-repair` (2.7; its page is written, section 6 point 2), the train's units of 2.8,
`upt-reject-policy-approval` and `upt-hold-lands-only` (2.9), `upt-private-schema`, `upt-private-mask`,
`upt-private-scan` and `upt-approval-private` (2.10, in that order), `upt-small-lane-academy` and
`upt-pull-request-unit-measure` (2.11).

## 5. Undo

The rerun has a policy member (`units.check_rerun`, 1 or 0); 0 restores today's stop without a deploy. Each pull
request reverts alone. A finding opened by a quarantine is dismissed by the Lead.

## 6. Points the user decided on 2026-12-11T12:33Z (recommended defaults taken), and what stays open

1. Criterion 2's target (decided: the default). The measured levers (2.2, 2.3, 2.4) are estimated to bring document
   looks from 3.91 to
   about 2.4 a merged unit, not to 1.5, and most blocking lines of a look are contradictions of meaning that no
   check of form removes (M7). Default: keep 1.5 as the target, judge the first wave against 2.4, and decide after
   it whether pages should carry fewer decisions (a change of how pages are written).
2. The control paths of M18 into the guarded patterns of the tracked policy (decided: yes, unit `upt-tier-repair`).
   Read narrowly, by measurement after the decision: the code that decides readiness, review, approval, merge and
   policy, and the twelve specs that state those rules, not `specs/**` as a whole. Over the 257 units merged from
   2026-11-27, 170 meet a guarded pattern today, 192 with the narrow set and 225 with `specs/**`; of the 55 the
   policy approved, the narrow set moves 14 to the Lead's approval and `specs/**` would move 41. Lead attention is
   the loss the user ranked first, so the narrow set is built and `specs/**` is not.
3. Units of a public repository whose intent carries private data: the Lead's approval instead of the policy's
   (SEED B14; 38 of 55 policy-approved contract units of the window were in a public repository). Decided: yes. It
   is not in `upt-tier-repair`: the run cannot tell today that an intent holds private data, and how an intent
   marks it is a question of the interview on B14. Its unit follows that answer.

4. Round 9 (13:03Z), all defaults taken: the Lead's brake and the hold that stops the landing only (2.9); the
   private marking, the masked page, the scan and the digest (2.10); Academy fixes through the lane `small` (2.11).
   Round 8 (12:58Z): `routing.cross_family` stays true (2.12).

## 7. Least sure of

- 2.9: what a hold of each effect stops today is read by the page of `upt-hold-lands-only` before it changes it.
- 2.10: the scan matches exact values; a paraphrase or a reformatted number passes it.

- Whether a rerun that passes means a flaky test: a failure caused by the diff that depends on load is let through
  once. The finding names the tests, the verifier is told, and the second time stops the unit; that is a bound, not
  a proof.
- `ap check` on a copy with shared objects, on the PC: the copy is pushed to the check host as a worktree is, and
  that path is tried only by the real run. The first base check of the wave is read by the Lead.
- The cost of the rerun and the base check: a full check takes 441 s at the median on the PC, so a real failure
  costs up to two more checks before it stops (estimate: 31 local failures in 14 days, at most 7.6 more hours).
- Whether implementers of every runtime keep the first-line form of 2.1; a stage that does not is counted
  `no_pull_request`, scope `platform`, as today.
- Whether the cap (2.2) lowers work or moves it: a subject that stops at three looks costs a redesign.

## 8. The evaluation of revision 1 and what changed

Reviewer: gemini-4-carbon-high through `ap run`, 2026-12-11, with a rubric it derived from the corpus; verdict
unsound. Its report is kept with the host's review reports as `fable-e2e-carbon-20261211.md`.

- Blocking, the store asks the page look (M15): verified. The look by tier is withdrawn (2.7).
- Blocking, the base copy has no `origin` (M16): verified. The copy keeps `origin`; I2 gains a test on the real
  code.
- Blocking, the run's role cannot see a finding again (M17): verified. The key holds the unit; `open_finding` alone.
- Blocking, the tier is unsafe and a rule for public repositories would make it empty (M18): verified by the reach
  measured here. Withdrawn with 2.7; the tier's repair is its own unit and an open point.
- Blocking, the two code units of wave 1 shared five files and one draft requirement (M19): verified. One code
  unit remains in wave 1 and the order is serial.
- Blocking, the quarantine: partly taken. Named tests only, a normalised key, the verifier told, the second time
  stops. The rule that a passing rerun lets the unit go on is the user's (U2) and stays.
- Major, criterion 1 counted without `page`, and criterion 3 without a unit: taken (2.1, 2.6). The targets of
  criterion 2: an open point (section 6).
- Minor, line ranges of the pages: corrected on the pages.
- Not taken: four "wrong facts" the report quoted from this record do not stand in it (timers of a README, counts of
  schema types, files of `host/`, a line range of the review code); they were checked against revision 1's text.

## 9. Revision 4: the second evaluation and what changed

Reviewer: gemini-4-carbon-high through `ap run`, 2026-12-11T13:07Z to 13:30Z, on revision 3, the six pages and the
handover; verdict unsound (8 blocking, 5 major, 1 minor over both intents). Its report is kept with the host's review
reports as `fable-e2e-carbon-20261211b.md`. Every point below was verified in the code or the store before it was
taken.

- 9.1 The check rerun (2.1). A failed test is named by a line of Cargo's form `test <name> ... FAILED` or by a line
  of Python's unittest that begins `FAIL: ` or `ERROR: `; a shell test names none and is never quarantined. The base
  check runs in a copy that is kept, `<units.directory>/_base/<repository>`, under a lock: the check host keys its
  caches on the tree's path (`crates/ap/src/check/pc.sh`), so a new path each time would be a cold build each time.
  An exit of `ap check` that is a refusal or a failed build of the engine is no test result: the unit stops
  `check_failed` with scope platform. Known and kept, by the user's decision that the unit goes on: a rerun that
  passes leaves a passed check for the head; the verifier is told the tests' names.
- 9.2 `upt-tier-repair` is a unit of wave 1 and serves a criterion of its own (control paths are never approved by
  the policy). Its set is 40 patterns: the 23 of section 6 and the code of routing, quota admission (which decides
  when a same-family verifier is admitted), the orchestrator, delivery plans, the client, the host's ports, the watch
  and the entry points, with seven more specs. Of the 55 units the policy approved in 14 days, 9 met a guarded pattern
  already, 13 more would with this set, 38 with `specs/**` and `crates/ap/src/**`. The width is the user's to choose
  (section 6 said `specs`; the narrowing was the design Lead's): question 4 of the intent. The unit also changes the
  one test outside `risk.rs` that gives a unit the kind `security` (`crates/ap/tests/work.rs`).
- 9.3 The brake (2.9) needs the schema first. No action of the store clears `approved_head` or `approved_by`, and
  `held` is a criterion of `start_unit`, `resume_unit` and `reopen_unit`. A unit `upt-brake-schema` (kind schema, in
  the proposal form of the skill ontology-engineering, with `ont schema plan` and the rehearsal) comes before
  `upt-reject-policy-approval` and `upt-hold-lands-only`.
- 9.4 Private values (2.10) are a direction, not yet a design. What the evaluation showed and the next design pass
  starts from: a read grant of the engine is for a whole object type and every caller may read `intent`, so the values
  need a type of their own and intent texts hold labels only; every renderer of intent text masks (the unit page, the
  plan text, status, the intent's own show); the scan of a head runs after the author pushed it
  (`specs/ap/unit-run.md` R44), so a value must be stopped before the branch leaves the host, and the title and body
  of a pull request are scanned too. Until it is built, the Lead of an Academy intent keeps real values out of intent
  text, criteria and pages by hand; two criteria held such values on 2026-12-11.
- 9.5 Routing (2.12). The admission of a unit's verifier is `specs/ap/routing.md` R5 and `specs/ap/policy.md` R22.
  A tier amended on a `ready` unit returns it to `draft`: the Lead reads the quota and sets the tiers before `ready`.
- 9.6 The outcome's second clause says typed checks verify what a document look verifies; this design removes no
  look (2.2). The clause is the user's to reword; asked at the handover.
- 9.7 Criterion 3 allows a skip that is listed in its record. `upt-skip-proof` builds the listing on the unit and the
  test that a head is not approved before an owed row ran; it adds no new declared skip.
- 9.8 Order at the handover: the page look of a dependent unit comes after its spec unit merged and its `specs` were
  amended, because `specs` is in the page's digest; after `upt-rules-spec` and `duc-archive-spec` merged, each intent's
  design is linked again as a reference into the repository (the decision of round 8).

Not taken, with the reason: that criteria were lost when intents were retired (the two criteria of
cicd-merge-lifecycle it names had passed and that intent is not retired; lead-event-driven-ops and verified-ops-facts
received their criteria in round 6).
