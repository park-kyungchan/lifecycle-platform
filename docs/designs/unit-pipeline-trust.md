# DESIGN: a unit reaches merged without a stop it did not cause (unit-pipeline-trust)

Design Lead: Fable, session 6c6bcf42, 2026-12-11, named by request act-rq-64be95bd. Intent `unit-pipeline-trust`,
drafted on 2026-12-11 and confirmed by request act-rq-c249cf7c (11:37Z). Entry mode: design_first. Tier: High (guarded
paths of `ap`, one schema function, policy). Revision 1: not yet attacked. Execution is a later wave of an Opus Lead in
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
- M13. A check that cannot run is a declared skip (`specs/ap/check.md` R22, R32). On this host the citation check
  runs: 135 citations in 43 files at 11:46Z, the corpus is a Git checkout that holds the pin. It skips where the
  corpus is absent, with the row `citations-corpus` owed to this host. Whether the owed row ran for a given head is
  not shown on the unit: unmeasured.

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

Departures: criterion 3 was written with the baseline "the citation check passes unchecked on this host"; M13
corrects it for this host. Criterion 1 speaks of the unit's own diff; M2 shows a third place a cause can lie, the
page, and section 2.1 counts it apart.

## 1. Use

First user: the Lead of the next execution wave on lifecycle-platform. The real run that proves use: that wave's
`ap status --indicators` and `ont fn flow`, read against M1 and M5, after the units of wave 1 are installed and
the policy's switch of 2.2 is on. The Academy Leads follow when academy-platform merges through the train.

## 2. Decision

Trust in a unit comes from what can be verified about it, and what is deterministic is taken out of the agent's
hands: the talk on the Agent Stack names trust as the bottleneck and puts logic that must happen before the agent
runs into configuration, not into the prompt (palantir/talks/devcon7/devcon7-02-ZZEv9ZwtVXw.md:67 and :99-103, a
talk). The documentation says the same of the record: typed context items and a session's event history are what
make an agent's work inspectable (palantir/docs/foundry/aip/agent-stack.md:19-21). Here that means three moves.

2.1 Every stop says where its cause lies. A stop gets a member `scope` in its detail: `diff`, `page`, `base`,
`flaky` or `platform`, set by the run from evidence, never by an agent's judgement.

- A failed local check is run once more on the same head. It passes: the scope is `flaky`, a finding
  `flaky-check` for that repository and those failing test names is opened or seen again, and the unit goes on
  (U2). It fails again: the check is run on the base. It fails there too: the unit stops `base_check_failed`, scope
  `base`, with a finding on the trunk, and no repair is counted. It passes there: `check_failed`, scope `diff`.
- An implementer that cannot hold a rule of its page ends with a first line `Stop: page_cannot_hold: <point>`; the
  run stops the unit `page_cannot_hold`, scope `page`, with that point, instead of `no_pull_request`.
- The other causes get their scope from a fixed table (for example `cited_requirement_changed`, `stage_refused`,
  `head_not_seen`, `fetch_failed`, `push_failed`: `platform`; `acceptance_failed`, `secret_in_diff`: `diff`).

Criterion 1 is then read as the stops of scope `base`, `flaky` and `platform` over merged units, and the stops
of scope `page` are shown beside it.

2.2 A document look is asked where it adds trust. `ready` asks an accepting page look only of a unit whose risk
tier is High by `risk::classify`; a Medium or Low unit of class `contract` goes to its run without one and keeps
its packet review, its acceptance checks and the policy's sample. The switch is a member of the policy,
`units.looks`: `all` (today's rule, the default) or `high`. A unit of a repository the policy lists as public is
High whatever its paths (section 6, point 1).

2.3 A page that is too large is split before it is reviewed. `add` and `amend` refuse `page_over_budget` when the
contract fields pass 6,000 bytes, the acceptance checks pass 6 or the estimate passes 600 lines; the refusal names
the member. The numbers are M6's second boundary and the size rule the Lead's instructions already state.

2.4 The cap holds. A fourth look of one subject needs, beside `again`, either a plan digest that changed since the
third look or the key of a user's request routed to the unit's intent; else `review_round_cap`.

2.5 Bookkeeping does not ask for a look (U2). An amendment that changes only `depends_on` keeps the stored plan
digest; a requirement's wording is compared without its `Tests:` sentence.

2.6 `ready` refuses what the run would refuse: a tier whose runtime and model the policy's `accounts` do not
map (`account_not_mapped`), a repository without a declared trunk (`unknown_trunk`), and a write set that meets
that of an open unit of another open intent (`write_set_overlap`, passed only with a member that names the reason).
`sql_write_set_overlap` reads open intents only: a change of the schema's function text, proposed in the form of the
skill ontology-engineering.

2.7 The eight criteria carried from cicd-merge-lifecycle keep their design. Its units not yet built are added by
the execution Lead from that record: the other two repositories on the train, re-levels made by the train and not
by the unit's branch, one wait a merge, the install bound, hosted checks cancelled on a superseded head, no bypass.

Rejected: no page look for any unit (174 guarded units changed `ap`'s own run, deliver and check paths); a model
that lints pages (a bottlenecked workflow is not repaired with itself); more slots (U1); counting `no_pull_request`
as outside the diff (M2).

Non-goals: where author stages run (pc-first-placement); rules that wake a Lead (lead-event-driven-ops); policy
approval of contract units (section 6).

Ontology: two decisions change. "Make a unit ready": its logic gains the tier, the budget and the preflight; its
data and security stay. "Stop a unit": its data gains the scope. One schema change, the function of 2.6.

## 3. Invariants, each with its check

- I1. Every stop of a unit run holds exactly one `scope` of the five. Check: a test a cause of the table, and a
  test that an unknown cause is `platform`.
- I2. A unit is never stopped `check_failed` with scope `diff` unless the same check passed on its base. Check:
  three tests of the fake system: rerun passes; rerun and base fail; rerun fails and base passes.
- I3. With `units.looks` `all`, or absent, `ready` behaves as today, byte for byte in its answers. Check: the
  existing tests of `page_not_reviewed` pass unchanged.
- I4. With `units.looks` `high`, a High unit without an accepting look is still refused `page_not_reviewed`.
  Check: one test a High rule (kind, class effect, guarded pattern, public repository).
- I5. Packet review is never skipped by any rule of this design. Check: the run's tests of the verifier round and of
  the merge clearance pass unchanged.
- I6. A quarantine is visible: each `flaky` scope has its finding. Check: the test of the rerun reads the applied
  action.

Crash walk of 2.1. Killed during the rerun: the run's resume finds no passed check for the head and runs the local
check again (the same code path as today). Killed after the finding and before the unit goes on: the finding is
opened by its key, so a second apply is `see_finding_again`. Killed during the base check: the resume repeats it.

## 4. Pull requests in order

Wave 1 (pages written; lifecycle-platform):

1. `upt-rules-spec`: draft requirements for 2.1 (check rerun, base check, scope), 2.2 and 2.3 in
   `specs/ap/unit-run.md`, `specs/ap/unit.md` and `specs/ap/policy.md`; about 60 lines. Makes the rules citable.
2. `upt-tier-looks`: 2.2 in `ready`, with the policy member and its reader; about 200 lines.
3. `upt-check-rerun`: 2.1 for the local check in the unit run; about 350 lines (guarded path: the Lead approves).

Then, objectives only, added by the execution Lead with their pages: `upt-stop-scope` (the typed
`page_cannot_hold`, the table, the scope in `ap status --indicators`), `upt-page-budget` (2.3),
`upt-again-cap` (2.4), `upt-bookkeeping` (2.5), `upt-ready-preflight` and `upt-overlap-open-intents` (2.6), and the
train's units of 2.7. Order: the measure (`upt-stop-scope`) before the next wave is judged against criterion 1.

## 5. Undo

`units.looks` back to `all` restores today's looks without a deploy. The rerun has a policy member too
(`units.check_rerun`, 1 or 0). Each pull request reverts alone. The schema function of 2.6 is undone by the next
schema version with the old text; no object changes with it.

## 6. Open points only the user can decide

1. Units of a public repository, or of an intent that carries private data: High whatever their paths, so that they
   keep their page look and wait for the Lead's approval? Default: yes (the question of SEED B14, with the measure
   that 38 of 55 policy-approved contract units of the window were in a public repository).
2. The day `units.looks` turns to `high`. Default: after `upt-stop-scope` shows one wave's baseline of scopes.
3. The budget's numbers (6,000 bytes, 6 checks, 600 lines). Default: as written.

## 7. Least sure of

- Whether fewer looks move defects into the run: the guardrail is the first packet verdict (0.883 accept today) and
  the stops of scope `diff` and `page`; if either worsens over a wave, the switch goes back.
- The cost of the rerun and the base check: a full check takes 441 s at the median on the PC, so a real failure
  costs up to two more checks before it stops (estimate: 31 local failures in 14 days, at most 7.6 more hours).
- Whether a rerun that passes always means a flaky test: a failure that depends on load and is caused by the diff
  would be quarantined. The finding names the tests, and a second quarantine of the same tests on the same unit
  stops it.
- The reach of 2.2: by M8 only 55 of 229 contract units were not guarded, so 2.2 alone removes about 0.6 looks a
  merged unit (estimate); the target of 1.5 needs 2.3, 2.4 and 2.5 as well, and their effect is unmeasured.
- Whether implementers of every runtime keep the first-line form of 2.1; a stage that does not is counted
  `no_pull_request`, scope `platform`, as today.
