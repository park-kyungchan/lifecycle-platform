# Using the Ontology work store

Read when querying work state or writing as Lead. Core: `ont-sql` (`/var/lib/ontology-platform/ont/v2/`: `work.sqlite`, `academy_memory.sqlite`).

## 1. Who may do what

| Who | Allowed |
| --- | --- |
| Every agent | `ap status`, `ap request` (`op: list`), `ont` reads (`help`, `describe`, `search`, `around`, `get`, `aggregate`, `render`, `fn`, `action list`/`validate`) |
| Lead & helpers | `ap request`, `ap intent`, `ap unit`, `ont action apply` (`role: lead`, section 4), `ont schema plan`/`install` |
| Stages | Read-only |

Roles: `deploy/roles.json` (`specs/ap/roles.md`). Work functions (`ont fn`) need no role; Academy functions need `ONT_ROLE=academy`. A `not_granted` on a work function means `ap deliver` has not installed the schema; no engine rebuild. `< /dev/null` only for 0-arg `ont describe`/`action list`, not piped JSON.

## 2. Reads and functions

```sh
set -o pipefail
ap status --sql-brief # pre-turn SQL packet
ap status --brief # open intents here
ap status --text # all open work/waits
ont fn <name> <<< '{}' # work domain (role-less)
ONT_ROLE=academy ont fn <name> <<< '{}' # academy_memory
printf '%s\n' '{"view":"intents_open"}' | ont render
ap status --brief "$KEY" # one intent
printf '{"view":"units_of_intent","args":{"intent":"%s"}}\n' "$KEY" | ont render
printf '{"id":{"object_type":"intent","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"%s"}}\n' "$KEY" | ont get
```

- Zero-arg views: `installs`, `requests_unrouted`, `intents_open`, `units_live`, `runs_running`, `findings_open`, `holds_on_work`, `principles`, `bottlenecks`, `credit_pools`, `eval_runs`, `merge_queue`.
- Views with args: `requests_by_topic` (`topic`), `criteria_of_intent` (`intent`), `units_of_intent` (`intent`), `waves_of_intent` (`intent`), `reviews_of_unit` (`unit`), `runs_of_unit` (`unit`).
- Functions (`ont fn <name>`): `horizon`, `cost`, `flow`, `share`; SQL `sql_cost_by_role`, `sql_unit_trace`, `sql_check_host`, `sql_open_sessions`, `sql_merge_clearance`, `sql_stop_disposition`, `sql_route_model`, `sql_units_owing_use`, `sql_work_brief`, `sql_waste`, `sql_owner_words`, `sql_relevels`, `sql_merge_queue`, `sql_merge_flow`, `sql_ci_flow`, `sql_wave_brief`, `sql_wave_result`, `sql_open_questions`, `sql_wave_exceptions`, `sql_next_units`, `sql_write_set_overlap`.
- Response: `search`/`around` -> `result.objects[].head.fields.<p>.value`; `get` -> `observations[]`; `render` -> `markdown`, `rows`, `truncated`. Check `basis.qualified`; loop `continuation` until null.

## 3. Ids

Full Id: `{"object_type","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key"}`. Ref filters/action params take full Ids; view args/`ap` take native keys. Lead picks intent/unit/finding/principle keys; requests/holds auto-generate.

## 4. The Lead's writes

- User words: `ap request` (`specs/ap/request.md`).
- Intents (`draft`, `clarify`, `amend`, `answer`, `note`, `lead`, `design`, `assume`, `confirm`, `criterion`, `close`, `retire`, `end_delegation`): `ap intent` (`specs/ap/intent.md`).
- Units (`add`, `amend`, `ready`, `drop`, `defer`, `undefer`, `used`, `done`, `run`, `approve`, `reject`): `ap unit` (`specs/ap/unit.md`, `specs/ap/unit-run.md`).
- A reference parameter is an Id object `{object_type, namespace, native_key}` (namespace: one `ont search`); apply one action and read its answer before a batch. Plan each finding to its owner (`plan_finding_as_intent`), close or dismiss it: open means unowned.
- Direct Lead actions via `ont action apply --client <cli>` (`action validate` for dry-run) with `request_id`, `"role":"lead"`, `agent`, `session`:

| Action | Purpose |
| --- | --- |
| `open_finding`, `see_finding_again`, `close_finding`, `reopen_finding`, `dismiss_finding`, `plan_finding_as_intent`, `plan_finding_as_unit` | Findings |
| `set_hold`, `lift_hold` | Block/unblock (`hold_lift` word) |
| `grant_owner_word`, `use_owner_word`, `revoke_owner_word` | Owner words |
| `record_principle`, `amend_principle`, `retire_principle`, `set_intent_principles` | Principles |
| `declare_host`, `declare_trunk` | Host/trunk |
| `request_merge`, `withdraw_merge`, `start_merge`, `permit_landing`, `close_merge`, `refuse_merge`, `sync_trunk`, `mark_merge_installed` | Merge train & `ap deliver` |
| `start_agent_session`, `transition_agent_session`, `upsert_automation_rule` | Sessions, rules |
| `record_check_run`, `record_eval_run`, `upsert_credit_pool` | Checks, evals, pools |
| `record_approval_packet` | A unit's approval packet (time, digest) |
| `open_wave`, `take_wave`, `block_wave`, `close_wave`, `record_decision`, `ask_question`, `answer_question`, `withdraw_question`, `upsert_repository` | Waves, questions |

## 5. Refusals and recovery

Fix `code`, `field`, `rule`, `hint`; never retry refused calls unchanged.

| Refusal | Cause & fix |
| --- | --- |
| Uncertain end / `after` | Retry exact body + `request_id` |
| `request_id_reused` | New body needs new `request_id` |
| `not_granted`, `role_not_admitted` | Missing/unlisted `role` |
| `role_in_environment` | Unset `ONT_ROLE` before `ap` writes |
| `not_the_lead` | Session != `lead_session` |
| `invalid_parameter` / `submission_criteria` | Fix invalid field or `failed` criterion |
| `revision_conflict` | Key exists/concurrent update: re-read or pick new key |
| `wrong_value_type` (`/where`) | Pass full Id in ref filter |
| `result_too_large` | Narrow by `status` or ref filter |
| `projection_stale` | Repair schema/projection mismatch |
| `store_busy` | Retry after short wait (`ap` retries) |

Reconnect `ont` MCP after engine installs (`BUILD-AND-DELIVERY.md` section 5). Backups: `/var/lib/ontology-platform/ont/v2/backup/` (authorized Lead restores only). Archival: `ap-store-archive`, `ap-storage-check`, `docs/adr/ADR-001-storage-scaling-osv2-cloudsql.md`.
