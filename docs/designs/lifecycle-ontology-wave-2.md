# DESIGN: wave 2 of the lifecycle on the Ontology (rows G, W, L)

Design Lead: Opus, session fecd5e16, 2026-12-09, named by request act-rq-cb6311d8 (the user's kickoff word). Intent
lifecycle-ontology, wave 2, design mode. Entry mode: design_first. Tier: High (schema, security of High acts). Revision 1.
This record designs rows G, W and L of section 2.6 of the wave 1 design (`docs/designs/lifecycle-ontology.md`, merged at
069c0daa); that record stays as merged, and its section 2.2 (system of record, domains, references) holds here unchanged.
Corpus pinned at lifecycle-corpus 530a5ffb; a citation is `palantir/<path>:a-b`, a docs copy. A statement marked
(inferred) is the design Lead's reasoning outside the corpus. Every schema claim below was run on a scratch store before
this record went out: `<task>/proof/wave-2/PROOF.md` (synthetic data; `<task>` is
`/root/workspace/work/ws-lifecycle-ontology`, outside Git).

## 0. Verified facts (read 2026-12-09 between 11:15Z and 11:27Z; lifecycle-platform 921fdb65, store work@32)

Measures (store):

- M1. `ONT_ROLE=lead ont fn cost` 2026-12-02..09: USD 2,097.92, 96 merged, usd_a_pr 21.85; this wave's cap is 10 x 21.85 =
  USD 218.50. `flow` of this intent, same window: 5 merged, median 34 minutes, 2.2 page looks, 0 stops. `share`
  2026-12-07..09 (the baseline of criterion act-rq-b5c67a37): sessions read 4.4%, write 30.6%; stages 0.6%, 2.5%.
- M2. `ws-meta-opt-loop/waste-report.py` (read-only run at 11:16Z), base = 48 h before 2026-12-09T02:50Z, after = 8.4 h:
  timeout minutes 300.1 and 0; reviews counted same-family 17 of 46 and 4 of 22; deliver failed steps 278 and 1; checks run
  on the VPS 0 and 16 (108.7 minutes). It reads `checks.jsonl`, run files and `journalctl`, the store 0 times.
- M3. Store objects behind those measures: `check_run` 0 rows, `record_check_run` applied 0 times in 7 days; `host` objects
  `local` and `pc` only (`declare_host` 0 in 7 days); `review` has `model`, no runtime or family, no
  link to the author's run; `run.state` holds ok 2,849, session 550, killed 22, failed 14, cut 12, timeout 6, no_result 5,
  ended 3, and no duration (start and end are UTC texts). Covered today: 0 of 4.
- M4. High-class acts applied in the store, 2026-12-02..09 (`ont log`, every page): `lift_hold` 7 (all role lead: cli 3,
  agy 2, ap 2), `set_hold` 5; `start_install` 129 (role deliver from ap-deliver 128, role lead by hand 1);
  `dismiss_finding` 115 and `drop_unit` 6 (both reversible: `reopen_finding`, `reopen_unit`). Key custody, deletion of
  files, secret removal and bypass merges happen outside the store and write no object.
- M5. Row L: finding `mol-main-contention-relevel` (open, kind bottleneck, its opener's): 25 re-level commits against 32
  merges on `main` in 36 h. In the store over 7 days: `merge_unit` 95, `record_head` 348, `carry_review` 37 (all role
  dispatch); 93 of 2,205 reviews have `carried_from`.

Engine and code (lifecycle-platform 921fdb65):

- E1. A criterion compares a reference read through a parameter with a reference parameter (`merge_unit` criterion
  `intent_differs`; run: G1 `word_other_hold`), and a boolean property with a JSON boolean (G1 `words_unverified`).
- E2. An action may modify two objects named by two required reference parameters (G1, `lift_hold` applied). A modify
  rule on an optional reference parameter that is absent refuses the whole apply, `invalid_parameter` (G7;
  `engine/specs/ont/action.md` R65, R69).
- E3. A native SQL function reads views only and cannot turn a UTC text into a number: `strftime`, `unixepoch`,
  `julianday` are denied, `ont_minutes` takes integers (`engine/specs/ont/store-sql.md` R33, R34). A duration must be
  written as an integer by the tool that knows it.
- E4. In a scenario an action id is fixed by the request id: the same step gives the same key (PROOF.md). An apply repeated
  with the same request id writes once (W1).
- E5. `ap deliver` applies `start_install` with role deliver (`crates/ap/src/deliver.rs` lines 1357, 2432); no code of
  `crates/ap/src` applies `lift_hold` or `record_check_run`; `ap unit review` applies `start_unit_review` and
  `carry_review` (`crates/ap/src/review.rs` lines 690 to 725, 835).
- E6. `ci/check-schema-use.py` refuses an action no file under `crates/ap/src`, `content`, `deploy` or `scripts` names;
  an action a Lead applies by hand is named in `content/runtime-references/ONTOLOGY-USE.md`. `crates/ap/tests/roles.rs` holds
  the grant table of `specs/ap/roles.md` R2 (line 191 names `record_check_run`).
- E7. `checks.jsonl` (2,671 lines at 11:20Z) holds `seconds` as a fraction, `exit` null once (reason `door_refused`), and a
  `reason` for every check run off the pc: no_pc_in_policy 109, pc_engine_differs 91, skip_rows_owed 25, pc_unreachable
  19, skip_rows_here 15, door_refused 14, and 8 others.
- E8. The request hook records a message as `words_verified` false when the session record has no line for it yet (the first
  prompt of a session; `specs/ap/request.md` R27 (d)); `ap request` op `supersede` with `words_from` re-reads it.

## 1. Use

| Row | First user | The real run that proves use |
| --- | --- | --- |
| G | The owner, at the next High act any Lead must do | One real hold lift (or Lead install) applied with a `grant_owner_word` on a verified request, the refusal before it in the action log |
| W | The Lead of meta-opt-loop, re-measuring its wastes | `ont fn sql_waste` over a window after install answers three of the four measures from objects, read beside `waste-report.py` on the same window |
| L | The opener of `mol-main-contention-relevel` | `ont fn sql_relevels` over a window, read beside the Git count of re-level commits for the same merges |

## 2. Decision

### 2.1 The corpus basis, re-read

- An action is submitted only when every submission criterion holds; criteria combine the current user and parameters,
  objects included (`palantir/docs/foundry/action-types/submission-criteria.md:15-17`, `:25`); a user id is compared as a string
  with a string parameter that stores one (`palantir/docs/foundry/action-types/submission-criteria.md:36-38`).
- Approval steps fit "sensitive or consequential changes that require accountability to a designated person"; a request is
  routed, approved and invoked; requests persist as an audit log of past decisions; a completed request has been invoked and
  a closed one cannot be reopened (`palantir/docs/foundry/approvals/overview.md:11-15`, `:29`, `:35-44`). Users who may perform an
  action are by default its eligible reviewers (`palantir/docs/foundry/approvals/review-a-request.md:19`).
- A checkpoint records a justification with its time and user for later review
  (`palantir/docs/foundry/checkpoints/overview.md:11`, `:21`).
- The action log records who decided what and when, for successful submissions made through action types only, never
  edits made by another path; one log object per submission, linked to every edited object, with the submitting user
  (`palantir/docs/foundry/action-types/action-log.md:24-36`, `:53`, `:65-79`). Failures are counted by action metrics, not
  by the log (`palantir/docs/foundry/action-types/action-metrics.md:13-14`, `:26`).
- A revert undoes object edits only, never side effects (`palantir/docs/foundry/action-types/action-reverts.md:57`, `:60`): an
  act whose effect lies outside the store is irreversible from the store.
- Constraints are preconditions a plan must satisfy; the constraint engine automates the validation a human would do at
  code review; constraints can be bypassed for break-the-glass by issuing commands
  (`palantir/docs/apollo/core/plans-and-constraints.md:113-119`); Apollo brings each Entity to the latest state that passes all
  relevant constraints (`palantir/docs/apollo/core/plans-and-constraints.md:49`).
- A branch merges only when each resource merges with the latest `main`; a rebase resolves non-conflicting changes by
  itself (`palantir/docs/foundry/global-branching/core-concepts.md:83-91`).
- No central design authority is a cause of Department Silos (`palantir/docs/foundry/ontology/ontology-anti-patterns.md:139-147`);
  the Ontology owner evaluates every change request against the whole (`palantir/docs/foundry/foundry-adoption/phase-2-roles.md:114-115`).

### 2.2 G: the owner's word for each High or irreversible act

The engine has no human principal (wave 1, F5): the owner's word is the owner's message, recorded by the hook as a
`request` with words read from the session record. A new owner-class type `owner_word` ties one such request to one
named act (analogue of an approval task and a checkpoint record, `palantir/docs/foundry/approvals/overview.md:35-44`,
`palantir/docs/foundry/checkpoints/overview.md:21`; the form is (inferred)).

- `grant_owner_word(request, act_class, hold?, target?)`, role lead, creates a word `granted` when: the request exists,
  `words_verified` is true, it is current, its kind is order, decision or answer; the request grounds no other word
  (`none linked request_owner_words`: one message, one act, so a blanket "as recommended" grounds at most one); the act is
  named (a hold for `hold_lift`, else a target in words, never a value); a named hold is active and the words were said
  after it was set (UTC texts of one form compare in time, `engine/specs/ont/action.md` R62).
- Use, once: `lift_hold` takes a required `owner_word` that is granted, of class `hold_lift` and names this hold; its rules
  lift the hold with `lift_word` and set the word `used`. `start_install` passes for role deliver (ap deliver's merged commit
  with its accepting review: a constraint the machine holds) and otherwise needs a granted `host_install` word not yet
  linked from any install; the word is consumed by that link, since a modify rule on the optional word would refuse every
  install of ap deliver (E2, G7). `use_owner_word(owner_word, act_class, target)` records an act outside the store (key
  custody, deletion, secret removal, bypass merge, a hand install outside `start_install`) and sets the word `used`;
  `revoke_owner_word` ends a word that will not be used.
- What the engine checks and what it does not. In the store: the act is refused without a word, 100% (G1, G5). Outside the
  store the engine checks the word, not the act: an act done without `use_owner_word` leaves no object, as the action log
  records only what goes through an action (`palantir/docs/foundry/action-types/action-log.md:36`). Those four classes are
  audited only until a mirror of their system exists (GitHub secrets and merges, key files; wave 4 brokers, criterion
  act-rq-60c64a07), and the record and the criterion's read-out say so. Role is a caller's claim (wave 1, F5): a Lead that
  claims role deliver passes the install criterion; an attestation records a claim, never a proof.
- The refusal and its way out, per act class (`ont scenario` on the candidate, PROOF.md G1 to G6):

| Act class | Where the act is | Refused without the word | Way out |
| --- | --- | --- | --- |
| hold lift | `lift_hold` | `invalid_parameter owner_word`; with a used, revoked or other-hold word `word_not_granted`, `word_other_hold` | the owner's message, `grant_owner_word` with the hold, `lift_hold` with the word |
| host install by a Lead | `start_install` (role lead) | `install_needs_word` | the owner's message, `grant_owner_word host_install`, `start_install` with the word; ap deliver (role deliver) unchanged |
| key custody, deletion, secret removal, bypass merge | outside the store | `use_owner_word` with no word: `rule_reference_unavailable`; other class, other target: `word_other_act`, `word_other_target` | the owner's message, `grant_owner_word` with the target, the act, `use_owner_word` |
| any | `grant_owner_word` | unverified words, superseded request, kind preference, a second act on one message, a word older than the hold, a role other than lead | `ap request` op `supersede` with `words_from` (E8), or a new message of the owner |

- Cost to other intents (M4): about one owner message a day for hold lifts at last week's rate, one a week for a Lead
  install; ap deliver, dismissals and drops are untouched. Holds a Lead sets on its own work are lifted under the same rule
  (open point 1).
- Lesson-day words (wave 1, F3): no request exists for them, so no word can be granted; Academy acts stay audited only by
  the attestation of wave 1 (open point 2).
- Criterion act-rq-a8d30ae0: the owner's routine decisions of `work` are already requests linked to their effect where an
  action takes the request (`confirm_intent` `confirmed_by`, `name_lead`, `waive_criterion`, `add_unit` `origin`); a word
  adds the link for High acts. `sql_owner_words(since, until)` counts words by class and state, and hold lifts and installs
  with and without a word; the inventory re-run of that criterion reads it.

### 2.3 W: the waste measures as functions over objects

Rule (wave 1, section 2.5): the tool that causes an event writes it as an object, then a native SQL function counts it.

| Measure | Event and its writer after wave 2 | Object (version 33) | Function |
| --- | --- | --- | --- |
| Timeout minutes | `ap` closes each run with the whole seconds of its run record (E3) | `run.duration_seconds`; states timeout, cut, killed apart | `sql_waste` `run_minutes` by state, seconds |
| Same-family reviews | `ap unit review` writes the reviewer's runtime and family and the author's run and family; `ap review` without a unit writes the reviewer's only | `review.runtime`, `family`, `author_run`, `author_family` | `reviews_by_family`, keyed author>reviewer, unknown where not known |
| Checks fallen back to the VPS | one ingest of `checks.jsonl` under role measure, one `record_check_run` per line, request id the digest of the line (E4) | `check_run` with `exit_code` optional, `ended_at` from the line, `reason`, `reported_by` | `checks_by_host`, keyed host/reason |
| Deliver failed steps | none in wave 2: refusals and pushes write no object (wave 1, F9) | none | not covered; owner wave 3 (V) |

- Model family is a value type (anthropic, google, openai) the writer sets from the model it ran; a review written before
  version 33 is `unknown>unknown` (W3). Same-family is the key whose two sides are equal; `waste-report.py` line 41 counts
  every reviewer run on agy as same-family (wave 1, F12), so the 5% agreement of criterion act-rq-f556ff30 is read against
  that script corrected to compare the author's and the reviewer's family on the same run files (inferred: the
  criterion's reference must measure the same thing).
- `duration_seconds` of a check is the line's `seconds` rounded to whole seconds: the error is at most half a second a check,
  under 2% at the median check of about 30 s (E7, inferred bound); minutes are summed from seconds, never from rounded
  minutes (W3 to W4).
- Runs and checks before version 33 have no duration and no object: a window that starts before the install is "not
  covered" for that measure, as the criterion asks.
- The cloud VM: `declare_host` with a key the policy names, by the Lead after install (an effect, no schema change), so a
  check that ran there has a host.
- Failures are counted as events of their own (analogue: action metrics count failures the action log does not,
  `palantir/docs/foundry/action-types/action-metrics.md:26`).

### 2.4 L: levelling with main, the measure only

The direction holds: keeping a pull request level with `main` is a constraint the machine holds, not a Lead's turn
(`palantir/docs/apollo/core/plans-and-constraints.md:113-119`, `palantir/docs/foundry/global-branching/core-concepts.md:83-91`). The
build (an accept carried to a new head whose patch is unchanged, one levelling loop, a merge queue only if re-levels stay
high) is the finding's opener's work in `ap` and the GitHub ruleset; this intent writes nothing to that finding and
coordinates through the store only.

- The measure: re-levels per merged pull request over a window. Re-level commits are Git facts (index class, wave 1 section
  2.2), not objects. What the store holds today is a lower bound: packet reviews carried to a new head (`carry_review`) per
  merged unit. `sql_relevels(since, until)` answers merged units, packet reviews and carried reviews of the units merged in the
  window.
- It becomes the measure itself only when the levelling tool writes each re-level as an object or marks it on the head it
  records (W's rule); until then its read-out names the Git count (`git log --merges --grep 'Merge origin/main'` over the
  merged branches, inferred) beside it.

### 2.5 Ontology: the decisions wave 2 adds

| Decision | Data | Logic | Action | Security |
| --- | --- | --- | --- | --- |
| Allow one High or irreversible act | request (verified), owner_word, hold, install | the criteria of 2.2 | grant_owner_word, lift_hold, start_install, use_owner_word, revoke_owner_word | role lead; deliver exempt for ap deliver's installs |
| Measure waste | run, review, check_run, host | sql_waste | close_run, start_unit_review, record_check_run (ingest) | role measure gains record_check_run and sql_waste |
| Measure levelling | unit, review | sql_relevels | none (measure only) | roles lead and measure |

## 3. Invariants and their checks

1. Every applied `lift_hold` of version 33 has a `lift_word` whose request is verified: `sql_owner_words` row `holds_lifted/without_word` = 0 for holds set after install.
2. Every `start_install` not by role deliver has a word: `installs_by_word/without_word` counts only role deliver installs (read with `ont log` by actor role).
3. One request grounds at most one word (criterion `word_given_already`, G1).
4. `ont schema check` clean; `ont schema plan` breaking no, uncovered 0 (PROOF.md); `./check` with `ci/check-schema-use.py` and `crates/ap/tests/roles.rs` green.
5. `sql_waste` over a window after install agrees with the corrected `waste-report.py` within 5% for timeouts, families and checks.

## 4. Units in order

| Unit | Repository | Class, lane | Write set | Criteria |
| --- | --- | --- | --- | --- |
| lo-w2-schema | lifecycle-platform | contract, objective | `ontology/work.schema.json` (version 33 as PROOF.md), `ontology/README.md` (Version 33), `specs/ap/roles.md` R2, `crates/ap/tests/roles.rs`, `content/runtime-references/ONTOLOGY-USE.md` | f9bfeab5, a8d30ae0, f556ff30 |
| lo-w2-writers | lifecycle-platform | contract, objective, after lo-w2-schema | `crates/ap/src` (close_run duration, unit review families and author run, the checks ingest in `ap measure`), `specs/ap/measure.md`, `specs/ap/unit-review.md`, `specs/ap/run-object.md`, tests | f556ff30 |
| lo-w2-skill | lifecycle-platform | contract, objective, after lo-w2-schema | `content/skills/lead` (the owner's word: when, how, the refusal and its way out) | f9bfeab5 |
| lo-w2-install | host | effect, objective, after the three | install work@33 and `ap` from the merged commits by `ap deliver` with readback; `declare_host` of the cloud VM; first read of `sql_waste` and `sql_relevels` | f556ff30 (measure) |

## 5. Undo

Version 33 only adds types, properties, links, functions and grants, and adds criteria and a parameter to three actions;
it carries no migration. Undo is a version 34 that removes the gates (the engine never installs a lower version,
`engine/specs/ont/schema-plan.md` R3), and `ap` back to the previous merged commit by `ap deliver` rollback. Words and check
runs already written stay as history.

## 6. Open points only the user can decide

1. Hold lifts: every hold lift needs the owner's word (default, the criterion's text), or only holds set on the owner's
   word (a `set_hold` that names the request), leaving holds a Lead sets on its own work to the Lead.
2. Academy acts: a lesson-day word of the teacher (no request, wave 1 F3) cannot stand for the owner's word; Academy acts
   stay audited only by wave 1's attestation (default), or the hook is turned on in lesson days for the owner's words only.
3. One message, one act (default), or one message may name several acts, each named in the grant.
4. The typed acceptance of work@33 in the proposal form of the skill ontology-engineering.

## 7. Least sure of

1. Whether one owner message a day for hold lifts is borne in practice, or Leads stop setting holds to avoid it (watch
   `set_hold` counts after install).
2. Whether every runtime's first prompt can be re-read as verified (E8) when the owner gives a word as the session's first line.
3. Whether `waste-report.py`, corrected, is the right reference for families, or the criterion needs rewording.
4. Whether `sql_relevels`'s lower bound moves with the real re-levels at all before the levelling tool writes them.
