# Ontology work store

Backends: PG17 (`work`, `corpus`) and `/var/lib/ontology-platform/ont/v2/` (`academy_memory.sqlite`, `backup/`; via `ont` only; note: `academy_memory.sqlite` is currently stranded behind PG17 `backend.json` — finding `academy-memory-stranded-by-pg-backend-json` — until multi-domain routing is split). Roles: `deploy/roles.json` (`specs/ap/roles.md`).

## 1. Roles

- **All**: `ap status`, `ap request` (`op: list`), `ont` reads (`help`, `describe`, `search`, `around`, `get`, `aggregate`, `render`, `fn`, `action list`/`validate`).
- **Lead**: `ap request`, `ap intent`, `ap unit`, `ont action apply` (`role: lead`, section 4), `ont schema plan`/`install`.
- **Stages**: read-only. (`not_granted` on a function means schema not installed; `< /dev/null` for 0-arg `describe`/`action list`.)

## 2. Reads

```sh
set -o pipefail
ap status --sql-brief                                         # fallback: ap status --brief (in task dir)
ONT_ROLE=academy ont fn <name> <<< '{}'                       # academy_memory
ont fn sql_check_host <<< '{"parameters":{"host":"pc"}}'      # advisory host lookup
ont fn sql_waste <<< '{"parameters":{"since":"<iso>","until":"<iso>"}}'  # [since, until)
ont fn sql_pace <<< '{"parameters":{"pool":"quota-agy"}}'     # pacing check
ont render <<< '{"view":"intents_open"}'
ont search <<< '{"object_type":"unit","limit":20}'
```

- Zero-arg views: `installs`, `requests_unrouted`, `intents_open`, `units_live`, `runs_running`, `findings_open`, `holds_on_work`, `principles`, `bottlenecks`, `credit_pools`, `eval_runs`, `merge_queue`.
- Views with args: `requests_by_topic` (`topic`), `criteria_of_intent` (`intent`), `units_of_intent` (`intent`), `waves_of_intent` (`intent`), `reviews_of_unit` (`unit`), `runs_of_unit` (`unit`), `wave_handover` (`selector`).
- Functions (`ont fn <name>`): `horizon`, `cost`, `flow`, `share`; SQL `sql_cost_by_role`, `sql_unit_trace`, `sql_check_host`, `sql_open_sessions`, `sql_merge_clearance`, `sql_stop_disposition`, `sql_route_model`, `sql_units_owing_use`, `sql_work_brief`, `sql_waste`, `sql_owner_words`, `sql_relevels`, `sql_merge_queue`, `sql_merge_flow`, `sql_ci_flow`, `sql_wave_brief`, `sql_wave_result`, `sql_open_questions`, `sql_wave_exceptions`, `sql_next_units`, `sql_handover_bytes`, `sql_list_size`, `sql_list_widest`, `sql_wave_cap_room`, `sql_wave_key`, `sql_wave_paths_overlap`, `sql_write_set_overlap`, `sql_design_depth`, `sql_design_depth_level`, `sql_design_forest`, `sql_design_amendments`, `sql_design_ledger`, `sql_first_units_valid`, `sql_pass_outcome_of`, `sql_service_health`, `sql_forest_brief`, `sql_orchestrator_queue`, `sql_active_suppressions`, `sql_archives_pending_prune`, `sql_pace`, `sql_pool_daily_share`, `sql_ontology_governance_metrics`, `sql_decisions_due`, `sql_policy_scope_valid`, `sql_policy_expiry_valid`, `sql_policy_word_target`, `sql_policy_burnin_ready`, `sql_auto_prune_gate_ok`, `sql_attestation_fresh_for_class`, `sql_legacy_flag_ok`.
- Output: `search`/`around` `result.objects[].head.fields.<p>.value`; `get` `observations[]`; `render` `markdown`/`rows`/`truncated`. Check `basis.qualified`; loop `continuation` until null.

## 3. Ids

Full Id: `{"object_type","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key"}`. Refs take full Ids; view args/`ap` take keys.

## 4. Lead writes

- `ap request` (`specs/ap/request.md`); `ap intent` JSON `op: draft|clarify|amend|answer|note|lead|design|assume|confirm|criterion|close|retire|end_delegation` (`specs/ap/intent.md`; pre-check via `ap intent check-design <abs-path>`, structural only); `ap unit` (`specs/ap/unit.md`, `specs/ap/unit-run.md`).
- `ont action apply --client <cli>` (`action validate` dry-run, `request_id`, `"role":"lead"`, `agent`, `session`); list live schemas via `ont action list [NAME|--full] <<< '{"domain":"work"}'`:
  - Findings: `open_finding`, `see_finding_again`, `close_finding`, `reopen_finding`, `dismiss_finding`, `plan_finding_as_intent`, `plan_finding_as_unit`.
  - Holds/words/principles: `set_hold`, `lift_hold` (`hold_lift` word), `grant_owner_word`, `use_owner_word`, `revoke_owner_word`, `record_principle`, `amend_principle`, `retire_principle`, `set_intent_principles`.
  - Hosts/merges: `declare_host`, `declare_trunk`, `request_merge`, `withdraw_merge`, `start_merge`, `permit_landing`, `close_merge`, `refuse_merge`, `sync_trunk`, `mark_merge_installed`.
  - Ops/telemetry: `start_agent_session`, `transition_agent_session`, `upsert_automation_rule`, `record_check_run`, `record_eval_run`, `record_service_pass`, `upsert_credit_pool`, `record_approval_packet`.
  - Pacing/archives: `set_suppression`, `end_suppression`, `import_offload_archive`, `record_offload_archive`, `prune_offload_archive`, `close_offload_archive`, `grant_standing_prune_policy`, `promote_standing_prune_policy`, `revoke_standing_prune_policy`, `record_restore_attestation`, `record_key_canary`, `stamp_offload_verified_at`, `auto_prune_offload_archive`.
  - Waves/questions: `open_wave`, `take_wave`, `block_wave`, `close_wave`, `record_decision`, `ask_question`, `answer_question`, `withdraw_question`, `upsert_repository`.

## 5. Refusals

Fix `code`/`field`/`rule`/`hint`; never retry unchanged:
- Uncertain end -> retry exact body + `request_id`; `request_id_reused` -> new `request_id`.
- `not_granted`/`role_not_admitted` -> set `role`; `role_in_environment` -> unset `ONT_ROLE` for `ap`; `not_the_lead` -> session != `lead_session`.
- `invalid_parameter`/`submission_criteria` -> fix field/criterion; `revision_conflict` -> re-read; `wrong_value_type` -> full Id; `result_too_large` -> narrow filter; `projection_stale` -> repair schema; `store_busy` -> wait & retry.

Reconnect `ont` MCP after engine installs (`BUILD-AND-DELIVERY.md` section 5). Backups: `backup/` (Lead restores). Archival: `ap-archive`, `ap-store-archive`, `ap-storage-check`.
