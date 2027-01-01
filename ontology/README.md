# ontology
`work.schema.json` declares the `work` domain for the `ont` command of the
engine, `engine/` of this repository (until the engine moved in, the
`ontology-platform` repository; the sections of older versions below name its
pins as they were): object types built from files of this host's
daily work, plus Ontology-owned program state. Files remain authoritative for
source-owned types; actions alone write the Ontology-owned types.

Versions 2 to 29 and past rehearsal logs are kept in Git history; the present types and actions are declared in
`ontology/work.schema.json`, whose member `version` is the only place of the present number.

In `work`, `installed_binaries` is the sole source and `installed_artifact`
is the sole source-owned object type: four paths under `/usr/local/bin` are
declared (`ap`, `vps-ops`, `ont`, `ont-program-pilot`), and only those that
exist become objects. All other object types are owned by the Ontology and
written only by actions. The version 1 file-indexed types, links, and
`markdown_fields` sources (`task`, `packet`, `report`, `instruction_file`,
`packet_task`, `report_task`, `report_packet`, `source_copy`, `task_states`,
`packets`, `reports`) were retired in version 29 (see Git history).

## Who may change it
Only a pull request to this repository, reviewed and merged like any source.
Nothing here is installed by merging; installation is a separate, authorized step.

## The definition of an interview item
`question` and its settle actions are built: change `ontology/contract/question.ts`, whose head says how, and never the built
parts of `ontology/work.schema.json`.

## Check
`ont schema check ontology/work.schema.json` must exit 0, `"clean":true`.

## Try a change before it ships
`ontology/try ontology/work.schema.json`, run on the host from the worktree that holds the change, restores the newest hot
dump into a scratch database `rehearse_ontology_try`, asks the copy every SQL function, every view and the newest
submissions of each action type under the installed schema, installs the candidate there and asks again. It prints one
table of the installed schema against the candidate: the changes and the heads they touch, the rows, verdicts and edits
that differ, the times, and each error by its code. It prints no stored value, opens no live store, and drops the copy
at the end and after a failure. It takes two to five minutes. Its last line says `incomplete` when the time limit left
submissions out: run it again with a higher `--limit`. A pull request that changes `ontology/work.schema.json` carries the
table in its body (`specs/ap/ci.md` R16), complete and without an error. A row that differs is what the change is for, or a fault.

`ontology/rehearsal.sh /path/to/ont` installs the file as it is in a new directory store and holds its behaviour cases:
the criteria that refuse, the edits, the answers of functions. A new version adds its cases there and rebuilds no earlier
version; the sections below that speak of an earlier schema rebuilt by the rehearsal describe how it once worked.

## The migration
`ontology/migrate <store> <before> <after>` is the executable script (mode `100755`) that delivery runs after
installing a new schema version. It runs `$ONT_BIN` (default `ont`) with `--store`, `--client migrate`, role `deliver`
and without `ONT_AGENT` or `ONT_ROLE`, applies each version step in `(before, after]` once (idempotent), and prints
`{"status":"unknown_pair"}` with exit 2 and no change when `after` exceeds `HIGHEST` or `before` is not below `after`.
`step_10` carries pre-version-10 user decisions with words into `request` objects (via `record_request` and
`set_request_aside`), and `step_45` carries the logged role of pre-version-45 `install` and lifted `hold` rows from
`ont log` (via `carry_install_role` and `carry_hold_role`) without overwriting rows that already hold a role.

## Live rules and engine limits
- `nonempty_text` matches at least one character of any kind (`^[\s\S]+$`, spaces, line breaks and non-ASCII bytes
  included), so `""` is refused `invalid_parameter` before any rule runs; `<parameter>_empty` (for example
  `cause_empty`, `evidence_empty`, `reason_empty`) is a submission-criterion refusal when an action rule checks
  emptiness itself.
- On this engine, a search filter on an optional property answers `qualified: false` as soon as one scanned object
  lacks it while `unresolved_excluded` stays `0`, so callers filter by properties every object has and compare optional
  properties after reading the objects.
- The `subject` interface is implemented by `intent`, `unit`, `finding`, `host`, `agent_session`, `trunk`, `wave`,
  `question` and `repository`; `hold`, `request` and `finding` reference it through optional `subject`
  (`subject_holds`, `subject_requests`, `subject_findings`).
- Because actions read no property through an interface, `route_request` does not refuse a closed intent (`ap request`
  checks it first) and `open_finding` does not check that a `subject` exists; `set_hold` and `route_request` enforce
  `unknown_subject`.
- Sessions measured by `ap measure sessions` are `run` objects (created with `record_session` and updated with
  `extend_session` or `measure_run`), read by `cost`, `flow` and `share` (`specs/ap/measure.md`).
- `ont_describe` and `ont_action_list` must stay within the MCP 262,144-byte response limit.

## Directories the sources must never read
`work` has no glob or `markdown_fields` source under `work/` (the version 1
sources were retired in version 29). Any future glob or `markdown_fields` source
added under `work/` must carry an `exclude` list; a pattern prunes a directory
only when it matches the directory itself, so write it per depth:
- `ws-daniel-prayer-login`, `problem-edit/context`, `problem-edit/runs`,
  `ws-replan/preparation/slices`: private or custody content.
- any directory named `wt`, `node_modules`, `.git`, or whose name starts with
  `target`, at depth 1, 2 and 3; any directory or file whose name contains
  `private`, `custody`, `student`, `oracle`, `secret` or `credential`, at every depth.
- any directory whose name begins with `edu-` (the Academy's entries, read only by the Academy's own task) at
  depth 1, 2 and 3: `/home/palantirkc/work/edu-*`, `/home/palantirkc/work/*/edu-*` and
  `/home/palantirkc/work/*/*/edu-*`.
This standing guard exists because a glob under `work/` would otherwise read those paths.
Before adding or changing a glob or its `exclude` list, enumerate matched names (no content) and
show none lies under an excluded path.

## Version 33: owner words, waste measures and relevels
Version 32 remains pinned at
`60529f423d4d2ed16a210e3981ee15a48f64ad86:ontology/work.schema.json`,
sha256 `eb3bb8a8a0fb2c62479355147fff0b97f9775a7989aa48f20417f8de1ca56770`.
Version 33 implements wave 2 of the lifecycle Ontology (`docs/designs/lifecycle-ontology-wave-2.md`, rows G, W and L):
owner words gating High and irreversible acts, object properties and SQL functions for waste and relevel measures, and
broadened read-function grants. Every value type, object type, link type, action type, view, source, function and grant
not named below reads as on version 32 in canonical JSON.

1. **Value types**: `act_class` (`key_custody`, `deletion`, `hold_lift`, `secret_removal`, `bypass_merge`,
   `host_install`), `owner_word_status` (`granted`, `used`, `revoked`) and `model_family` (`anthropic`, `google`,
   `openai`).
2. **Object type `owner_word`** (primary key from `$action_id`, owner `ontology`, title `act_class`): ties one verified,
   current `request` to one named act (`act_class`, optional `hold`, `target`, `artifact`, required `status`,
   `granted_at`, optional `used_at`, `revoke_reason`).
3. **Added and updated properties**: `hold.lifted_at` (`utc_time`, optional) and `hold.lift_word` (`ref: owner_word`,
   optional); `install.owner_word` (`ref: owner_word`, optional); `run.duration_seconds` (`integer`, optional) and
   `run.end_state` (`string`, 40 bytes, optional); `unit.merged_at` (`utc_time`, optional); `review.runtime` (`string`,
   40 bytes, optional), `review.family` (`model_family`, optional), `review.author_run` (`ref: run`, optional) and
   `review.author_family` (`model_family`, optional); `check_run.exit_code` becomes optional (`required: false`), and
   `check_run` gains optional `reason` (100 bytes) and `reported_by` (40 bytes).
4. **Link types**: `owner_word_request` (`request_owner_words`), `owner_word_hold` (`hold_owner_words`),
   `owner_word_artifact` (`artifact_owner_words`), `hold_lift_word` (`word_lifted_holds`), `install_owner_word`
   (`word_installs`) and `review_author_run` (`run_reviews`).
5. **Action types**:
   - `grant_owner_word(request, act_class, hold?, target?, artifact?)` (Lead-only): creates a `granted` `owner_word`
     after criteria `not_the_lead`, `request_unknown`, `unknown_artifact`, `words_unverified` (`words_verified` true and
     `record` present), `request_not_current`, `request_kind` (`order`, `decision`, `answer`), `word_given_already` (no
     non-revoked word linked to the request), `act_unnamed` (exactly one target form matching `act_class`),
     `hold_not_active` and `word_before_hold` (`said_at >= set_at`).
   - `revoke_owner_word(owner_word, reason)` (Lead-only): sets a granted word with no linked install to `revoked`
     (`not_the_lead`, `word_not_granted`).
   - `use_owner_word(owner_word, act_class, target)` (Lead-only): marks a granted off-store word `used` (`not_the_lead`,
     `word_not_granted`, `word_other_act`, `in_store_act`, `word_other_target`).
   - `lift_hold`: adds required parameter `owner_word`, criteria `word_not_granted`, `word_other_act`, `word_other_hold`,
     sets `hold.lift_word` and `hold.lifted_at`, and marks the word `used` with `used_at`.
   - `start_install`: adds optional parameter `owner_word`, criterion `install_needs_word` (role `deliver` passes without
     a word; any other role needs a granted `host_install` word for `$target` not yet linked by `word_installs`), and
     sets `install.owner_word`.
   - `supersede_request`: adds criterion `request_grounds_word` (refuses superseding a request linked to a non-revoked
     `owner_word`).
   - `record_session`: adds optional `end_state` and `duration_seconds`; `close_run` adds optional `duration_seconds`;
     `merge_unit` sets `unit.merged_at` to `$now`; `start_unit_review` adds optional `runtime`, `family`, `author_run`,
     `author_family`; `record_check_run` makes `exit_code` optional, requires `ended_at`, adds optional `reason` and
     `reported_by`, and adds criterion `unknown_host`.
6. **SQL functions**: `sql_waste(since, until, intent?)` (`run_minutes`, `reviews_by_family`, `checks_by_host`),
   `sql_owner_words(since, until)` (`words`, `holds_lifted`, `installs_by_word`) and `sql_relevels(since, until)`
   (`merged_units`, `packet_reviews`, `carried_reviews`).
7. **Grants**: `owner_word` is added to `read` and `derive` wherever `check_run` appears; `lead` gains
   `grant_owner_word`, `revoke_owner_word`, `use_owner_word` and the three new SQL functions; `dispatch`, `deliver`,
   `watch` and `measure` gain `share` and `cost`; `measure` gains `record_check_run`, `sql_waste` and `sql_relevels`
   (`specs/ap/roles.md` R2).

### What the store does not check
- `request.words_verified`, `request.record` and the claimed role are caller claims: the store does not re-read the
  session record line or prevent recording one line twice, and an agent claiming role `deliver` bypasses
  `install_needs_word`. Re-reading each word's record line is audited outside this version.
- Off-store acts (`key_custody`, `deletion`, `secret_removal`, `bypass_merge`, hand installs of unindexed files):
  `use_owner_word` checks the word, not the off-store act itself; an act performed without `use_owner_word` leaves no
  store object.
- That `duration_seconds` or `end_state` matches a stage record, or that `family` and `author_family` match a model name
  beyond the `model_family` enum.
- Objects written before version 33 carry no `lift_word`, `lifted_at`, `duration_seconds`, `end_state`, `family`,
  `author_family` or `merged_at`; `sql_owner_words` falls back to `hold.set_at` and `sql_relevels` falls back to
  `unit.ended_at`.

## Version 34: the merge train and CI/CD life cycle
Version 33 remains pinned at
`787ee802371994eab18d34aca2f1185cdb0e541e:ontology/work.schema.json`,
sha256 `56ea63e4214ab26084f312a7875d8555e375c751ca668a3a2d836f589b51e872`.
Version 34 implements the merge and CI/CD life cycle (`docs/designs/cicd-merge-lifecycle.md`, candidate
`docs/designs/cicd-merge-lifecycle/make_v34.py`): a shared `trunk` object per protected branch, `merge` attempts that
record requests, starts, landing permits, closes, refusals, withdrawals and installs, hosting-service check properties
on `check_run`, SQL flow and overlap functions, the `merge_queue` view, and the `train` role. Every value type, object
type, link type, action type, view, source, function and grant not named below reads as on version 33 in canonical JSON.

1. **Value types**: `merge_status` (`queued`, `started`, `closed`), `merge_mode` (`up_to_date`, `machine_merge`) and
   `merge_outcome` (`pending`, `landed`, `conflict`, `check_failed`, `head_moved`, `review_missing`, `base_moved`,
   `needs_approval`, `held`, `withdrawn`, `failed`).
2. **Object types**:
   - `trunk` (primary key from `/native_key`, owner `ontology`, implements `subject`, title `repository`): the protected
     branch of one repository (`repository`, `branch`, `tip`, optional `active_merge`, `declared_at`).
   - `merge` (primary key from `$action_id`, owner `ontology`, title `repository`): one attempt to land one reviewed
     head of a pull request (`trunk`, `repository`, `pull_request`, `head`, `review`, `head_branch`, optional `detail`,
     `unit`, `intent`, `requested_by`, optional `approved_by`, `approval_reason`, `status`, `queued_at`, optional
     `mode`, `base`, `candidate`, `candidate_tree`, `relevels`, `permitted_at`, `overlap_files`, `overlap_guarded`,
     `queued_seconds`, `started_at`, `check_conclusion`, `check_seconds`, `outcome` starting `pending`, optional
     `merged_commit`, `landing_seconds`, `closed_at`, `install`, `install_seconds`, `installed_at`).
3. **Added properties on `check_run`**: optional `repository`, `head`, `event`, `external_id`, `conclusion`,
   `queued_seconds`, `pull_request` and `run_kind` (`run` or `job`).
4. **Link types**: `merge_trunk` (`trunk_merges`), `trunk_active_merge` (`active_on_trunks`), `merge_review`
   (`review_merges`), `merge_for_unit` (`unit_merge_requests`) and `merge_install` (`install_merges`).
5. **Action types**:
   - `declare_trunk(trunk, repository, branch, tip)` (Lead-only): declares a trunk once (`trunk_exists`).
   - `request_merge(trunk, repository, pull_request, head, review, unit?, intent?, head_branch, requested_by, approved_by?, approval_reason?)`:
     creates a `queued` `merge` with `outcome` `pending` after criteria `unknown_trunk`, `review_not_accepting`,
     `review_same_family`, `held`, `unit_held`, `approval_not_the_leads`, `already_landed`, `not_approved`,
     `head_not_reviewed`, `unit_intent_required`, `merge_open` and `unit_not_accepted`.
   - `start_merge(merge, trunk, review, unit?, intent?, mode, base, candidate, candidate_tree, overlap_files, overlap_guarded, relevels, queued_seconds)`:
     starts the oldest queued merge and writes `trunk.active_merge` (`not_the_train`, `trunk_differs`,
     `merge_not_queued`, `parameters_differ`, `review_not_accepting`, `unit_held`, `unit_not_accepted`, `trunk_busy`,
     `base_moved`, `not_first`, `overlap_needs_approval`, `held`).
   - `permit_landing(merge, trunk, review, unit?, intent?)`: records `permitted_at` immediately before landing
     (`not_the_train`, `trunk_differs`, `merge_not_started`, `parameters_differ`, `review_not_accepting`, `held`,
     `unit_held`, `unit_not_accepted`).
   - `close_merge(merge, trunk, outcome, merged_commit?, check_conclusion?, check_seconds?, landing_seconds, detail?)`:
     closes a started merge, clears `trunk.active_merge` and updates `trunk.tip` on `landed` (`not_the_train`,
     `trunk_differs`, `merge_not_started`, `outcome_not_a_close`, `landed_not_permitted`, `landed_needs_check`,
     `landed_not_the_candidate`, `landed_needs_commit`).
   - `refuse_merge(merge, outcome, overlap_files?, overlap_guarded?, detail?)`: closes a queued merge the train cannot
     start (`not_the_train`, `merge_not_queued`, `outcome_not_a_refusal`).
   - `withdraw_merge(merge, requested_by)`: closes a queued merge as `withdrawn` (`merge_not_queued`,
     `not_the_requester`).
   - `sync_trunk(trunk, tip)`: records a branch tip moved outside the train while no merge holds the trunk
     (`not_the_train`, `unknown_trunk`, `trunk_busy`).
   - `mark_merge_installed(merge, install?, install_seconds)`: marks a landed merge installed (`merge_not_landed`,
     `install_not_closed`).
   - `record_check_run`: gains the eight optional hosting-service parameters (`repository`, `head`, `event`,
     `external_id`, `conclusion`, `queued_seconds`, `pull_request`, `run_kind`).
6. **SQL functions and views**:
   - Functions: `sql_merge_queue()`, `sql_merge_flow(since, until, repository?)`, `sql_ci_flow(since, until, repository?)`
     and `sql_write_set_overlap()`.
   - Updated `sql_waste`: filters `coalesce(c.run_kind, 'run') = 'run'` so a hosting-service workflow run is counted once
     and its `job` rows are not double-counted.
   - View: `merge_queue` (queued and started merges ordered by `queued_at` ascending).
7. **Grants**: `merge` and `trunk` are added to `read` and `derive` wherever `install` appears; `lead` keeps every
   action and function; `dispatch` gains `request_merge`, `withdraw_merge`, `sql_merge_queue` and
   `sql_write_set_overlap`; `deliver` gains `mark_merge_installed`; `watch` gains `sql_merge_queue` and
   `sql_write_set_overlap`; `measure` gains `sql_ci_flow`, `sql_merge_flow` and `sql_merge_queue`; new role `train`
   (after `measure`, before stage roles, also admitted for `uid:0` in `deploy/roles.json`) holds actions `close_merge`,
   `merge_unit`, `open_finding`, `permit_landing`, `refuse_merge`, `start_merge`, `sync_trunk` and functions
   `sql_merge_flow`, `sql_merge_queue` (`specs/ap/roles.md` R2).

### What the store does not check
- That `tip`, `candidate`, `candidate_tree`, `merged_commit` or `check_conclusion` match the hosting service: the merge
  train reads the real branch and builds deterministic candidates (`specs/ap/merge.md`), and GitHub branch rulesets
  enforce the required checks independently.
- Role isolation among root callers: `train` is a claimed role against `deploy/roles.json`, guarding against mistakes
  rather than isolating root processes.
- `mark_merge_installed` without an `install` object (used for repositories `ap deliver` only checks out) trusts the
  caller's `install_seconds`.

## Version 35: role-less work functions
Version 34 remains pinned at
`118f7e09c7d0d04b1cc7c3f487f643bfcd67f978:ontology/work.schema.json`,
sha256 `323c8371ee4e88023131766ab8fda79b689f17360d0d80ecc78281839d6bf070`.
Version 35 grants every function of the `work` domain that `lead` holds on the role-less grant `grants[0]` so callers
can invoke `work`-domain functions without setting `ONT_ROLE`. Every value type, object type, link type, action type,
view, source, function and role-named grant reads as on version 34 in canonical JSON; only `version` (`35`) and
`grants[0].functions` change.

1. **Grants**: `grants[0]` (principal `agent`, no `role`, `scope` `{}`, `actions` `[]`) gains all 21 sorted functions
   of the `work` domain (`cost`, `flow`, `horizon`, `share`, `sql_check_host`, `sql_ci_flow`, `sql_cost_by_role`,
   `sql_merge_clearance`, `sql_merge_flow`, `sql_merge_queue`, `sql_open_sessions`, `sql_owner_words`,
   `sql_release_plans`, `sql_relevels`, `sql_route_model`, `sql_stop_disposition`, `sql_unit_trace`,
   `sql_units_owing_use`, `sql_waste`, `sql_work_brief`, `sql_write_set_overlap`, `specs/ap/roles.md` R1).
2. **Scope and boundaries**: SQL functions continue checking their view reads against the applying grants (engine
   `fn.md` R40), and `grants[0]` already holds `read` on every `work` object type, so no new data becomes readable.
   Because a grant without `role` applies to every call (`action.md` R114, `schema-language.md` R29), stage roles
   inherit these read-only function grants too (intended; stages still apply no actions and remain isolated by their
   view and door). The `academy_memory` domain is unchanged and stays role-checked (`ONT_ROLE=academy`).

### What the store does not check
- Role isolation among root callers: `grants[0]` covers read-only `work` functions only; actions remain role-checked
  against `deploy/roles.json`, and `academy_memory` keeps its own schema grants.

## Version 36: `carry_review` copies merge fields
Version 35 remains pinned at
`d08487c87080750432ff966c8b30237b05a2d45d:ontology/work.schema.json`,
sha256 `7c59fb8de5f3aa9bb7ee8dadabf0a61a42c04e000ec86ea2df956cfe6431c342`.
Version 36 changes one rule (`carry_review.rules[0].set`) and the version number (`36`); every value type, object type,
link type, view, source, function, grant, and every other action type (as well as `carry_review`'s parameters and
`submission_criteria`) reads as on version 35 in canonical JSON.

1. **`carry_review`**: `rules[0].set` adds plain copies of five optional properties from `$review` alongside `model`,
   `effort`, `prompt`, `prompt_sha256`, `repository`, `unit`, `report` and `report_sha256`:
   `pull_request` (`$review.pull_request`), `family` (`$review.family`), `author_family` (`$review.author_family`),
   `runtime` (`$review.runtime`) and `author_run` (`$review.author_run`).
2. **Merge train compatibility and refusal behavior**: because the carried review now carries `pull_request`, `family`
   and `author_family`, `ap merge request` finds it as the head's closed accepting packet review of the pull request,
   and `request_merge`'s `review_not_accepting` and `review_same_family` criteria hold as they do for the review carried
   (`specs/ap/merge.md` R2). When `$review` lacks any of the five copied properties, the engine refuses `carry_review`
   with `rule_value_unavailable` (naming `parameter: "review"` and the missing `property`): `ap unit run` falls back to
   a verifier round (`specs/ap/unit-run.md` R37), and `ap review start` returns `store_refused` (`specs/ap/review.md` R4).

### What the store does not check
- That `$review.family` and `$review.author_family` differ during `carry_review`: `carry_review` copies them verbatim,
  and `request_merge`'s `review_same_family` enforces cross-family separation when a merge is requested.
- That the unit's patch between the carried review's head and the new head is unchanged (`ap unit run` and
  `ap review start` enforce patch byte-equivalence before applying `carry_review`).

## Version 37: a same-family review admitted by the policy
Version 36 remains pinned at
`95242163941505701dd04a2495d47f64a16cd7bf:ontology/work.schema.json`,
sha256 `d4dfa86b3d957942976a5f4d6092fcb8f5b24b1f70471bd2063f93b89df4b6fd`.
Version 37 admits a review on the judged work's own model family when the policy admitted it at the start of the
look. Why: the user's word of 2026-12-11 (request `act-rq-9fe96dbbf330b4caa049c653eba752d7`) that a same-family review
is allowed while every other family reads under `quota_routing.min_remaining_percent`. The admission is decided once,
at the start of the look, and recorded on the review, so that a merge reads a fact of the review and not the quota of
its own moment (a quota reset between the look and the merge does not refuse a review admitted before it). Every
value type, link type, view, source, function, grant, every other object type and action type, and every other
criterion and rule reads as on version 36 in canonical JSON.

1. **`review.same_family_admitted`** (`boolean`, optional): the look ran on the judged work's own model family because,
   at its start, the policy admitted it (`routing.cross_family` false, or every other family under
   `quota_routing.min_remaining_percent`).
2. **`start_unit_review`**: the optional parameter `same_family_admitted` (`boolean`), set on the review as given and
   left unset when absent. `ap unit run` passes it for a unit's verifier look on the author's family
   (`specs/ap/unit-run.md` R19); a page look and `ap review start` pass nothing.
3. **`carry_review`**: the same optional parameter, set on the carried review as given (a rule value
   `$review.same_family_admitted` would refuse `rule_value_unavailable` for every review without it), guarded by the
   new criterion `carried_admission_not_on_review`, which refuses the parameter `true` unless the carried review holds
   it `true`. `ap unit run`'s carry (`specs/ap/unit-run.md` R37) passes `true` exactly when the carried review holds
   `true`, and nothing otherwise.
4. **`request_merge`**: the criterion `review_same_family` keeps its code, its message and its guard (`$review` exists,
   `family` and `author_family` present) and passes when the two families differ or the review holds
   `same_family_admitted` `true`. Its kept message reads "recorded and differ"; it is shown only on a refusal, where it
   still names what a review without the record needs. `request_merge` gains no parameter, `merge` no property.

### What the store does not check
- That the policy did admit the look: `same_family_admitted` is the caller's record (`ap unit run` reads the policy and
  the quota snapshot at the start of the look, `specs/ap/policy.md` R22). How `family` and `author_family` are recorded
  is unchanged.
- How to restore version 36's behaviour without a schema change: `ap` passes nothing, and every review then reads as
  on version 36.

## Version 38: the write-set overlap reads drafts and names the states
Version 37 remains pinned at
`b6e061d19ff5a212a47d3ed93bd28ebdd5bb8013:ontology/work.schema.json`,
sha256 `4ff39643b12b66515e83148a29e43a1d0d5e3ad349bca1920c91c437569a33ea`.
Version 38 lets `sql_write_set_overlap` see a unit still in `draft`. Why: two units of different intents that were
meant to change the same file, one of them a draft after an amend and the other running, read `[]` in
`ap status --sql-brief` because the function read only `ready`, `running`, `accepted` and `stopped` units, so a Lead had
no row to order the pair by `depends_on`. Every value type, link type, view, source, grant, every other function,
object type and action type, criterion and rule reads as on version 37 in canonical JSON; only `version` (`38`) and
the function `sql_write_set_overlap` differ.

1. **`sql_write_set_overlap()`** keeps no parameter. It reads units in the states `draft`, `ready`, `running`,
   `accepted` and `stopped`; a unit with an empty write set joins no pattern and so is in no row. Its row gains two
   strings, `state` and `other_state`, the states of `unit` and `other_unit` (the unit with the smaller key is `unit`),
   so a Lead reads which of the pair is in flight. Pairs within one intent stay out, as does a pair of another
   repository. The function returns at most 50 rows, ordered by `unit`, `other_unit` and `pattern`; rows past 50 are not
   returned (`ap status --sql-brief` keeps the first pattern of each pair among them, `specs/ap/status.md` R58).

### What the store does not check
- That a pair is ordered: no action refuses `ready_unit` for a row of this function; the Lead orders the pair by
  `depends_on`.

## Version 39: a host's readings
Version 38 remains pinned at
`e92552c60aa1591e5c4396f47769d76b8b0f3d27:ontology/work.schema.json`,
sha256 `f2e9b945b217ce2d1608448b7d79101e0c2f5d2661cf9d527f47d9f2ef6c5fd3`.
Version 39 adds the action type `record_host_readings`, granted to `lead` and `dispatch`. Why: the host object of the
PC declares `cpus`, `load_x100`, `available_mb` and `observed_at` (`specs/ap/run.md` R76), but no action wrote them, so
placement had no reported state to read. Every value type, link type, view, source, function, object type, every
other action type and every other grant reads as on version 38 in canonical JSON; only `version` (`39`), the added
action type and the `actions` of the grants of `lead` and `dispatch` differ.

1. **`record_host_readings(host, node, machine, declared_at, cpus, load_x100, available_mb, observed_at)`**, all
   required: one `create_or_modify_object` of `host` that sets the eight members. The caller passes the declaration
   it read (`node`, `machine`, `declared_at`), so a host this action creates is declared as the caller read it.
   Criterion `declaration_changed` refuses when the host exists and its `node`, `machine` or `declared_at` differ from
   the parameters (a `declare_host` came between the read and the apply); criterion `older_reading` refuses when the
   host exists, holds an `observed_at`, and the parameter `observed_at` is strictly older. Both evaluate for a missing
   host: `all` stops at the false `exists`, and `present` guards a host without a reading (engine
   `specs/ont/action.md` R71, R77, R85). An equal `observed_at` is applied.

### What the store does not check
- That the readings are true: the store records what the caller's probe read.
- That a reading is fresh: a reader compares `observed_at` with its own clock (`specs/ap/run.md` R76).

## Version 40: ready without looks of a change that will exist as a diff
Version 39 remains pinned at
`b832a04446881d1d4dee8ed6731e5126ae9bd964:ontology/work.schema.json`,
sha256 `338b471eceaf1231968adf2af48724ac5eec0f6fa475920d0382d236267cc10d`.
Version 40 changes only the submission criteria of `ready_unit`. Why: a unit with a repository is reviewed once, on
its diff, by the packet review that `accept_unit` asks (`head_not_reviewed`), and a look at its page before the change
exists repeated that review on a description (the user's acceptance of the schema change, 2026-12-14). Every value type,
link type, view, source, function, object type, every other action type and every grant reads as on version 39 in
canonical JSON; only `version` (`40`) and the two criteria below differ.

1. **`plan_not_reviewed` is removed.** No plan review is asked of a unit to be made ready. `plan_digest` and
   `plan_reviewed` stay stored and `mark_plan_reviewed` still writes them; the design record's review
   (`design_not_reviewed`, judged by `ap`, `specs/ap/unit.md` R53) is unchanged.
2. **`page_not_reviewed` is narrowed** to a unit without a repository: its `all` gains `{"none": [{"present":
   "$unit.repository"}]}` after `exists`. A unit without a repository has no diff and no packet review and ends by
   `complete_unit`, so its page is the whole change and keeps its look; a unit with a repository is no longer refused
   for want of one. Its code, message, place and the rest of its condition are as on version 39.

### What the store does not check
- That a unit with a repository is reviewed: `accept_unit`'s `head_not_reviewed` asks a closed accepting packet review
  of the head before a merge, as before.

## Version 41: owed uses of open intents only
Version 40 remains pinned at
`13ba44d0a610aed88257e4181b4c1c76432e7de8:ontology/work.schema.json`,
sha256 `7b3e2e06b2663369e8cd4ead5031d6aac7f80460cb7992a0e26a72b4b3274486`.
Version 41 changes only the function `sql_units_owing_use`. Why: an owed use of an intent that is met or retired is
closed by rule, not by a run, so a reader of owed uses asked for the open ones and filtered the rest by hand. Every
value type, link type, view, source, object type, action type, grant and every other function reads as on version 40
in canonical JSON; only `version` (`41`) and the function's `sql` and `description` differ.

1. **`sql_units_owing_use` leaves out a unit whose intent is met or retired.** A merged unit with a required `use`
   and no `used_at` is listed unless an `intent` object whose key is the unit's `intent` reference has the status
   `met` or `retired` (`NOT EXISTS` over `object_intent`). A unit without an intent, or whose intent is not in the
   store, stays listed with its `intent_key` as before. Its parameters (none), its returned struct (`unit_key`,
   `intent_key`, `class`, `use`, `merged_commit`, `ended_at`), its order (`ended_at`, then the unit's key) and its
   `answer_bytes` are as on version 40.
2. **Who may call it.** The text now reads the view `object_intent` too; `grants[0]` (no role, scope `{}`) already reads
   every `work` object type, so every caller that could call it on version 40 still can (engine `specs/ont/fn.md` R40).

### What the store does not check
- That the uses left out were made: closing them, or recording them, is the Lead's act (`record_use`).
- `sql_work_brief`'s `units_owing_use` counts per listed intent as before; it lists intents `draft` and `confirmed`.

## Version 42: waves, questions, decisions and repositories
Version 41 remains pinned at
`06b58b853fe523cf3c842996304c88f3373c3b17:ontology/work.schema.json`,
sha256 `4e254e9e6762b4b491e864cfae448e5cd2add71b7df392b130db21e8acfa659b`.
Version 42 only adds. Why: what a wave is, which questions are owed and to whom, what a Lead decided within a wave,
and which paths of a repository are generated or shared change in the world and were read from files and session
text; one store call now answers each (corpus: `palantir/docs/foundry/ontology/ontology-structural-guidance.md:20-24`,
`:73-76`; `ontology-anti-patterns.md:196-205`, `:349-360`; `dynamic-scheduling/scheduling-overview.md:28-32`).
`session_event`, `release_plan`, `disposition`, `sql_release_plans`, `sql_stop_disposition` and the integer
`unit.wave` read as on version 41.

1. **Value types** `wave_state` (`planned`, `running`, `blocked`, `done`), `question_target` (`user`, `design_lead`),
   `question_class` (`decision`, `parked_act`, `clarification`, `reminder`), `question_state` (`open`, `answered`,
   `withdrawn`) and `decision_kind` (`departure`, `choice_where_silent`, `waive`, `defer`, `repair_route`,
   `approval_with_reason`, `review_verdict`, `request_routing`, `finding_triage`, `scope_split`, `escalation`).
2. **Object types**, each Ontology-owned, keyed `/native_key`, every property described:
   - `wave` (implements `subject`, title `design_heading`): `intent`, `number`, `priority`, `design_path` (300),
     `design_heading` (200), `design_digest`, `limits` (200), `opened_by` (a request), `opened_at`, `state`
     required; `plan_digest`, `lead_session` (64), `lead_lease_until`, `limits_extra` (600), `ended_at`,
     `end_reason` (600) optional. Links `wave_intent`, `wave_opened_by`.
   - `question` (implements `subject`, title `text`): `from` (64), `to`, `class`, `state`, `text` (1200), `asked_at`
     required; `intent`, `wave`, `unit`, `default_answer` (600), `answer` (1200), `answered_by_request`,
     `answered_by_session` (64), `command`, `readback`, `undo` (600 each), `due_at`, `answered_at` optional. Links
     `question_intent`, `question_wave`, `question_unit`, `question_answered_by_request`.
   - `decision` (title `statement`): `wave`, `kind`, `statement` (600), `reason` (600), `basis` (300), `session`
     (64), `at` required; `unit` optional. Links `decision_wave`, `decision_unit`.
   - `repository` (implements `subject`, title `name`): `name` (200), `updated_at` required; `generated_paths`,
     `shared_doc_paths` (arrays of `write_pattern`) optional.
3. **Optional properties** `unit.wave_ref` (a reference to a wave, link `unit_wave`, beside the integer `wave`),
   `intent.priority` (written by `amend_intent_metadata`'s new optional parameter `priority`) and
   `credit_pool.soft_used_pct`, `hard_used_pct`, `reserve_floor_pct`, `budget_floor_usd_micros` (integers, written by
   `upsert_credit_pool`'s four new optional parameters; an absent one leaves the stored value).
4. **Actions**, granted to `lead` alone:
   - `open_wave`: creates a `planned` wave of an open intent by a current request (`wave_exists`, `intent_closed`,
     `by_not_current`).
   - `take_wave`: sets the wave `running` with `lead_session` and `lead_lease_until`, and the intent's
     `lead_session` and `lead_named_by`, by a current request of kind order, decision or delegation (`wave_unknown`,
     `wave_done`, `intent_differs`, `intent_closed`, `by_not_the_users_word`, `lease_not_ahead`; `leased_to_another`
     while another session's lease runs).
   - `block_wave`: a planned or running wave becomes `blocked` with `end_reason` (`wave_not_live`); `take_wave` runs
     it again.
   - `close_wave`: a wave not done becomes `done`, `ended_at` and `lead_lease_until` now, `end_reason` given.
   - `ask_question`: creates an `open` question (`question_exists`; `intent_unknown`, `wave_unknown`, `unit_unknown`
     for a named absent object; `parked_act_unnamed` when a parked act lacks `command`, `readback` or `undo`).
   - `answer_question`: an open question becomes `answered` (`question_not_open`); one `to` the user needs `by`, a
     current request whose words are verified (`by_not_the_users_word`), one `to` the design Lead the answering
     `session` (`session_missing`).
   - `withdraw_question`: an open question becomes `withdrawn`, its reason in `answer`, with the session and the time.
   - `record_decision`: creates a decision of an existing wave (`decision_exists`, `wave_unknown`, `unit_unknown`).
   - `upsert_repository`: creates or updates a repository with `updated_at` now.
5. **Functions** of kind sql, granted on `grants[0]` (no role), `lead` and `dispatch`:
   - `sql_wave_brief(wave)`: one row of the wave (none for an unknown key) with its intent, number, priority, state,
     design section and digests, lease, limits, and the counts `units`, `units_open`, `units_merged`,
     `open_questions`, `open_user_questions`, `decisions` and `active_holds`. A unit is of the wave when its
     `wave_ref` names it, or, without `wave_ref`, when its integer `wave` is the wave's `number` and its intent the
     wave's.
   - `sql_wave_result(wave)`: rows `{kind, key, state, detail, at}` of the wave, its units (`detail` the merged
     commit), its decisions (the statement) and its questions (the answer, else the text), ordered by kind, time, key.
   - `sql_open_questions(to?, wave?)`: the open questions, of one target and one wave when given, the earliest
     `due_at` first (none last), then `asked_at` and key.
6. **Grants**: the four types join `read` and `derive` of `grants[0]` and `read` of every role grant that lists an
   action.

### What the store does not check
- No action of version 42 writes `unit.wave_ref`: `add_unit` and `amend_unit` are built by `ap` as typed requests, so
  a parameter there waits for the verb that sets it; until then a unit is placed in a wave by its integer `wave`.
- That a lease is honoured off the store: `take_wave` refuses another session only while the lease runs.
- That a question's `command`, `readback` and `undo` are right, or that a decision's `basis` exists.
- Ordinary properties cannot be cleared (engine `action.md` R73): `close_wave` ends the lease by setting
  `lead_lease_until` to the close, and keeps `lead_session` as the last session that led.

## Version 43: the queue of ready units
Version 42 remains pinned at
`eae5fdd07c91ebf8b0a516c132ec8545f9c87a74:ontology/work.schema.json`,
sha256 `6a6bd3de37bd0776c66ad1f186ae9bae8c8144648ffbe9792c17a780cd6f733f`.
Version 43 only adds the function `sql_next_units`. Why: which ready unit may start now, and on what each other one
waits, was read by a Lead from `sql_write_set_overlap`, holds, pools and the order of waves by hand; one deterministic
store call now answers it, so the order of work is a query and not a judgement (corpus:
`palantir/docs/foundry/dynamic-scheduling/scheduling-overview.md:28-32`). Every value type, link type, view, source,
object type, action type and every other function reads as on version 42 in canonical JSON; only `version` (`43`), the
added function and the `functions` of four grants differ.

1. **`sql_next_units()`**, kind sql, no parameter, returns an array of `{unit, intent, wave, repository, priority,
   ready_at, decision, constraint, blocker, queue_pos}` (`answer_bytes` 262144). It reads every unit in state `ready`
   with a non-empty `repository`, ordered by `priority`, then `ready_at` (none first), then key; `queue_pos` is the
   row's place in that order, from 1. A unit's wave is the wave its `wave_ref` names, or, without `wave_ref`, the wave
   of its intent whose `number` is its integer `wave` (as `sql_wave_brief` reads it; `""` for none); its `priority` is
   the wave's priority, else its intent's `priority`, else 99. `decision` is `wait` when one of the constraints below
   holds, the first that holds giving `constraint` and `blocker`; else `start_now` with both `""`:
   - `held`: an active hold whose `unit` or `subject` is the unit, whose `intent` or `subject` is its intent, or whose
     `subject` is its wave; `blocker` the hold's key (the smallest).
   - `dependency_not_merged`: a unit of its `depends_on` that is not in the store in state `merged` or `done`;
     `blocker` that unit's key (the first in `depends_on`).
   - `write_set_overlap`: its write set meets that of another unit of the same repository in state `running`,
     `accepted` or `stopped`; `blocker` that unit's key (the smallest).
   - `write_set_wait`: its write set meets that of another `ready` unit of the same repository whose (`ready_at`, key)
     is strictly smaller; `blocker` that older unit's key (the oldest). It holds whatever that older unit waits on, so
     a younger unit never starts while an older one it meets is ready.
   - `pool_hard`: a credit pool whose `provider` is the `runtime` of the unit's `implementer` or `verifier` holds
     `hard_used_pct` and `remaining_pct`, and `100 - remaining_pct >= hard_used_pct`; `blocker` the pool's key (the
     smallest).
   - `pool_soft`: as `pool_hard` with `soft_used_pct`, when the unit's priority is above 1.

   Two write sets meet as in `sql_write_set_overlap`: the same pattern, or one pattern `<dir>/**` holding the other.
   A meeting is not counted when the paths both hold (the narrower pattern) are a path, or lie under a `<dir>/**`
   path, of the repository's `shared_doc_paths` or `generated_paths` (the `repository` object whose key or `name` is
   the unit's `repository`).
2. **Grants**: `sql_next_units` joins the `functions` of `grants[0]` (no role), `lead`, `dispatch` and `watch`. The text
   reads `object_unit`, `object_wave`, `object_intent`, `object_repository`, `object_credit_pool` and `object_hold`,
   each in `read` of those grants (engine `specs/ont/fn.md` R40).

### What the store does not check
- That a unit is started in this order: no action refuses `start_unit` for a row that says `wait` (`start_unit`
  keeps its own `held` and `dependency_not_merged`); `ap unit run` and `ap work` do not yet read the function.
- A hold on a host: a unit names no host, so such a hold is not read here.
- That a pool's numbers are fresh: a pool without `remaining_pct` holds no unit; one written `-1` (unknown) reads
  as used past every threshold, and so holds.

## Version 44: nine restricted properties
Version 43 remains pinned at
`b9ce42418e7181a280614daf8ce08267eb5c0073:ontology/work.schema.json`,
sha256 `cf9ecb22d37a3c17b41a293a94cfe330b5a7777bc49b0b84f1a5281c38c7caa5`.
Version 44 only marks. Why: a user's own words, an agent's reading of them, the free text of holds, questions, units
and intents are private text that a read for an outside model must never carry, and a reader that left them out by
hand could forget one; the store now leaves them out of every export read (corpus:
`palantir/docs/foundry/object-permissioning/object-security-policies.md:20-26`;
`palantir/docs/foundry/security/property-security-markings.md:9-25`). Every value type, link type, view, source,
function, action type and grant reads as on version 43 in canonical JSON; only `version` (`44`) and the member
`restricted: true` (engine `specs/ont/schema-language.md` R36) on nine properties differ:

| Object type | Restricted properties |
| --- | --- |
| `request` | `words`, `reading` |
| `hold` | `effect`, `lift_reason` |
| `question` | `text`, `answer` |
| `unit` | `notes`, `stop_detail` |
| `intent` | `notes` |

1. **A read without `export`** answers each of the nine as on version 43: `ap`, the Lead and every role read them as
   before, and no action, criterion, function or view changes.
2. **A `get` or `search` with `export: true`** (engine `specs/ont/read-sql.md` R44) answers none of the nine; a `where`
   or `select` naming one is refused `restricted_property_in_export`. A `log` with `export: true` is refused
   `export_forbidden_on_log`: a row's parameters are the raw words of a call, so a reader for an outside model drops
   the parameters that write one of the nine (`evals/batch/README.md`).

### What the store does not check
- That a reader for an outside model asks `export: true`: the batch builders of `evals/batch/` do; the mark is no
  grant and hides nothing from a read without it.
- Text copied from one of the nine into another property (a finding's summary, a criterion's evidence) is not
  marked by the copy.

## Version 45: the role of an act and the class of its word
Version 44 remains pinned at
`a45f897ecde5946af5378a62260148c391b1e7fd:ontology/work.schema.json`,
sha256 `7605ce89e74225b579d99dbb82baf7c798d42de97a3c33eb358f118b28fd7f96`.
Version 45 lets `sql_owner_words` class every install and every hold lift as needing an owner's word or not. Why: the
measure of High acts without a word counted every install without a word, those of `ap deliver` (which need none,
`install_needs_word`) with those of a Lead, so the Lead reading it could not tell an act that skipped its word from one
that needed none. Every value type, link type, view, source and every object type, action type, function and grant
not named below reads as on version 44 in canonical JSON; `version` is `45`.

**The rule.** An install and a hold keep the role that applied the act: `start_install` and `lift_hold` write it, by
their rule, from `$actor.role` (engine `specs/ont/action.md` R120: the role the action log records for the call's
actor, a claim, R12 and R13). An act **needs a word** (`needs_word`) unless that role is `deliver`; with the role
`deliver` it needs none (`no_word_needed`). A row without a role needs a word. The rule is the one `install_needs_word`
judges at apply (role `deliver` passes without a word); it is written here and in no file of `specs/ap`.

**The label.** `role_from` says where the role came from: `rule`, written by the action's rule at the act; `log`,
carried by `ontology/migrate` from the action log for a row written before this version. A `log` role is a claim: it
is the role the log keeps for the row's own `start_install` or `lift_hold` apply, as that apply claimed it.

1. **Value types** `role_source` (`rule`, `log`) and `word_class` (`needs_word`, `no_word_needed`).
2. **Properties**: `install.role` and `hold.role` (`string`, 40 bytes, optional) and `install.role_from` and
   `hold.role_from` (`role_source`, optional).
3. **`start_install`** sets `role` to `$actor.role` and `role_from` to `rule` on the install it creates;
   **`lift_hold`** sets them on the hold it lifts. Their parameters, criteria (`install_needs_word` among them) and
   every other value they write are as on version 44, and so is who may apply them.
4. **`carry_install_role(install, role)`** and **`carry_hold_role(hold, role)`** (roles `deliver`, which
   `ontology/migrate` claims, and `lead`, which holds every action type, `specs/ap/roles.md` R2): set `role` (the
   parameter, `nonempty_text`, 40 bytes) and `role_from` `log` on one install, or on one hold whose status is
   `lifted`, that has no role. Criteria: `unknown_install` (the install exists) or `hold_not_lifted` (the hold exists
   and is lifted), and `role_kept` (the row has no role: a row that has one is never changed). Only
   `ontology/migrate` applies them. They are two actions, not one: a rule edits the object of a parameter the request
   supplies (engine `specs/ont/action.md` R108), so one action cannot edit an install or a hold as the call chooses.
5. **`sql_owner_words`** adds two measures and one optional parameter; its parameters `since` and `until`, its
   returned struct, its order and every row of its version 33 measures (`words`, `holds_lifted`,
   `installs_by_word`) are as on version 44:
   - `installs_by_class`: the installs started in the window (`started_at`, as `installs_by_word`);
   - `holds_lifted_by_class`: the holds lifted in the window (`coalesce(lifted_at, set_at)`, as `holds_lifted`);
   each counted by the key `<class>/<word>/<role_from>`: class `needs_word` or `no_word_needed` by the rule above,
   word `with_word` or `without_word` (`install.owner_word`, `hold.lift_word`), and `role_from` `rule`, `log` or `none`
   (no role). Every install and every hold lift of the window is in exactly one key; the acts without a word among
   those that need one are the keys `needs_word/without_word/*`. The optional parameter `class` (`word_class`) keeps,
   in these two measures only, the rows of that class; absent, every class is counted.

### What the store does not check
- That a role is true: a role is the actor's claim (engine `specs/ont/action.md` R13), checked against the roles file
  when the call is made (R112) and kept as claimed; a `log` role is the claim of the logged apply, carried later.
- Rows the migration could not carry: an install or a lifted hold whose own apply has no role in the action log, or
  whose log row the log withheld, keeps no role, is classed `needs_word` with `role_from` `none`, and is counted in
  the migration's `without_role`.
- An active hold keeps no role until `lift_hold` lifts it; a hold is classed only when lifted.

## Version 46: unused types removed
Version 45 remains pinned at
`40d01900b8fe8d99cbf736c381660cb1f816df25:ontology/work.schema.json`,
sha256 `0fb31cc8770097328d84b4c993a989103fb2fd883fd822ab5929c0deb6b1c8b3`.
Version 46 only removes. Why: three object types were declared with an action to write each and one
function to read one, and no caller of `ap` or of the content ever applied the action or called the function; the
store holds no head of them. A type nothing writes still costs every reader of the schema, every grant and every
check that walks it. Every value type, object type, link type, action type, view, source and function not named
below reads as on version 45 in canonical JSON; `sql_stop_disposition` (which reads units, reviews and runs, not
`disposition`) is unchanged; `version` is `46`.

1. **Object types** `session_event`, `release_plan` and `disposition`.
2. **Link types** `session_event_session` (`session_event` to `agent_session`) and `disposition_subject`
   (`disposition` to `subject`).
3. **Action types** `record_session_event`, `record_release_plan` and `record_disposition`.
4. **Function** `sql_release_plans`.
5. **Value types** `session_event_kind`, `release_action`, `release_plan_status`, `disposition_verdict` and
   `spoke_mode`, which only the removed members used. The name `spoke_mode` in `crates/ap` names a mode of the code,
   not this value type, and stays.
6. **Grants**: every grant loses the removed names from `read`, `derive`, `actions` and `functions`: `grants[0]`
   its reads, derives and `sql_release_plans`, `lead` its reads, the three actions and the function; `dispatch` `record_session_event`; `deliver` `record_release_plan` and
   `sql_release_plans`; `watch` `record_disposition`; `measure` and `train` their reads (`specs/ap/roles.md` R2).
   No grant gains a name.

### What the store does not check
- That no caller outside this repository names a removed member: such a call is now refused (`unknown_function` for
  `sql_release_plans`, engine `specs/ont/fn.md` R5; an unknown action or object type for the others).
- `agent_session` and `automation_rule` stay; nothing here judges whether they are used.

## Version 47: what a wave owes its Lead, and the approval packet
Version 46 remains pinned at
`b35c1ac3f460722d63ba34cf662e80ccb8579cae:ontology/work.schema.json`,
sha256 `b46affda6036e73384d20b0fd39b6d1c5094f16dd3fc195fa856d684b93549c3`.
Version 47 only adds. Why: the cases in a wave that wait for its Lead (a stop, a refused merge, a guarded head
without approval, a question past its time) were found by reading many objects one call at a time; one store call
now lists them, the approval packet a Lead reads before approving a guarded head is recorded on the unit, and the
waves of an intent are listed by number for the wave lease. Every
value type, object type, link type, action type, view, source, function and grant not named below reads as on
version 46 in canonical JSON; `version` is `47`.

1. **Properties** `unit.approval_packet_at` (`utc_time`) and `unit.approval_packet_digest` (`sha256_hex`), both
   optional.
2. **`record_approval_packet(unit, digest)`**: sets `approval_packet_at` to `$now` and `approval_packet_digest` to
   `digest` on an accepted unit; a later call replaces both. Criteria `unit_not_accepted` (the unit exists and is
   `accepted`) and `not_the_lead` (the actor's role is `lead`).
3. **`sql_wave_exceptions(wave)`** answers rows `{kind, subject, detail}` ordered by `kind`, `subject` and `detail`
   (at most 1000), for the units of the wave (by `wave_ref`, or without one by the integer `wave` and the intent, as
   `sql_wave_result`) and its questions; a wave of state `blocked`, or none of that key, answers no row:
   - `stopped`: a stopped unit; detail its `stop_cause`.
   - `ready_waiting`: a ready unit whose `ready_at` is more than 30 minutes before `:now` and whose `waits_on` is
     `start failed`, `no repository`, or begins `run refused: `, `tier over bar` or `dependency dropped: ` (the waits
     the dispatcher does not clear by itself); detail the `waits_on`.
   - `merge_refused`: an accepted unit whose newest merge at its head is closed with outcome `conflict`,
     `check_failed`, `head_moved`, `review_missing`, `base_moved`, `needs_approval`, `held` or `failed`, and no merge
     at that head is open; detail the outcome and the merge key.
   - `approve` and `packet_missing`: an accepted unit whose head is guarded (`guarded` true) and not the
     `approved_head`, with an approval packet (detail its digest) or without one (detail the head).
   - `amended_after_stop`: a draft unit with a `stop_cause` (an amendment took it back from a stop); detail the cause.
   - `effect_unguarded`: an accepted unit of class `effect` whose head is not guarded; detail the head.
   - `install_failed`: a unit with a merge that shows `installed_at` and whose `install` closed `failed` or
     `failed_restored`; detail the outcome and the install key.
   - `finding_open`: an open finding (by `unit` or by a `subject` that is the unit) of a unit that is `done` or has a
     merge with `installed_at`; subject the finding, detail the unit.
   - `question_due`: an open question of the wave whose `due_at` is before `:now`; detail the `due_at`.
4. **Grants**: `lead` gains `record_approval_packet` and `sql_wave_exceptions`, `grants[0]` gains
   `sql_wave_exceptions` (`specs/ap/roles.md` R2).
5. **View `waves_of_intent`** (argument `intent`, the intent's key): the waves of the intent by `number`, columns
   `Key`, `Number` and `State`. `ap` finds the wave of a unit without `wave_ref` through it, by the unit's intent and
   integer `wave`, for the wave lease (`specs/ap/unit.md` R67, `specs/ap/unit-run.md` R63, `specs/ap/merge.md` R17).

### What the store does not check
- That the digest is that of a packet anyone read: `record_approval_packet` keeps what the Lead gives; nothing here
  makes or reads the packet.
- A unit's retries, a ready refused at `ap unit ready` and a running unit cut after its retry: the store holds no
  count of retries and no refusal that was only printed, so no row reads them; a stopped unit is listed whatever its
  retries were.
- That `sql_wave_exceptions` is read: no rule or command calls it on this version.

## Version 48: the dispatcher readies the drafts of a compiled wave
Version 47 remains pinned at
`1c236ca39b862e44b120c61f8f8cdb7a619318ad:ontology/work.schema.json`,
sha256 `6553f2634d156d598dfe078edc20bacf88e490359dda2f69e3ceca92da273f7b`.
Version 48 only widens one grant. Why: a compiled wave (one whose plan the Lead verified and whose digest the wave
stores) was readied by the removed `ap work` command without a standing Lead session (`dispatch` may still apply
`ready_unit`). Every value type, object type, link type, action type, view, source,
function and grant not named below reads as on version 47 in canonical JSON; `version` is `48`.

1. **Grants**: the grant of role `dispatch` gains the single action `ready_unit` (`specs/ap/roles.md` R2). It gains
   neither `add_unit` nor `approve_unit`: what a wave holds and what merges past a guard stay the Lead's. No stage, no
   event rule and no principal of the PC gains `add_unit`, `ready_unit` or `approve_unit`.

### What the store does not check
- That a `ready_unit` applied as `dispatch` is one of a compiled wave, or that the wave's plan digest was verified:
  the caller checked both before `ap work` was removed; the criteria of `ready_unit` are those of version
  47 whoever applies it.

## Version 49: the author family of a Dependabot pull request
Version 48 remains pinned at
`2b7463cfbaffa0290b1318b31674aab0a4efdace:ontology/work.schema.json`,
sha256 `aa51019bfaedb01b233db85f5ead3729337f91795f3130a1b6ea0c04d5d81b01`.
Version 49 adds one value to one value type. Why: a review of a Dependabot pull request has no model family as its
author, so without a value for it `request_merge`'s `review_same_family` refused every such review
(`specs/ap/merge.md` R2). The value names Dependabot alone, not bots in general: a bot that is not Dependabot is not
admitted by it. Every value type not named below, every object type, link type, action type, view, source, function,
grant and criterion reads as on version 48 in canonical JSON; `version` is `49`.

1. **`model_family`** gains the value `dependabot`, appended last: `anthropic`, `google`, `openai`, `dependabot`.
   The change is additive: no value is renamed or removed, and every property and parameter of the type
   (`review.family` and `review.author_family`, and the parameters `family` and `author_family` of
   `start_unit_review` that set them; `carry_review` copies both from the carried review) admits it as it admits the
   other three.
2. **Who records it.** Only `ap review start`'s identity check of a Dependabot pull request (the unit
   `wd-dependabot-admission`) records `author_family` `dependabot`, after it has checked that the pull request's author
   is Dependabot. No model maps to the value (the family function of `specs/ap/review.md` R5 maps none to it), so it is
   never a reviewer's `family`.
3. **`request_merge`** is unchanged: `review_same_family` passes a review that records both families when they differ,
   so a review with `author_family` `dependabot` and any model family as `family` passes it.

### What the store does not check
- That a review recorded with `author_family` `dependabot` is of a pull request Dependabot opened: `ap` checks the
  author before it records the value; no criterion reads the pull request's author.
- That `family` is never `dependabot`: no model maps to it, so `ap` never records it there.

## Version 50: the design lead, and the handover and cap of a wave
Version 49 remains pinned at
`3cba65dcaccff3b01837d8ef682643e55de0272c:ontology/work.schema.json`,
sha256 `470712d2adfc07886e955e33a53dbe7ebeefbad797ec77e10509272759d54b22`.
Version 50 adds a role, the handover a wave is opened with, and the cap on active waves. Why: a session that designs
for the Lead asks and answers questions and records the decisions its design makes, but neither plans, readies nor
approves; a wave is opened with what the session that takes it needs to know; and the number of waves that run at once,
and the paths they write, are held by the store rather than by each session's care. Every value type, object type,
link type, action type, view, source, function, grant and criterion not named below reads as on version 49 in
canonical JSON; `version` is `50`.

1. **Value types** `wave_mode` (`compiled`, `standing`), `wave_line` (`platform`, `domain`) and `wave_selector` (pattern
   `^[A-Za-z0-9._:/-]{1,80}$`, a key a rendered table carries without escape).
2. **`wave`** gains eight optional properties: `selector`, `mode`, `line`, `close_bar`, `stop_condition`, `baseline`,
   `write_paths` (`write_pattern[]`) and `first_units` (unit keys). They are optional on the object: no stored wave is
   backfilled, and a wave opened before version 50 reads without them. `selector` is the wave's native key again, render-safe
   (engine `render.rs` `safe_value`), so a view filters on it; it is not named `wave_key` because
   `ci/check-schema-design.py` reads a text property named after an object type with `_key` as a key kept as text in
   place of a reference (`string_key`).
3. **`open_wave`** requires the eight as parameters and sets them. Each text (`close_bar`, `stop_condition`,
   `baseline`) is at most 500 bytes (`invalid_parameter`); `baseline` is a baseline or `none: <reason>`. New criteria,
   appended: `selector_differs` (`selector` equals the wave's native key, `sql_wave_key`), `mode_disagrees_plan`
   (`mode` is `compiled` exactly when `plan_digest` is not empty), `write_paths_too_many` (at most 10),
   `write_path_too_long` (each at most 120 bytes), `first_units_too_many` (at most 8), `first_unit_too_long` (each
   at most 80 bytes), `handover_too_large` (the eight members as a handover renders them, escaped as `ont render`
   escapes a cell and arrays joined by `, `, at most 3,600 bytes, `sql_handover_bytes`), `wave_over_cap`
   (`sql_wave_cap_room` of its mode and line is above 0) and `wave_paths_overlap` (no write path overlaps one of an
   active wave, `sql_wave_paths_overlap`). A unit named in `first_units` need not exist yet; both arrays may be empty.
4. **The cap.** `sql_wave_cap_room(mode, line)` holds the caps in one place: line `platform` mode `standing` 2,
   `platform` `compiled` 1, `domain` (either mode) 1; it answers the cap less the active waves of that class. A wave
   is active when it is not done and has a unit `ready` or `running`; a blocked wave with such a unit counts. A wave
   without `line` (one opened before version 50) counts as `platform`, without `mode` as `standing`. Missing
   parameters read `standing` and `platform`. Given `unit`, it answers for that unit's wave and answers 1 when the
   wave is absent, done or already active (the unit adds no active wave).
5. **`ready_unit`, `resume_unit` and `reopen_unit`** gain `wave_over_cap` and `wave_paths_overlap` for the unit's
   wave: an act that would make an idle wave active is refused past the cap of its class, or when the wave's paths
   overlap those of another active wave. `take_wave` and `block_wave` are unchanged.
6. **`decision`**: `wave` becomes optional and `intent` is new. **`record_decision`** takes an optional `intent` and
   gains `wave_or_intent` (exactly one of `wave` and `intent`), `intent_unknown` and, appended,
   `kind_not_for_design_lead` (applied as `design_lead`, only `departure` and `choice_where_silent`); `wave_unknown`
   now refuses a named wave that does not exist.
7. **Functions** `sql_handover_bytes`, `sql_list_size`, `sql_list_widest`, `sql_wave_cap_room`, `sql_wave_key` and
   `sql_wave_paths_overlap`, held by the grant without a role and by `lead`.
8. **Grants**: a grant of role `design_lead` right after `lead`'s (`specs/ap/roles.md` R2): actions `answer_question`,
   `ask_question`, `open_finding`, `plan_finding_as_intent`, `record_decision`, `see_finding_again`,
   `withdraw_question`, functions `sql_open_questions`, `sql_open_sessions`, `sql_write_set_overlap`, the reads of the
   grant without a role. It holds none of `add_unit`, `ready_unit`, `approve_unit`, `approve_unit_by_policy`,
   `name_lead`, `open_wave`, `take_wave` and `block_wave`. `deploy/roles.json` gives `uid:0` the role.

### What the store does not check
- That `close_bar`, `stop_condition` and `baseline` say something true, or that `first_units` become units.
- The cap of an act that does not ready, resume or reopen a unit: a unit that `start_unit` runs was ready already.

## Domain corpus
`ontology/corpus.schema.json` declares the separate `corpus` domain (version 1, in the `work` schema's namespace) for
public corpus custody and operational decisions (`publication` indexed from `palantir/index/items.jsonl` and
`anthropic/index/items.jsonl` via the `records` source `publications`, plus Ontology-owned `publication_ruling`,
`search_release` and `citation`). It declares three SQL functions (`release_gate`, `withdrawn_items` and
`served_releases`) and six role-scoped actions (`propose_release` and `record_citation` for `corpus_intake`;
`publish_release`, `rollback_release`, `withdraw_publication` and `restore_publication` for `corpus_steward`), while
unauthenticated/roleless reads admit all four types and all three functions.

`ontology/corpus/` holds its `roles.json` (`uid:0`
holding both roles), `install.sh` (targeting `/var/lib/ontology-platform/ont/corpus` or `$CORPUS_STORE`: `--plan`
against an empty scratch directory while absent, and `--commit <sha> --accepted-by <request> --plan-sha256 <digest>`
verifying the plan digest before any write, with `--file` admitted only on a non-default directory), `rehearsal.sh`
(exercising `roles`, `log`, `gate`, `publish`, `withdraw`, `index` and `install` on a scratch store it removes), and
`proposal.md` (proposal form v1, parts C to K). Nothing in `ontology/corpus/` is installed by merging or by
`ap deliver`; the Lead installs it from the merged commit after the user's typed acceptance of `install.sh --plan`'s
digest.

## Version 51: forest, amendments, depth provenance, ledger and handover view (dmo-2-functions)

Version 51 adds additive schema support for `design-method-ontology` (`dmo-2-functions`):

- Value types: `depth_tier` (`T1|T2|T3`); `decision_kind` gains `depth`.
- `decision` gains optional `depth`, `proposed_depth`, `request` (reusable across decision kinds), `depth_intents`, `depth_paths` and `depth_method`.
- `record_decision` adds `depth_incomplete`, `depth_not_proposed` (calling `sql_design_depth_level`), `depth_request_not_owners`, `depth_request_not_routed_here` and `depth_fields_without_kind` (excluding `request`).
- `open_wave` adds `first_unit_form` via `sql_first_units_valid` (`^[A-Za-z0-9._-]{1,80}$`).
- View `wave_handover` (args `[selector]`) renders the eight handover members in `sql_handover_bytes` order.
- SQL functions granted to `lead` and `design_lead` (`sql_first_units_valid` to `lead`): `sql_design_forest` (`answer_bytes` 4000, space-delimited rows embedding `sql_next_units` verbatim), `sql_design_amendments` (`answer_bytes` 32768, newest 1..10), `sql_design_depth` and `sql_design_depth_level` (guarded list ⊇ `policy.json` `units.approval.guarded`), and `sql_design_ledger` (`answer_bytes` 4096).

## Version 52: service pass evidence (`ohb-pass-schema`)

Version 51 remains pinned at `ea5d97a9:ontology/work.schema.json`, sha256 `3d9914b4070493185ddfab87f2352c1a0e49fc4d3bb53da6d3e0cf423ba9a09f`.
Version 52 adds additive, non-breaking schema support for durable per-invocation service pass evidence consumed by the existing `watch:delivery` and `watch:records` detectors (no new detector namespace; `designs/helium-oht-waveb-redesign-20261218.md`):

- Value types: `pass_outcome` (`ok|degraded|failed`), `member_result` (`ok|failed|skipped|expected_offline`), `service_unit` (`^[a-z0-9-]+\.service$`).
- Object type `service_pass` (`primary_key` `$action_id`, link `service_pass_host` to `host`): `service`, `host`, `trigger` (`<= 200` B), `started_at`, `ended_at`, `next_due_by`, `outcome`, and `members` (`array<struct{member, member_result, reason_code, detail}>`, without `max_bytes` on struct fields per `ont-core` `StructType`).
- Action `record_service_pass`: enforces `host_unknown`, `members_empty` (`$members != []`), `ended_before_started` (`ended_at >= started_at`), and `outcome_mismatch` (`outcome == sql_pass_outcome_of(members)`). Granted to `lead` and `watch` only.
- SQL functions: `sql_pass_outcome_of(members) -> string` (`failed` if `>=1` `failed` and `0` `ok`; `degraded` if `>=1` `failed` and `>=1` `ok`; else `ok` — legitimate `skipped`/`expected_offline` yield `ok`; held via `grants[0]` and `lead`) and `sql_service_health(service?) -> array<struct{service, last_outcome, last_ended_at, last_ok_at, next_due_by, silent, failed_reasons, repeated_failed_reasons}>` (sub-day UTC `silent` via `ont_day(:now)` arithmetic without `printf %02d`, `failed_reasons` from latest pass, `repeated_failed_reasons` in both last 2 passes; granted to `lead`, `watch`, and `grants[0]`). `sql_work_brief` is unchanged.
- Criterion 3 (7-day pass-integrity read): count `service_pass` rows where `outcome = 'ok'` and any member has `member_result = 'failed'` (must be `0`).

## Version 53: `rule` grant and `dispatch` `sql_service_health` (`ais-rule-uid`)

Version 52 remains pinned at `7b325273:ontology/work.schema.json`, sha256 `6e674af9266badaad6d0288c7b2c2461c06907f7b055a77e6741b21bc4813287`.
Version 53 adds additive, non-breaking grant updates (`designs/neon-ais-wave3-design-20261218.md` section 2.3; finding `ohb-dispatch-sql-service-health-grant-20261219`):

- Adds 14th grant `role: "rule"` (right after `train`; `grants[0]` stays unchanged with all 39 `work` functions) holding all `work` functions (including `sql_service_health`) and narrow non-gate rule actions: `ask_question`, `block_wave`, `open_finding`, `record_use`, `reopen_finding`, `see_finding_again`. Lead-only gates (`approve_unit` etc.) stay `lead`-only.
- Adds `sql_service_health` to `dispatch`'s granted functions so `ap status --sql-brief` works under `ONT_ROLE=dispatch`.
- `deploy/roles.json` maps `uid:970` (`ap-rule`) to `["rule"]`; `uid:0` does not gain `rule`.

## Version 54: G1 review lineage and additive telemetry hooks

Version 53 remains pinned at `d9daf04c:ontology/work.schema.json`, sha256 `14917743e6dc7f6da9d7926da557b8a88a6dddc2b6b0095634b6b9a995288253`.
Version 54 adds G1 review lineage enforcement and additive telemetry hooks prior to the PG17 schema freeze:

- `start_unit_review.submission_criteria` `subject_required`: keeps `page` requiring `$unit` and `plan` requiring `$intent`, and requires `packet`, `integrated`, `integration`, and `design` reviews to name `$unit` or `$intent` (except `kind: "packet"` with `author_family: "dependabot"`).
- `close_unit_review.submission_criteria` `session_required`: requires `$session` whenever `$verdict != "abandoned"` and any of `$unit`, `$review.unit`, or `$review.intent` is present (preserving `writer_cannot_review` and leaving `abandoned` closes unobstructed).
- `run` gains optional `trace_id` (`string`, `max_bytes: 128`); `start_run` gains optional `trace_id`; `record_session` gains optional `effort` (`string`, `max_bytes: 20`), `settled_usd_micros` (`integer`), and `trace_id` (`string`, `max_bytes: 128`); `extend_session` gains optional `effort` (`string`, `max_bytes: 20`) and `settled_usd_micros` (`integer`), each mapped in its rule.
- `sql_cost_by_role` compares against `substr(:since, 1, 10)` and `substr(:until, 1, 10)` so both `YYYY-MM-DD` and RFC3339 timestamps evaluate identically on SQLite and PostgreSQL.

## Version 55: Carbon+Opus-trimmed AP Orchestrator v2 additive migration

Version 54 remains pinned at `2afe3861:ontology/work.schema.json`, sha256 `e9a3afec9febe1aa7c6025a379adb2b783059dba34561d87942a4d6689c2848e`.
Version 55 adds strictly additive, non-breaking fields, criteria, and read-only SQL functions under verified owner Option B order `act-rq-d62e2914460b49ba2e18ea0ebc40d0d2` (zero `orchestration_plan` event object, zero new single-property setter actions):

- Value types: `request_lane`, `wave_constraint_state`, `automation_rule_mode`.
- `request.lane` (optional, folded into `record_request` and `route_request`).
- `wave.{partition_key, constraint_state}` (optional, folded into `open_wave`, `take_wave`, and `block_wave`).
- `automation_rule.{depends_on_rule, partition_key, paused_reason, auto_paused_at, mode}` (optional, folded into `upsert_automation_rule`, with `depends_on_rule` typed as `{"ref": "automation_rule"}`). Adds `submission_criteria` `self_dependency_forbidden`, `cooldown_negative`, `depends_on_rule_unknown`, and `mode_enabled_mismatch` (checked when `$mode` is supplied; checking stored `$automation_rule.mode` when `$mode` is omitted is tracked as a follow-up) on `upsert_automation_rule`. When `mode` is `active` it supersedes any prior `paused_reason`/`auto_paused_at` text (`paused_reason=""` blanks the text).
- `install.{duration_seconds, deliver_wait_seconds, build_seconds}` (optional integers, folded into `close_install`, with `duration_negative` submission criterion rejecting negative values).
- `withdraw_question.submission_criteria` adds `user_question_cannot_be_withdrawn` rejecting withdrawal when `$question.to == "user"` (Opus `PRE-01`).
- Read-only SQL functions `sql_forest_brief()` and `sql_orchestrator_queue()` (no raw PG views), added alphabetically to `grants[0]`, `lead`, `rule`, `dispatch`, and `watch`.

## Version 56: Pacing policy, suppression brakes, and offload_archive lifecycle

Version 55 remains pinned at `04a6c3fe:ontology/work.schema.json`, sha256 `f76a1cf9e526c05c575ef2b8edfb324a374c6f34cdc47606028c1d50acff9d8c`.
Version 56 adds strictly additive, non-breaking schema support for `rs-pacing-policy`, `od-suppression` (D4 automated-start brake), and `offload_archive` (`specs/ap/archive.md` R25/R28/R29/R30/R35/R36/R39/R41), incorporating all Opus Round 3 fixes (`MF-A`–`MF-C`, `SF-A`–`SF-D`, `Nit`):

- Value types: `daily_cap_pct_val` (`integer` `1..=100`), `suppression_scope` (`host|intent|wave|unit|pool`), `suppression_status` (`active|ended`), `archive_state` (`uploading|abandoned|uploaded|verified|restorable|planned|pruned|closed`), `archive_class_kind` (all R5/R41 retention classes), and `md5_hex` (`^[0-9a-f]{32}$`).
- `credit_pool` gains optional `daily_cap_pct` (`daily_cap_pct_val`), folded into `upsert_credit_pool` (which gains criterion `credit_pool_priority_negative`, `priority >= 0`); existing `soft_used_pct`, `hard_used_pct`, and `reserve_floor_pct` remain the single source of truth.
- New object type `suppression` (keyed by `$action_id`): timed automated-start brake (`set_suppression`, `end_suppression`, granted to `lead` and `rule` only; writes `created_by`/`ended_by` from `$actor.role` and `ended_at` from `$now`).
- New object type `offload_archive` (native key `/native_key`): immutable `word_target` (`ap-archive:<class>:<id>`, `SF-A`), `dir_count` and `unresolved_hold_count` integers (lengths of `log.jsonl` arrays, no path arrays, `MF-C`), `remote_name` (mapped from `log.jsonl` `remote_object`, avoiding `vague_name`). Actions: `import_offload_archive` (lead-only, required ref `archive` per `MF-B`, writes `updated_at: "$now"`), `record_offload_archive` (lead/watch, monotonic, immutable `word_target`, refuses non-`uploading -> abandoned` per `SF-D`), `prune_offload_archive` (lead-only, atomic `owner_word` consumption bound to `$archive.word_target`), `close_offload_archive` (lead-only, bound to the same consumed `owner_word` and `$archive.word_target`).
- SQL functions: `sql_active_suppressions`, `sql_archives_pending_prune`, `sql_pace`, and `sql_pool_daily_share` (using implicit `:now` and portable SQLite/PG SQL).
- `sql_next_units` patched on the real 3-level `q`/`a`/`u` query (`MF-A`): adds `sup_key` (`constraint='suppressed'`, right after `held`), `reserve_key` (`constraint='pool_reserve'`, right after `pool_hard`), and `soft_busy` (in-flight `u2.state = 'running'` matching `json_extract(u2.implementer, '$.runtime')`) to both `decision` and `constraint`/`blocker`, keeping `pool_hard` and `pool_soft` intact.
- Grants (`SF-B`): `offload_archive` and `suppression` added to base `read` and action-bearing roles; all 4 new functions added to `grants[0]`, `lead`, and `rule`; `sql_active_suppressions` and `sql_pace` added to `dispatch`; `sql_archives_pending_prune` and `record_offload_archive` added to `watch`; `import_offload_archive`, `prune_offload_archive`, and `close_offload_archive` stay `lead`-only.

## Version 57: Top-3 PG17 hotspot rewrites and Ontology Decision Ladder (`D1`/`D3`/`D5`)

Version 56 remains pinned at `806f8151:ontology/work.schema.json`, sha256 `49ff87703e10af03629a971b2c5d956a978ef48ab3a8801c6bb03c8736144a62`.
Version 57 is strictly additive and non-breaking (`breaking: false, uncovered: []`; 28 object types, 104 actions, 47 functions = 43 SQL + 4 program, 14 grant entries):

- **Top-3 PG17 hotspot rewrites (exact `work@56` output parity):**
  - `sql_work_brief`: eliminates correlated/scalar subqueries in favor of 5 constant-structure joins (`intent`, grouped `unit`, `hold`, `finding`, `credit_pool`).
  - `sql_write_set_overlap`: pre-filters active units with non-null `write_set` and joins `repo` + cross-intent before `json_each`.
  - `sql_wave_exceptions`: folds 6 disjoint unit-state exceptions into 1 `CASE` arm (`10 -> 5` `UNION ALL` arms) with exact `work@56` parity across `merge_refused`, `install_failed` (`m.installed_at IS NOT NULL`), `finding_open` (`f.unit` or `f.subject`, detail `u._key`), and `question_due` (strict `<`).
- **D1 `sql_ontology_governance_metrics(since, until)`:** 6 windowed `[since, until)` cohorts over `object_*` views (`decisions_recorded` is a count returning `rate_bps` `10000` or `-1`; `merge_landed` uses `outcome = 'landed'`, `outcome = 'withdrawn'` exempt; case-sensitive `substr(u.use, 1, 5) = 'none:'`; zero `NULL`s).
- **D3 `ready_unit` `objective_use_required`:** rejects missing, `""`, `"none:"`, and `"none: "` on `objective` drafts (`none: [case1, case2]` form); synced with `READY_CRITERIA` (12 items in exact schema order) and readiness-time trim check (`objective_use_present`) in `crates/ap/src/unit/object.rs` (`ready()` and `program_first()`, the only `ap` `ready_unit` paths) so stored `"none:   "` / whitespace-only values are refused on normal `ap` ready and review paths.
- **D5 `sql_decisions_due([kind], [after_subject])`:** bounded priority queue (`LIMIT 80`, `detail` truncated to `substr(..., 1, 64)`, `answer_bytes: 262144` accommodating `Id::validate` 512-byte keys while keeping `<=100`-byte-subject pages `<= 58 KB <= 65,536 B`; `ORDER BY` branches on `:kind IS NOT NULL` so page 1 and continuation share identical `(kind, subject)` order; case-sensitive `substr(u.use, 1, 5) != 'none:'`; `coalesce(i.status, '')` prevents dropping `use_owed` on NULL intent status; `question_due` covers all open questions; future-window suppressions ending within 24h stay `expiring_24h` priority 3; `after_subject` fails closed without `kind`; `recommended_action` names verified `work@57` actions only).
- **Grants:** both new read-only functions added to `grants[0]` (`base`), `lead`, and `rule` (`47` functions = `43` SQL + `4` program).

## Version 60: the front door, judged decisions and the third design round

Additive and not breaking. Owner orders: `act-rq-fcf665dd20cfd524336728041aff2f8b`, `act-rq-f1305108e1642520c6bf006d1dbf5d23`.

- `sql_front_door([directory], [limit])` answers what to do next and what waits for the owner, in the order it is
  printed, as rows of `section`, `key`, `text` (at most 200 bytes), `at` and `rank`:
  - `intent`: every confirmed or assumed intent, those of `directory` first, then the newest activity (a time of the
    intent, its criteria, units or decisions). The text is the first line of its notes that begins with `next`, or
    with `parked`, and the counts of its criteria.
  - `owner`: open questions to the user, then requests that nobody routed within an hour, those with one reading as one
    row with their count; the oldest first.
  - `broken`: open findings that say something fails now. These are the urgent ones, and those of severity `act` of the
    detectors `watch:*`, because `ap watch` closes such a finding once its passes no longer see it. Not
    `watch:bypass-audit` and `watch:compliance`: they speak of an event that is over. Findings of one detector with the
    same words before the first colon are one row. Then the last merge of a pull request when it closed within three
    days without landing (the store does not know whether the pull request is still open), and the last install of a
    target when it did not succeed.
  - `hold`: the active holds. `more`: what the limit, the drafts, the other findings and the due decisions add up to.
- A decision can be judged. `record_decision` takes `expected`, `undo` and `due_at`; `set_decision_expectation` gives them,
  once, to a decision recorded without them; `judge_decision` (role `lead`) writes `outcome` (`held`, `failed`,
  `unclear`), `outcome_note` and `outcome_at`. A second judgement needs `reason`. `sql_decisions_due` lists the decisions
  that are due and not judged first (kind `judge_decision`, priority 0).
- `start_unit_review` refuses a plan or design review of an intent with `design_rounds_spent` when two versions (heads) of
  it were reviewed since its last amendment, the review's `head` is not already one of them, and no decision of kind
  `approval_with_reason` names it after the last of those versions was first closed. So a second reader of an already
  reviewed version is no new round, and each further round is decided on its own. `sql_design_rounds_spent(intent, [head])`
  answers it beforehand.
- `note_intent` stamps `intent.noted_at`; `sql_work_brief` lists assumed intents too, the newest activity first.
- `check_run`, `record_check_run`, `sql_ci_flow` and `sql_waste` say that nothing writes check runs since pull request 958.
- `ontology/migrate` carries nothing for the pair `59 60`.

## Version 61: planned findings settled before an intent ends

Additive and not breaking. Owner orders: `act-rq-467e02530847046f132cb626dedeee2c`, `act-rq-fcf665dd20cfd524336728041aff2f8b`, `act-rq-f1305108e1642520c6bf006d1dbf5d23`.

- `close_intent` and `retire_intent` append the criterion `findings_planned`: an intent cannot close or retire while any linked finding (`intent_findings`) is in state `planned`. Open findings whose `subject` is the intent do not block.
- `plan_finding_as_intent` accepts a finding in state `open` or `planned` (criterion `finding_not_live`), keeps `unknown_intent`, and refuses a `met` or `retired` intent (`intent_closed`), so a planned finding can move to an open intent while keeping `first_seen_at` and clearing `unit`.
- `ontology/migrate` carries nothing for the pair `60 61`.

## Version 62: host-verified standing prune policy (`v3_host_restore`)

Additive and not breaking.

- `prune_verification_profile` gains `v3_host_restore` (`ap-archive prove` downloaded the object, decrypted it and compared every SHA-256; the store knows it as state `restorable` with `updated_at` stamped `$now`); `archive_class_kind` gains `claude-homes` (finished homes of headless Claude stages below `/root/.claude/homes`, archived without their sign-in file).
- `standing_prune_policy` and `grant_standing_prune_policy` gain optional `disregarded_holds` (array of `ref: hold`; only with `v3_host_restore`, at most 2, each an existing active hold set before the grant word's request `said_at`, enforced via `sql_policy_disregarded_holds_valid`, never changed afterwards).
- `sql_policy_scope_valid` admits only `session-records`, `agy-sessions`, `claude-homes`, `task-dirs`, `evals-gt7d` and `corpus-releases-old` with `grace_days >= 1` for `v3_host_restore` (refusing `rebuildable`), and refuses `claude-homes` for `v1_ciphertext_proof` and `v2_pc_decrypt_attest`, which otherwise answer as in 61.
- `sql_auto_prune_gate_ok` checks for `v3_host_restore` alone: `state = 'restorable'`, `sha256`/`remote_id`/`md5`/`remote_bytes` present, `updated_at` at least `grace_days` ago (ignoring `verified_at`, attestations, key ids and canaries), `bytes_freed <= bytes <= max_bytes_per_cycle`, `files <= max_files_per_cycle`, the 24h ceiling, and active holds (without subject, on `host`, or on the archive) minus `disregarded_holds`; `intent` and `unit` holds do not block here.
- `sql_policy_burnin_ready` drops the 72h wait for `v3_host_restore`: requires `>= min_passes` passes of `ap-disk-auto-prune.service` since `granted_at` with `outcome = 'ok'` and a member for the policy with `member_result = 'ok'` and `reason_code = 'dry_run_eligible'`, and the newest pass since `granted_at` is such a one.
- `sql_policy_word_target` appends `:` and the sorted comma-joined native keys of `disregarded_holds` for `v3_host_restore`; `v1_ciphertext_proof` and `v2_pc_decrypt_attest` are byte for byte identical to 61. `answer_bytes` stays `300`, refusing longer targets without cutting.
- `ontology/migrate` carries nothing for the pair `61 62`.

## Version 63: builder outcomes

Additive and not breaking.

- Adds read-only SQL function `sql_builder_outcomes(since)` returning up to 12 rows of `{model, effort, first_looks, accepted, repair, landed}` ordered by `first_looks` descending, `model`, `effort` (`answer_bytes` `4096`).
- Considers each subject's (`repository` and `pull_request` when both are set, else `unit`) first closed, non-carried `packet` review of all time with verdict `accept` or `repair` (with or without `author_run`) by `(started_at, _key)`, and counts it only when that review has an `author_run` and `started_at >= :since`; joins `author_run` for `model` and `effort` (deriving `high`/`medium`/`low` from a trailing model suffix when `effort` is absent or empty, `''` otherwise; a recorded effort wins), joins `opus`/`sonnet`/`haiku` aliases and `claude-opus`/`claude-sonnet`/`claude-haiku` names and strips trailing `-high`/`-medium`/`-low` on other names, and counts a subject as `landed` once when any `merge` of the same unit or repository and pull request holds `merged_commit`.
- Added to `grants[0]`, `lead`, `watch` and `rule`.
- `sql_policy_scope_valid` and `sql_auto_prune_gate_ok` admit `units-closed-gt7d` and `deliver-reviews-gt7d` for `v3_host_restore` (leaving `codex-homes` `upload_only_class` everywhere and `deliver-reviews-gt7d` `upload_only_class` for `v1_ciphertext_proof` and `v2_pc_decrypt_attest`).
- `ontology/migrate` carries nothing for the pair `62 63`.

## Version 64: refresh finding `summary` on `see_finding_again` and `reopen_finding`

Additive and not breaking.

- `see_finding_again` and `reopen_finding` gain optional parameter `summary` (`nonempty_text`, `max_bytes: 600`; empty string refused `invalid_parameter`, omitted keeps prior summary); each rule sets `summary` to `$summary` when supplied and leaves the stored text unchanged when omitted (`engine/specs/ont/action.md` R65).
- `ap watch` passes `cut(&sig.summary, SUMMARY)` on `see_finding_again`, `reopen_finding`, and the severity follow-up `see_finding_again` after reopen (and in `ap watch --triage-records`), keeping the existing `>57 min` / severity-rise gate.
- `ontology/migrate` carries nothing for the pair `63 64`.

## Version 65: retire unused unit, wave, session, attestation and check-run actions, functions and views

Breaking (removals only; no object type, property, link or value type changes, so no head is touched).

- **Actions removed (35):**
  - Unit (22): `add_unit`, `amend_unit`, `ready_unit`, `mark_plan_reviewed`, `defer_unit`, `undefer_unit`, `start_unit`, `record_head`, `stop_unit`, `resume_unit`, `accept_unit`, `approve_unit`, `approve_unit_by_policy`, `merge_unit`, `record_use`, `drop_unit`, `note_unit_wait`, `reopen_unit`, `carry_review`, `complete_unit`, `record_approval_packet`, `plan_finding_as_unit`.
  - Wave (4): `open_wave`, `take_wave`, `block_wave`, `close_wave`.
  - Other (9): `start_agent_session`, `transition_agent_session`, `upsert_repository`, `mark_design_reviewed`, `import_offload_archive`, `record_restore_attestation`, `record_key_canary`, `stamp_offload_verified_at`, `record_check_run`.
- **Functions removed (34):** `sql_cost_by_role`, `sql_unit_trace`, `sql_open_sessions`, `sql_merge_clearance`, `sql_stop_disposition`, `sql_waste`, `sql_relevels`, `sql_ci_flow`, `sql_merge_queue`, `sql_wave_brief`, `sql_wave_result`, `sql_wave_exceptions`, `sql_wave_cap_room`, `sql_wave_key`, `sql_wave_paths_overlap`, `sql_handover_bytes`, `sql_list_size`, `sql_list_widest`, `sql_first_units_valid`, `sql_design_depth`, `sql_design_depth_level`, `sql_design_forest`, `sql_design_amendments`, `sql_design_ledger`, `sql_forest_brief`, `sql_orchestrator_queue`, `sql_active_suppressions`, `sql_ontology_governance_metrics`, `sql_attestation_fresh_for_class`, `sql_legacy_flag_ok`, `horizon`, `sql_work_brief`, `sql_next_units`, `sql_write_set_overlap`.
- **Views removed (3):** `units_live`, `wave_handover`, `waves_of_intent`.
- **Role removed (1):** `attest_verifier` (its two actions were removed).
- **`record_decision`:** removes parameters `depth`, `proposed_depth`, `depth_intents`, `depth_paths`, `depth_method` and their five rule entries; replaces the five `depth_*` criteria with `depth_retired` (refusing kind `depth` while keeping the enum value for stored decisions). `request` stays.
- **`sql_decisions_due`:** removes the `object_unit` arm, `plan_finding_as_unit|`, and `approve_unit, packet_missing, use_owed, ` from its description.
- **Probe (section 2.2):** on the question-set scratch store built under version 64, `ont log` for `start_unit`, `stop_unit` and `merge_unit` (`outcome: "applied"`, `limit: 1000`) returned identical exit status (0), row counts (2, 1, 1) and `withheld` (0) before and after installing version 65, so all three were removed (`KEEP = set()`).
- **Existing objects and migration:** no object type, property, link or value type changes; existing `unit`, `wave` and `agent_session` objects remain readable. `ontology/migrate` carries nothing for the pair `64 65`.
- **Fixtures (P1, P2):** `ci/question_set/history.json` holds the 10 retired unit actions and 2 supporting functions (`sql_wave_cap_room`, `sql_wave_paths_overlap`) copied from version 64; `ci/history_schema.py` merges them back at version `current - 1` so `ci/question_set/build` can seed units and then install `ontology/work.schema.json` before running questions.

## Version 66: one definition of an item of an interview round

Not breaking; what is not purely an addition is listed at the end of this section.

- `ontology/contract/question.ts` is the one place where a field of an item of an interview round is declared; `ontology/contract/build.ts` writes from it the properties of `question`, the parameters and the `set` of the settle actions, `content/skills/interview/assets/fields.json`, and the section here of a later version that only adds fields. `ci/test_interview_definition.py` refuses a built file or the definition that changed alone.
- `question` gains the optional properties `options`, `asked`, `again_of`, `round`, `item_kind`, `seen`, `choice`, `pressed`, `said_by`, `reason`, `reading`, `read_by`, `given`, `differs` and `adds`; those that can hold text of a round or a person are restricted, as `text` and `answer` are. `default_answer` becomes restricted and holds 1200 bytes instead of 600, for an item what we recommended in the form of `answer`. `question_state` gains `assumed` and `replaced`. Value types `question_item_kind`, `question_pressed` and `store_action` are new.
- `settle_question` (role `lead`) creates or corrects one item by the user's current verified request: `differs` keeps it `open`, `answered` needs his press or his words, `typed` how his words were read, `withdrawn` his words and how they were read, and an item that stands keeps its text. `answered_at` is `said_at` of the request that answered. `settle_question_again` does the same for an item with `again_of` that is not open and that he saw, and sets the earlier one `replaced` in the same step; a default that he left alone replaces nothing that he had answered or withdrawn: `settle_question` keeps it beside the earlier one. Neither edits a question asked with `ask_question`, nor one that is replaced.
- `answer_question` refuses an item of a round (`item_of_a_round`): it knows none of the new properties, and would leave the refused option beside the new answer.
- `criterion` and `add_criterion` gain `questions`, the answers a criterion rests on, and `use_action` (`<store>:<action type>`). `add_criterion_questions` (role `lead`) writes the whole list with more in it. The function `sql_criterion_questions_unfit`, asked inside both actions, refuses a list that leaves one out or adds one that is not answered or assumed, that he never saw, that is our default beside an earlier decision of his, or that belongs to another intent.
- The last entry of `question.given` says whether what he was shown was copied (`shown: copied`: a page that holds every text of the round word for word, or a message that does and that stands in the record of the session that asked, from before his answer) or retold by the one who wrote the round; the script derives it, and nobody types it.
- `decision` and `record_decision` gain the optional `question` (link `decision_question`) and `decision_kind` gains `owner_choice`: what is expected of an answer, its day and its outcome, written by `interview expect`. `question_not_decided` refuses an item that is open, that he never saw, or that belongs to another intent.
- Link types `question_again_of`, `question_adds` and `criterion_questions` are new. Which change serves a criterion is not recorded: that comes with the review side, in a version of its own.
- **Not purely an addition:**
  - `answer_question` is narrower: it refuses an item of a round. No such item exists before this version.
  - `question.default_answer` becomes restricted (a read with `export` no longer shows it) and holds 1200 bytes instead of 600.
  - `question_state` has two values more, `assumed` and `replaced`, and `decision_kind` one, `owner_choice`: a reader that lists all values does not know them.
  - `record_decision` refuses the new kind `owner_choice` without a `question` (`owner_choice_without_question`); no decision of today has that kind.
  - `sql_decisions_due` names `settle_question` and not `answer_question` for an open item of a round; for the 4 open questions of today it says the same as before.
  - The meaning is wider, for an item of a round alone, and no question of today is one, so that no row changes its meaning (read on 2027-01-01, 120 questions; in brackets how many hold the property): `from` (120: who proposed the item, not who asked), `to` (120: always `user`, also where another person decides; `asked` says who), `state` (`withdrawn` also by his words, though `withdraw_question` refuses a question to the user; 120), `asked_at` (when his first answer came; 120), `answered_at` (when the message came, also for an item that it left open; 116), `answer` (the choice as one text; 116), `default_answer` (our recommendation; 108). A reader that counts by one of them without `round` mixes the two.
  - The message of `withdraw_question` names the other way; its conditions are the same.
  - The role `lead` may call three actions more, and every role that may call all functions one more.
- `ontology/migrate` carries nothing for the pair `65 66`.
