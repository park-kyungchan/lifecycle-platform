# DESIGN: wave 2 of the lifecycle on the Ontology (rows G, W, L)

Design Lead: Opus, session fecd5e16, 2026-12-09, named by request act-rq-cb6311d8 (the user's kickoff word). Intent
lifecycle-ontology, wave 2, design mode. Entry mode: design_first. Tier: High (schema, security of High acts). Revision 5.
This record designs rows G, W and L of section 2.6 of the wave 1 design (`docs/designs/lifecycle-ontology.md`, merged at
069c0daa); that record stays as merged, and its section 2.2 (system of record, domains, references) holds here unchanged.
Corpus pinned at lifecycle-corpus 530a5ffb; a citation is `palantir/<path>:a-b`, a docs copy. A statement marked
(inferred) is the design Lead's reasoning outside the corpus. Every schema claim was run on a scratch store before review:
`docs/designs/lifecycle-ontology-wave-2/PROOF.md` beside this record, with its generator `make_v33.py`, the three SQL files
and the step lists `suite.json` (synthetic data; the scratch store stays in the task directory
`/root/workspace/work/ws-lifecycle-ontology` (`<task>`), outside Git). Revision 1 was attacked once by a reviewer of another model
family (`<task>/design-review/wave-2/a1.md`, verdict repair: 3 blocking, 5 major, 3 minor); revision 2 answered each
finding; the same reviewer's round 2 (`a2.md`, verdict repair) judged all eleven repaired or honestly dropped and found one
blocking and four new findings, which revision 3 answers. The plan review of revision 3 (round 1, repair) asked the units
to match section 4, the host `cloud` declared before the ingest, and this record merged first; revision 4 does so. Section
8 lists the answers.

## 0. Verified facts (read 2026-12-09 between 11:15Z and 11:43Z; lifecycle-platform 921fdb65, store work@32)

Measures (store):

- M1. `ONT_ROLE=lead ont fn cost` 2026-12-02..09: USD 2,097.92, 96 merged, usd_a_pr 21.85; this wave's cap is 10 x 21.85 =
  USD 218.50. `flow` of this intent, same window: 5 merged, median 34 minutes, 2.2 page looks, 0 stops. `share`
  2026-12-07..09 (the baseline of criterion act-rq-b5c67a37): sessions read 4.4%, write 30.6%; stages 0.6%, 2.5%.
- M2. `ws-meta-opt-loop/waste-report.py` (read-only run at 11:16Z), base = 48 h before 2026-12-09T02:50Z, after = 8.4 h:
  timeout minutes 300.1 and 0; reviews counted same-family 17 of 46 and 4 of 22; deliver failed steps 278 and 1; checks run
  on the VPS 0 and 16 (108.7 minutes). It reads `checks.jsonl`, the run files of its own task directory and `journalctl`,
  the store 0 times. Of its 844 run files none holds a run object (attack a1, finding 3).
- M3. Store objects behind those measures: `check_run` 0 rows, `record_check_run` applied 0 times in 7 days; `host` objects
  `local` and `pc` only (`declare_host` 0 in 7 days); `review` has `model`, no runtime or family, no link to the author's
  run; `run.state` holds ok 2,849, session 550, killed 22, failed 14, cut 12, timeout 6, no_result 5, ended 3, and no
  duration (start and end are UTC texts). Covered today: 0 of 4.
- M4. High-class acts applied in the store, 2026-12-02..09 (`ont log`, every page): `lift_hold` 7 (all role lead: cli 3,
  agy 2, ap 2), `set_hold` 5; `start_install` 129 (role deliver from ap-deliver 128, role lead by hand 1);
  `dismiss_finding` 115 and `drop_unit` 6 (both reversible: `reopen_finding`, `reopen_unit`). Key custody, deletion of
  files, secret removal and bypass merges happen outside the store and write no object.
- M5. Row L: finding `mol-main-contention-relevel` (open, kind bottleneck, its opener's): 25 re-level commits against 32
  merges on `main` in 36 h. In the store over 7 days: `merge_unit` 95, `record_head` 348, `carry_review` 37 (all role
  dispatch); 93 of 2,205 reviews have `carried_from`; 5 units are `done`, whose `complete_unit` overwrites `ended_at`.

Engine and code (lifecycle-platform 921fdb65):

- E1. A criterion compares a reference read through a parameter with a reference parameter (`merge_unit` criterion
  `intent_differs`; run: G1 `word_other_hold`, G5 `install_needs_word` for another file), and a boolean property with a JSON
  boolean (G1 `words_unverified`). A `linked` filter takes `all`/`any`/`none` over comparisons, not `in` (schema check).
- E2. An action may modify two objects named by two required reference parameters (G1, `lift_hold` applied). A modify
  rule on an optional reference parameter that is absent refuses the whole apply, `invalid_parameter` (revision 1 run G6;
  `engine/specs/ont/action.md` R65, R69).
- E3. A native SQL function reads views only and cannot turn a UTC text into a number: `strftime`, `unixepoch`,
  `julianday` are denied, `ont_minutes` takes integers (`engine/specs/ont/store-sql.md` R33, R34). A duration must be
  written as an integer by the tool that knows it.
- E4. In a scenario an action id is fixed by the request id; an apply repeated with the same request id writes once (W1).
- E5. Callers. `start_install`: `ap deliver` with role deliver (`crates/ap/src/deliver.rs` lines 1357, 2432).
  `start_unit_review`: `ap review` (`crates/ap/src/review.rs` lines 697 to 725, 835), `ap unit review`
  (`crates/ap/src/unit/page_review.rs` line 1063) and `ap unit run` (`crates/ap/src/unit/drive.rs` line 2732; it also applies
  `carry_review`, line 2908). `close_run`: `crates/ap/src/run.rs` lines 4088 and 4598, `unit/drive.rs` 1552,
  `unit/page_review.rs` 1555, `unit/page_write.rs` 534; four of the five close orphan runs whose record has no end
  (`specs/ap/run-object.md` R14). Struct literals of generated actions (`crates/ap/build.rs` runs `ont schema gen`):
  `CloseRun` and `StartUnitReview` in `unit/drive.rs` and `unit/page_review.rs`. No code of `crates/ap/src` applies
  `lift_hold` or `record_check_run`; `ontology/rehearsal.sh` applies both (lines 149, 243).
- E6. `ci/check-schema-use.py` refuses an action no file under `crates/ap/src`, `content`, `deploy` or `scripts` names;
  an action a Lead applies by hand is named in `content/runtime-references/ONTOLOGY-USE.md`; `content/SHA256SUMS` holds the
  digest of every file under `content` (`ci/check-content.py`). `crates/ap/tests/roles.rs` holds the grant table of
  `specs/ap/roles.md` R2 (line 191 names `record_check_run` for dispatch).
- E7. `checks.jsonl` (2,681 lines at 11:42Z): `seconds` a fraction; `exit` null once (reason `door_refused`); a `reason` for
  every check run off the pc (no_pc_in_policy 109, pc_engine_differs 91, skip_rows_owed 25, pc_unreachable 19,
  skip_rows_here 15, door_refused 14, 8 others); host local 279, pc 2,401, cloud 1; 159 commands longer than 400 bytes;
  197 `lock_wait_seconds` fractions.
- E8. The request hook records a message as `words_verified` false when the session record has no line for it yet (the first
  prompt of a session; `specs/ap/request.md` R27 (d)); `ap request` op `supersede` with `words_from` re-reads it. The store
  takes `words_verified` and `record` as the caller gives them: `record_request` checks neither, nor that one line is
  recorded once (attack a1, finding 2).
- E9. A stage of `ap run` with neither unit nor intent makes no run object (`specs/ap/run-object.md` R13); `ap measure
  sessions` records it with `record_session` as a run of state `session`, without its end state or duration
  (`specs/ap/run-object.md` R16; `specs/ap/measure.md` R8). `review.model` holds opus, sonnet, haiku, fable, claude-opus,
  gemini-4-*, gpt-6.2-sol and one non-model value (verifier-swarm).

## 1. Use

| Row | First user | The real run that proves use |
| --- | --- | --- |
| G | The owner, at the next High act any Lead must do | One real hold lift (or Lead install) applied with a `grant_owner_word` on a verified request, the refusal before it in the action log |
| W | The Lead of meta-opt-loop, re-measuring its wastes | `ont fn sql_waste` over a window after install answers three of the four measures from objects, read beside the reference of open point 5 on the same window |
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
- A checkpoint asks a justification for an interaction and records it with the time, the user and the justification for
  later review (`palantir/docs/foundry/checkpoints/overview.md:11`, `:21`, `:27`).
- The action log records who decided what and when, for successful submissions only; it records edits made through action
  types, never edits made by another path; one log object per submission, linked to every edited object, with the
  submitting user (`palantir/docs/foundry/action-types/action-log.md:24-37`, `:53`, `:65-79`). Failures are counted by action
  metrics, not by the log (`palantir/docs/foundry/action-types/action-metrics.md:13-14`, `:26`).
- A revert undoes object edits only, never side effects (`palantir/docs/foundry/action-types/action-reverts.md:60`): an act
  whose effect lies outside the store is irreversible from the store.
- Constraints are preconditions a plan must satisfy; the constraint engine automates the validation a human would do at
  code review; constraints can be bypassed for break-the-glass by issuing commands
  (`palantir/docs/apollo/core/plans-and-constraints.md:113-119`); Apollo brings each Entity to the latest state that passes all
  relevant constraints (`palantir/docs/apollo/core/plans-and-constraints.md:49`).
- A branch merges only when each resource merges with the latest `main`; a rebase resolves non-conflicting changes by
  itself (`palantir/docs/foundry/global-branching/core-concepts.md:83-91`).
- No central design authority is a cause of Department Silos (`palantir/docs/foundry/ontology/ontology-anti-patterns.md:139-147`);
  the Ontology Manager evaluates every request for new objects against the whole
  (`palantir/docs/foundry/foundry-adoption/phase-2-roles.md:108`, `:114-115`).

### 2.2 G: the owner's word for each High or irreversible act

The engine has no human principal (wave 1, F5): the owner's word is the owner's message, recorded by the hook as a
`request` with words read from the session record. A new owner-class type `owner_word` ties one such request to one
named act (analogue of an approval task and a checkpoint record, `palantir/docs/foundry/approvals/overview.md:35-44`,
`palantir/docs/foundry/checkpoints/overview.md:27`; the form is (inferred)).

- `grant_owner_word(request, act_class, hold?, target?, artifact?)`, role lead, creates a word `granted` when: the request
  exists, `words_verified` is true and it names its `record`, it is current, its kind is order, decision or answer; the
  request grounds no other granted or used word (one message, one act: a blanket "as recommended" grounds at most one; a
  revoked word frees its request for one new grant); an installed file it names is indexed (`unknown_artifact`, G7); the act
  is named once and only once (a hold for `hold_lift`; an
  installed file or a target for `host_install`; a target, in words and never a value, for key custody, deletion, secret
  removal and bypass merge); a named hold is active and the words were said after it was set (UTC texts of one form
  compare in time, `engine/specs/ont/action.md` R62).
- Use, once. `lift_hold` takes a required `owner_word` that is granted, of class `hold_lift` and names this hold; its rules
  lift the hold with `lift_word` and `lifted_at` and set the word `used`. `start_install` passes for role deliver (ap
  deliver's merged commit with its accepting review: a constraint the machine holds) and otherwise needs a granted
  `host_install` word that names this installed file and that no install has used; the word is consumed by that link, since
  a modify rule on the optional word would refuse every install of ap deliver (E2). `use_owner_word(owner_word, act_class,
  target)` records an act outside the store (key custody, deletion, secret removal, bypass merge, a host install of a file
  `installed_artifact` does not index, such as the host policy file) under a word that names that target and that no
  install has used, and sets it `used`; it refuses a hold word (`in_store_act`). `revoke_owner_word` ends a granted word no
  install has used. `supersede_request` refuses a request that grounds a granted or used word (`request_grounds_word`), so a
  correction cannot mint a second word from one message.
- What the engine checks and what it does not. In the store: the act is refused without a word, 100% (G1, G5). Outside the
  store the engine checks the word, not the act: an act done without `use_owner_word` leaves no object, as the action log
  records only what goes through an action (`palantir/docs/foundry/action-types/action-log.md:37`). Those classes are audited
  only until a mirror of their system exists (GitHub secrets and merges, key files; wave 4 brokers, criterion
  act-rq-60c64a07), and the record and the criterion's read-out say so.
- The trust boundary (E8, wave 1 F5): `words_verified`, `record` and the role are the caller's claims. An agent that applies
  `record_request` by itself with `words_verified` true, or that records one session line twice, or that claims role deliver
  for an install, passes the engine. The word makes such an act traceable (the request holds the words and the path of the
  record line they claim to come from), never proven: an attestation records a claim, never a proof. A deterministic
  re-read of each word's record line, as the hook's own check of R27 (c), is the audit that closes it; it is named here and
  owned by wave 3 (row P, one proposal path with deterministic criteria), not built in wave 2.
- The refusal and its way out, per act class (`ont scenario` on the candidate, PROOF.md G1 to G6):

| Act class | Where the act is | Refused | Way out |
| --- | --- | --- | --- |
| hold lift | `lift_hold` | without a word `invalid_parameter owner_word`; a used, revoked or other-hold word `word_not_granted`, `word_other_hold` | the owner's message, `grant_owner_word` with the hold, `lift_hold` with the word |
| host install by a Lead | `start_install` (role lead) | `install_needs_word` without a word, with a word for another file, or with a used word | the owner's message, `grant_owner_word host_install` with the file, `start_install` with the word; ap deliver (role deliver) unchanged |
| key custody, deletion, secret removal, bypass merge, a hand install of another file | outside the store | `use_owner_word` with no word `rule_reference_unavailable`; other class or target `word_other_act`, `word_other_target`; used `word_not_granted` | the owner's message, `grant_owner_word` with the target, the act, `use_owner_word` |
| any | `grant_owner_word`, `supersede_request` | unverified words or no record path, superseded request, kind preference, a second live word on one message, a word older than the hold, an act named twice or not at all, a role other than lead; a superseded grounding request | `ap request` op `supersede` with `words_from` before the grant (E8), or a new message of the owner |

- Cost to other intents (M4): about one owner message a day for hold lifts at last week's rate, one a week for a Lead
  install; ap deliver, dismissals and drops are untouched. Holds a Lead sets on its own work are lifted under the same rule
  (open point 1). A grant typed wrong is revoked and granted again on the same message (G1).
- Lesson-day words (wave 1, F3): no request exists for them, so no word can be granted; Academy acts stay audited only by
  the attestation of wave 1 (open point 2).
- Criterion act-rq-a8d30ae0: the owner's routine decisions of `work` are already requests linked to their effect where an
  action takes the request (`confirm_intent` `confirmed_by`, `name_lead`, `waive_criterion`, `add_unit` `origin`); a word
  adds the link for High acts. `sql_owner_words(since, until)` counts words by class and state, and hold lifts (by
  `lifted_at`) and installs with and without a word; the inventory re-run of that criterion reads it.

### 2.3 W: the waste measures as functions over objects

Rule (wave 1, section 2.5): the tool that causes an event writes it as an object, then a native SQL function counts it.

| Measure | Event and its writer after wave 2 | Object (version 33) | Function |
| --- | --- | --- | --- |
| Timeout minutes | `close_run` gets the whole seconds from the run record's start to its end, or to the close of an orphan (an upper bound, E5); `ap measure sessions` gives `record_session` the stage record's end state and seconds (E9) | `run.duration_seconds`, `run.end_state` | `sql_waste` `run_minutes` by `coalesce(end_state, state)`: timeout, cut, killed apart |
| Same-family reviews | `ap unit run` and `ap unit review` write the reviewer's runtime and family and the author's run and family; `ap review` without a unit the reviewer's only | `review.runtime`, `family`, `author_run`, `author_family` | `reviews_by_family` over reviews closed accept or repair and not carried, keyed author>reviewer, unknown where not known |
| Checks fallen back to the VPS | one ingest of `checks.jsonl` inside the hourly `ap measure sessions` pass (role measure), one `record_check_run` per line, request id the digest of the line (E4) | `check_run` with `exit_code` optional, `ended_at` from the line, `reason`, `reported_by`; an undeclared host refused | `checks_by_host`, keyed host/reason; every key but pc is off the pc |
| Deliver failed steps | none in wave 2: refusals and pushes write no object (wave 1, F9) | none | not covered; owner wave 3 (V) |

- `sql_waste(since, until, intent?)`: with an intent it counts the runs and reviews of that intent, directly or through
  their unit (a unit's run and review name the unit, not the intent: `specs/ap/run-object.md` R1; W4), and no checks (a
  check belongs to no intent); without, the whole host.
- Family: a value type (anthropic, google, openai). The writer maps the model it ran: opus, sonnet, haiku, fable and every
  `claude-*` to anthropic; every `gemini-*` to google; every `gpt-*` to openai; any other value (E9) leaves the family
  absent, never guessed. A review written before version 33, a carried review (it ran no reviewer), a running review and
  an abandoned one are not counted as a family pair: before version 33 is "not covered", the others are excluded by the
  function. A review that `ap review` carries forward on a pull request without a unit has no `carried_from`
  (`crates/ap/src/review.rs` lines 704 to 756) and is counted: a stated over-count until `ap review` marks it.
- The ingest of `checks.jsonl` (E7): `duration_seconds` and `lock_wait_seconds` rounded to whole seconds (at most half a
  second a check, under 2% at the median check of about 30 s, inferred bound); the command joined with spaces and cut at
  400 bytes on a character boundary (the line's digest keeps it findable); host `local`, `pc` or `cloud`, each a declared
  host (the Lead declares the cloud VM before the writers' merge is installed, an effect); `exit` null leaves `exit_code`
  absent. The pass reads the lines whose end is at or after the earlier of the pass's own `--since` (two days by default)
  and the latest `check_run.ended_at` less one hour, so a line refused once (a host not yet declared, a busy store) is
  tried again for two days, and each repeat of an applied line answers `already_applied`. `specs/ap/measure.md` R8 gains
  `record_check_run` among the pass's effects.
- Runs and checks before version 33 have no duration and no object: a window that starts before the install is "not
  covered" for that measure, as the criterion asks.
- The reference for the 5% agreement of criterion act-rq-f556ff30: `waste-report.py` reads only the run files of its own task
  directory and counts every reviewer run on agy as same-family (M2; wave 1, F12), so it measures another population and a
  wrong family rule. Its check needs the user's word (open point 5), measure by measure: `run_minutes` against the stage
  records of the window, `checks_by_host` against `checks.jsonl`, and `reviews_by_family` against the reviews `ap unit run`,
  `ap unit review` and `ap review` record (a stage started by hand with `ap run` as a reviewer writes no review object, so
  it is not a review of this measure), each with the family rule of this section.
- Failures are counted as events of their own (analogue: action metrics count failures the action log does not,
  `palantir/docs/foundry/action-types/action-metrics.md:26`).

### 2.4 L: levelling with main, the measure only

The direction holds: keeping a pull request level with `main` is a constraint the machine holds, not a Lead's turn
(`palantir/docs/apollo/core/plans-and-constraints.md:113-119`, `palantir/docs/foundry/global-branching/core-concepts.md:83-91`). The
build (an accept carried to a new head whose patch is unchanged, one levelling loop, a merge queue only if re-levels stay
high) is the finding's opener's work in `ap` and the GitHub ruleset; this intent writes nothing to that finding and
coordinates through the store only.

- The measure: re-levels per merged pull request over a window. Re-level commits are Git facts (index class, wave 1 section
  2.2), not objects. What the store holds is a lower bound: packet reviews carried to a new head (`carry_review`) per merged
  unit. `sql_relevels(since, until)` answers merged units, packet reviews and carried reviews of the units whose merge fell
  in the window, by a new `unit.merged_at` that `merge_unit` sets and `complete_unit` leaves (M5); units merged before
  version 33 fall back to `ended_at`.
- It becomes the measure itself only when the levelling tool writes each re-level as an object or marks it on the head it
  records (W's rule); until then its read-out names the Git count of the same merges beside it.

### 2.5 Ontology: the decisions wave 2 adds

| Decision | Data | Logic | Action | Security |
| --- | --- | --- | --- | --- |
| Allow one High or irreversible act | request (verified), owner_word, hold, install, installed_artifact | the criteria of 2.2 | grant_owner_word, lift_hold, start_install, use_owner_word, revoke_owner_word, supersede_request | role lead; deliver exempt for ap deliver's installs |
| Measure waste | run, review, check_run, host | sql_waste | close_run, record_session, start_unit_review, record_check_run (ingest) | role measure gains record_check_run and sql_waste |
| Measure levelling | unit, review | sql_relevels | merge_unit (merged_at) | roles lead and measure |

Departure from wave 1 named: wave 1 section 2.5 put "granting `share` and `cost` to every role" in this version. Version 33
grants both to the roles that reach the store (dispatch, deliver, watch, measure; lead holds every function); the stage
roles keep no grant, since a stage runs in a sandbox with no store (wave 1 section 2.6, row W).

## 3. Invariants and their checks

1. Every `lift_hold` of version 33 carries a `lift_word` whose request is verified and names its record:
   `sql_owner_words` row `holds_lifted/without_word` = 0 for lifts after install.
2. Every `start_install` not by role deliver names a word for its file: read with `ont log` by actor role beside
   `installs_by_word`.
3. One request grounds at most one live word, and a request that grounds one is not superseded (G1, G3).
4. `ont schema check` clean; `ont schema plan` breaking no, uncovered 0 (PROOF.md); `./check` green with
   `ci/check-schema-use.py`, `ci/check-content.py`, `crates/ap/tests/roles.rs` and `ontology/rehearsal.sh`.
5. `sql_waste` over a window after install agrees within 5% with the reference of open point 5 for timeouts, families and
   checks.

## 4. Units in order

This record and its proof (`docs/designs/lifecycle-ontology-wave-2/`) merge first, through their own pull request with a
cross-family `ap review` and `ap gate merge`, so that every unit below reads them on `main`.

| Unit | Repository | Class, lane | Write set | Criteria |
| --- | --- | --- | --- | --- |
| lo-w2-schema | lifecycle-platform | contract, objective | `ontology/work.schema.json` (version 33: `make_v33.py` of this record's directory over version 32, output sha256 56ea63e4), `ontology/README.md` (Version 33), `ontology/rehearsal.sh` (the lift with a word, the check with `ended_at`), `specs/ap/roles.md` R2, `specs/ap/request.md` (the refusal `request_grounds_word`), `crates/ap/tests/roles.rs`, `crates/ap/src/unit/drive.rs` and `crates/ap/src/unit/page_review.rs` (the new optional fields of the generated `CloseRun` and `StartUnitReview` left absent), `content/runtime-references/ONTOLOGY-USE.md`, `content/SHA256SUMS` | f9bfeab5, a8d30ae0, f556ff30 |
| lo-w2-declare-cloud | store | effect, objective | one `declare_host` of the host `cloud` (the policy's key), before lo-w2-measure's merge is installed | f556ff30 |
| lo-w2-writers | lifecycle-platform | contract, objective, after lo-w2-schema | `crates/ap/src/run.rs`, `crates/ap/src/review.rs`, `crates/ap/src/unit/drive.rs`, `crates/ap/src/unit/page_review.rs`, `crates/ap/src/unit/page_write.rs` (durations of `close_run`, families, the author's run), `crates/ap/tests/run.rs`, `crates/ap/tests/review.rs`, `crates/ap/tests/unit_run.rs`, `crates/ap/tests/unit_review.rs`, `crates/ap/tests/unit_write.rs` (`ci/check-spec-trace.py` asks a test for each new requirement), `specs/ap/run-object.md`, `specs/ap/unit-run.md`, `specs/ap/unit-review.md`, `specs/ap/review.md`, `crates/ap/README.md` | f556ff30 |
| lo-w2-measure | lifecycle-platform | contract, objective, after lo-w2-schema and lo-w2-declare-cloud | `crates/ap/src/measure.rs`, `crates/ap/src/measure/**` (end state and seconds of stage records, the checks ingest), `crates/ap/tests/measure.rs`, `crates/ap/tests/run.rs` (the test of `specs/ap/run-object.md` R16 runs the pass: it sets `AP_CHECKS_LOG` to its own file), `crates/ap/tests/roles.rs`, `specs/ap/measure.md`, `specs/ap/run-object.md`, `crates/ap/README.md`, `map.json` | f556ff30 |
| lo-w2-skill | lifecycle-platform | contract, objective, after lo-w2-schema | `content/skills/lead/SKILL.md`, `content/skills/lead/references/judging.md` (the owner's word: when, how, the refusal and its way out), `content/SHA256SUMS` | f9bfeab5 |
| lo-w2-install | host | effect, objective, after the four | install work@33 and `ap` from the merged commits by `ap deliver` with readback; first read of `sql_waste`, `sql_owner_words` and `sql_relevels`. The real-use checks (a hold lift under a word, a day of `sql_waste` beside open point 5's reference, `sql_relevels` beside the Git count) are the units' owed uses, not this unit | f556ff30 (measure) |

lo-w2-writers and lo-w2-measure both touch `specs/ap/run-object.md`, `crates/ap/tests/run.rs` and `crates/ap/README.md`:
`ap work` runs them one after the other (`specs/ap/work.md` R11), the second re-levelled on the first. lo-w2-skill is disjoint from both.

## 5. Undo

Version 33 adds types, properties, links, functions, grants and criteria, and two required parameters (`lift_hold`
`owner_word`, `record_check_run` `ended_at`); it carries no migration. Undo is a version 34 that removes the gates (the engine never installs a lower
version, `engine/specs/ont/schema-plan.md` R3), and `ap` back to the previous merged commit by `ap deliver` rollback. Words
and check runs already written stay as history.

## 6. Open points only the user can decide

1. Hold lifts: every hold lift needs the owner's word (default, the criterion's text), or only holds set on the owner's
   word (a `set_hold` that names the request), leaving holds a Lead sets on its own work to the Lead.
2. Academy acts: a lesson-day word of the teacher (no request, wave 1 F3) cannot stand for the owner's word; Academy acts
   stay audited only by wave 1's attestation (default), or the hook is turned on in lesson days for the owner's words only.
3. One message, one act (default), or one message may name several acts, each named in the grant.
4. The typed acceptance of work@33 in the proposal form of the skill ontology-engineering.
5. The reference of criterion act-rq-f556ff30: reword its check to "each measure agrees within 5% with `waste-report.py`
   run over the same population (timeouts: the stage records of the window; checks: `checks.jsonl`; families: the reviews
   ap records), with the family rule of this record" (default), or keep the script as it is and accept that the families
   row cannot agree.

## 7. Least sure of

1. Whether one owner message a day for hold lifts is borne in practice, or Leads stop setting holds to avoid it (watch
   `set_hold` counts after install).
2. Whether every runtime's first prompt can be re-read as verified (E8) when the owner gives a word as the session's first line.
3. How far the trust boundary of 2.2 is used before wave 3's re-read exists: a word whose record line does not hold its
   words is found only then.
4. Whether `sql_relevels`'s lower bound moves with the real re-levels at all before the levelling tool writes them.

## 8. The attack of revision 1 and its answers

| Finding (a1) | Answer in revision 2 |
| --- | --- |
| 1 write sets miss the generated struct literals, `rehearsal.sh`, `SHA256SUMS`, specs and tests | section 4 names each (E5, E6) |
| 2 host-install word unbound to its file, reusable, revocable after use; supersede mints a second word; duplicate or self-made verified requests | `artifact` binding, `none linked word_installs` on use and revoke, `request_grounds_word` on supersede, `record` required (G1, G3, G5); the rest stated as the trust boundary with its owner wave (2.2) |
| 3 population and family mismatch with `waste-report.py`; ingest of long commands, fractions, `cloud`, cursor; carried and stand-alone reviews | `end_state` and seconds of stage records, the intent filter, closed and not carried reviews, the ingest rules and cursor (2.3); the reference as open point 5 |
| 4 `sql_relevels` loses done units | `unit.merged_at` (2.4) |
| 5 `holds_lifted` by `set_at` | `hold.lifted_at` (2.2, invariant 1) |
| 6 E5 callers wrong; orphan durations; family mapping | E5 rewritten; 2.3 |
| 7 `share` and `cost` grants of wave 1 2.5 | granted to the store roles (2.5) |
| 8 a revoked word burns its request | the criterion counts live words only (G1) |
| 9 four citations | corrected in 2.1 and 2.2 |
| 10 the one writer of `check_run`; undeclared hosts | the ingest is the one operational writer; dispatch and lead keep their grants for `rehearsal.sh` and hand fixes; `unknown_host` (W1) |
| 11 run label, `hold` with `target` | labels follow PROOF.md revision 2; `act_unnamed` refuses an act named twice (G1) |

Round 2 (`a2.md`):

| Finding (a2) | Answer in revision 3 |
| --- | --- |
| 1 the intent filter drops a unit's runs and reviews | `sql_waste` joins the unit and filters by its intent (2.3; W4) |
| 2 `lo-w2-writers` misses the test suites of the specs it changes | `crates/ap/tests/review.rs`, `unit_run.rs`, `unit_review.rs`, `unit_write.rs` added (section 4) |
| 3 abandoned reviews counted; unit-less carried reviews; open point 5 mixes populations | verdict accept or repair only (W4); the unit-less carry stated as an over-count; open point 5 per measure (2.3, 6) |
| 4 the cursor skips refused lines | the cursor is the earlier of the pass's `--since` and the latest end less one hour; `cloud` declared before the writers' merge (2.3, 4) |
| 5 a word for a file that is not indexed; section 5; two descriptions | `unknown_artifact` (G7); section 5 names both required parameters; the descriptions corrected in `make_v33.py` |

Plan review, round 1 (review act-rq-b08a7d47, repair):

| Finding | Answer in revision 4 |
| --- | --- |
| lo-w2-writers lacked the four test files of section 4 | the unit's write set holds them; the checks ingest moved to its own unit lo-w2-measure |
| the host `cloud` declared after the writers | unit lo-w2-declare-cloud, a dependency of lo-w2-measure |
| this record not merged by any unit; the candidate not pinned | merged first through its own pull request (section 4); lo-w2-schema names the output sha256 |
| real-use checks after install | named as owed uses in lo-w2-install (section 4) |

Plan review, round 2 (review act-rq-2fc9b14a, repair): `crates/ap/tests/run.rs` runs `ap measure sessions` in the test of
`specs/ap/run-object.md` R16 and would read the host's `checks.jsonl`. Revision 5 puts it in lo-w2-measure's write set; the
ingest reads `AP_CHECKS_LOG` when set, and every test of the pass sets it.
