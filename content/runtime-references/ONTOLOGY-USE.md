# Ontology work store

Goal: read and change the shared state of the host through the store's own commands. It applies whenever you need to know what is planned, running, held or broken. It matters because a parser of your own drifts from the schema and can report a wrong state as healthy.

The `work` and `corpus` data are in PostgreSQL 17. The directory `/var/lib/ontology-platform/ont/v2/` holds the backend and role records and archive files; reach it only through `ont`. Roles are defined in `deploy/roles.json` (`specs/ap/roles.md`).

## 1. Roles

Every session may use `ap status`, `ap request` with `op: list`, and the reads of `ont`: `help`, `describe`, `search`, `around`, `get`, `aggregate`, `render`, `fn`, `action list` and `action validate`.

The Lead also writes with `ap request`, `ap intent`, `ap unit`, `ont action apply` with `role: lead` (section 4) and `ont schema plan` or `install`.

Stages only read. A function that answers `not_granted` means its schema is not installed. Give `< /dev/null` to `ont describe` or `ont action list` when you pass no arguments.

## 2. Reads

Start with the question you have.

| Question | Command |
| --- | --- |
| What should I do next in this task directory? | `ap status --brief` |
| What waits for the owner, what is broken, and what is the next step of every open intent? | `ont fn sql_front_door <<< '{}'` |
| Which decisions are due to be judged? | `ont fn sql_decisions_due <<< '{"parameters":{"kind":"judge_decision"}}'` |
| What is open across the whole host? | `ap status --text` |
| What does a word of the life cycle mean? | `ap status --term unit` |
| Where is a unit, why did it stop, what did its last review say? | `ap status <unit>` |
| What is the full state of one intent or unit? | `ap status <key> --text` (a unit: add `--full`) |
| Did a pull request land or get refused? | `ap status --wait --pr <n> --repo <owner/name>` |
| Which intents are open? | `ont render <<< '{"view":"intents_open"}'` |
| Which holds stop work? | `ap status` (member `holds`) |
| Which findings are open? | `ont render <<< '{"view":"findings_open"}'` |
| Which units does an intent have? | `ont render <<< '{"view":"units_of_intent","args":{"intent":"<key>"}}'` |
| Which merged units still owe a first use? | `ont fn sql_units_owing_use <<< '{}'` |
| Is a merge waiting? | `ap merge status --text` |
| Are the automation rules running? | `ap orchestrate status` |
| What properties and actions does a type have? | `ont describe <<< '{"object_type":"unit"}'` |
| What would a release do? | `ap deliver plan <<< '{"product":"ap","spoke":"vps","to_commit":"<commit>"}'` |
| What would a schema file change? | `ont --sql-store /var/lib/ontology-platform/ont/v2 schema plan <schema file>` |
| What would it do to the live data? | `ontology/try <schema file>` in a worktree of `lifecycle-platform` |

`ontology/try` restores the newest dump into a scratch database, installs the schema file there and prints one table of the installed schema against the candidate: the plan, every SQL function and view, and recent submissions validated again. It takes two to five minutes, prints no stored value and never opens the live store. When its last line says `incomplete`, run it again with a higher `--limit`. A pull request that changes `ontology/work.schema.json` must carry that table, complete and without an error. `ont scenario` runs only on a directory store and answers `store_failure` here.

The views and functions the schema installs are these:

- Zero-arg views: `installs`, `requests_unrouted`, `intents_open`, `units_live`, `runs_running`, `findings_open`, `holds_on_work`, `principles`, `bottlenecks`, `credit_pools`, `eval_runs`, `merge_queue`.
- Views with args: `requests_by_topic` (`topic`), `criteria_of_intent` (`intent`), `units_of_intent` (`intent`), `waves_of_intent` (`intent`), `reviews_of_unit` (`unit`), `runs_of_unit` (`unit`), `wave_handover` (`selector`).
- Functions (`ont fn <name>`): `horizon`, `cost`, `flow`, `share`; SQL `sql_cost_by_role`, `sql_unit_trace`, `sql_check_host`, `sql_open_sessions`, `sql_merge_clearance`, `sql_stop_disposition`, `sql_route_model`, `sql_units_owing_use`, `sql_work_brief`, `sql_front_door`, `sql_design_rounds_spent`, `sql_waste`, `sql_owner_words`, `sql_relevels`, `sql_merge_queue`, `sql_merge_flow`, `sql_ci_flow`, `sql_wave_brief`, `sql_wave_result`, `sql_open_questions`, `sql_wave_exceptions`, `sql_next_units`, `sql_handover_bytes`, `sql_list_size`, `sql_list_widest`, `sql_wave_cap_room`, `sql_wave_key`, `sql_wave_paths_overlap`, `sql_write_set_overlap`, `sql_design_depth`, `sql_design_depth_level`, `sql_design_forest`, `sql_design_amendments`, `sql_design_ledger`, `sql_first_units_valid`, `sql_pass_outcome_of`, `sql_service_health`, `sql_forest_brief`, `sql_orchestrator_queue`, `sql_active_suppressions`, `sql_archives_pending_prune`, `sql_pace`, `sql_pool_daily_share`, `sql_ontology_governance_metrics`, `sql_decisions_due`, `sql_policy_scope_valid`, `sql_policy_expiry_valid`, `sql_policy_word_target`, `sql_policy_burnin_ready`, `sql_auto_prune_gate_ok`, `sql_attestation_fresh_for_class`, `sql_legacy_flag_ok`.

No pass copies CI runs or the check log into the store any more. `sql_ci_flow` and the `checks_by_host` rows of `sql_waste` have ended and answer nothing for a new window. Read check, queue, landing and install time from `merge` (`sql_merge_flow`), and a failed CI run from GitHub.

In answers, `search` and `around` give `result.objects[].head.fields.<property>.value`, `get` gives `observations[]`, and `render` gives `markdown`, `rows` and `truncated`. Check `basis.qualified` before you trust a filtered answer, and follow `continuation` until it is null. A function with parameters takes them on standard input, for example to ask whether more work may start on a quota pool: `ont fn sql_pace <<< '{"parameters":{"pool":"quota-agy"}}'`.

## 3. Ids

A full Id is `{"object_type","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key"}`. A reference parameter takes a full Id; view arguments and `ap` take the key alone.

## 4. Lead writes

- `ap request` records the user's words (`specs/ap/request.md`).
- `ap intent` takes JSON with `op` set to `draft`, `clarify`, `amend`, `answer`, `note`, `lead`, `design`, `assume`, `confirm`, `criterion`, `close`, `retire` or `end_delegation` (`specs/ap/intent.md`). `ap intent check-design <absolute path>` checks a design's structure beforehand.
- `ap unit` writes units (`specs/ap/unit.md`, `specs/ap/unit-run.md`).
- `ont action apply --client <cli>` applies an action, with `request_id`, `"role":"lead"`, `agent` and `session`. `ont action validate` is its dry run. `ont action list NAME <<< '{"domain":"work"}'` shows an action's live parameters; without NAME it names the actions.

The actions, by subject:

- Findings: `open_finding`, `see_finding_again`, `close_finding`, `reopen_finding`, `dismiss_finding`, `plan_finding_as_intent`, `plan_finding_as_unit`.
- Holds, words and principles: `set_hold`, `lift_hold` (needs a `hold_lift` word), `grant_owner_word`, `use_owner_word`, `revoke_owner_word`, `record_principle`, `amend_principle`, `retire_principle`, `set_intent_principles`.
- Hosts and merges: `declare_host`, `declare_trunk`, `request_merge`, `withdraw_merge`, `start_merge`, `permit_landing`, `close_merge`, `refuse_merge`, `sync_trunk`, `mark_merge_installed`.
- Operations and telemetry: `start_agent_session`, `transition_agent_session`, `upsert_automation_rule`, `record_check_run`, `record_eval_run`, `record_service_pass`, `upsert_credit_pool`, `record_approval_packet`.
- Pacing and archives: `set_suppression`, `end_suppression`, `import_offload_archive`, `record_offload_archive`, `prune_offload_archive`, `close_offload_archive`, `grant_standing_prune_policy`, `promote_standing_prune_policy`, `revoke_standing_prune_policy`, `record_restore_attestation`, `record_key_canary`, `stamp_offload_verified_at`, `auto_prune_offload_archive`.
- Waves and questions: `open_wave`, `take_wave`, `block_wave`, `close_wave`, `record_decision`, `set_decision_expectation`, `judge_decision`, `ask_question`, `answer_question`, `withdraw_question`, `upsert_repository`.

## 5. Refusals

Read `code`, `field`, `rule` and `hint`, fix the cause, and never retry the same call unchanged.

- If you do not know whether a write landed, send the exact same body with the same `request_id`. After `request_id_reused`, use a new `request_id`.
- `not_granted` or `role_not_admitted`: set `role`. `role_in_environment`: unset `ONT_ROLE` before `ap`. `not_the_lead`: your session is not the intent's `lead_session`.
- `invalid_parameter` or `submission_criteria`: fix the field or meet the criterion. `revision_conflict`: read again. `wrong_value_type`: pass a full Id.
- `result_too_large`: narrow the filter. `projection_stale`: repair the schema. `store_busy`: wait, then retry.

Reconnect the `ont` MCP server after the engine is installed (`BUILD-AND-DELIVERY.md` section 5). Only the Lead restores a backup (`deploy/README.md`, "The store's backup"). Archival uses `ap-archive` and `ap-storage-check`.
