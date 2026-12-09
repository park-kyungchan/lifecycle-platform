# Using the Ontology work store

Read when querying work state or writing as Lead. Store core: `ont-sql` (WAL SQLite under `/var/lib/ontology-platform/ont/v2/`: `work.sqlite`, `academy_memory.sqlite`).

## 1. Who may do what

| Who | Allowed |
| --- | --- |
| Every agent | `ap status`, `ap request` (`op: list`), `ont` reads (`help`, `describe`, `search`, `around`, `get`, `aggregate`, `render`, `fn`, `action list`, `action validate`) |
| Lead & helpers | `ap request`, `ap intent`, `ap unit`, `ont action apply` (`role: lead`, section 4), `ont schema plan` / `install` |
| Stages | Read-only |

Roles match `deploy/roles.json` (`specs/ap/roles.md`). Use `< /dev/null` only for 0-arg `ont describe` / `ont action list`, never on piped JSON (`ont fn`, `render`, `get`, `action apply`).

## 2. Reads and functions

```sh
set -o pipefail
ap status --sql-brief # fast pre-turn SQL packet (sql_work_brief + sql_route_model)
ap status --brief # open intents in current task dir
ap status --text # all open work and Lead waits
ONT_ROLE=lead ont fn <name> <<< '{}' # work domain
ONT_ROLE=academy ont fn <name> <<< '{}' # academy_memory
printf '%s\n' '{"view":"intents_open"}' | ont render
ap status --brief "$KEY" # one intent from anywhere
printf '{"view":"units_of_intent","args":{"intent":"%s"}}\n' "$KEY" | ont render
printf '{"id":{"object_type":"intent","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"%s"}}\n' "$KEY" | ont get
```

- Zero-arg views: `intents_open`, `units_live`, `runs_running`, `findings_open`, `holds_on_work`, `principles`, `requests_unrouted`, `installs`, `bottlenecks`, `credit_pools`, `eval_runs`.
- Single-arg views (native key): `units_of_intent` / `criteria_of_intent` (`intent`), `runs_of_unit` / `reviews_of_unit` (`unit`), `requests_by_topic` (`topic`).
- Store functions (`ont fn <name>` with JSON stdin): `horizon`, `cost`, `flow`, `share`; SQL functions `sql_cost_by_role`, `sql_unit_trace`, `sql_check_host`, `sql_open_sessions`, `sql_release_plans`, `sql_merge_clearance`, `sql_stop_disposition`, `sql_route_model`, `sql_units_owing_use`, `sql_work_brief`, `sql_waste`, `sql_owner_words`, `sql_relevels`.
- Schema planning: `ont schema plan <schema-file>` diffs a candidate schema before `ont schema install`.
- Response: `search`/`around` -> `result.objects[].head.fields.<prop>.value`; `get` -> `observations[]` matching `head`; `render` -> `markdown`, `rows`, `truncated`. Check `result.basis.qualified` and loop `result.continuation` until null.

## 3. Ids

Full Id: `{"object_type","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key"}`. `search` ref filters and action params take full Ids; view args and `ap` take native keys. Lead picks intent/unit/finding/principle keys; requests/holds auto-generate.

## 4. The Lead's writes

- User words: `ap request` (`specs/ap/request.md`).
- Intents (`draft`, `clarify`, `amend`, `answer`, `note`, `lead`, `design`, `assume`, `confirm`, `criterion`, `close`, `retire`, `end_delegation`): `ap intent` (`specs/ap/intent.md`).
- Units (`add`, `amend`, `ready`, `drop`, `defer`, `undefer`, `used`, `done`, `run`, `approve`, `reject`): `ap unit` (`specs/ap/unit.md`, `specs/ap/unit-run.md`).
- Direct Lead actions via `ont action apply --client <cli>` (`ont action validate` for dry-run) with `request_id`, `"role":"lead"`, `agent`, `session`:

| Action | Purpose |
| --- | --- |
| `open_finding`, `see_finding_again`, `close_finding`, `reopen_finding`, `dismiss_finding` | Finding/lesson lifecycle |
| `plan_finding_as_intent`, `plan_finding_as_unit` | Link finding to intent/unit |
| `set_hold`, `lift_hold` | Block/unblock effect (`lift_hold` needs a granted `hold_lift` word) |
| `grant_owner_word`, `use_owner_word`, `revoke_owner_word` | Owner word for High/irreversible acts |
| `record_principle`, `amend_principle`, `retire_principle`, `set_intent_principles` | Standing user wants & bindings |
| `declare_host` | Register worker node (`host`, `node`, `machine`) |
| `start_agent_session`, `transition_agent_session`, `record_session_event`, `upsert_automation_rule` | Orchestrator sessions, events, rules |
| `record_disposition`, `record_check_run`, `record_release_plan`, `record_eval_run`, `upsert_credit_pool` | Dispositions, checks, release/eval runs, credit pools |

## 5. Refusals and recovery

Fix `code`, `field`, `rule`, `hint`; never retry refused calls unchanged.

| Refusal | Cause & fix |
| --- | --- |
| Uncertain end / `after` | Retry exact body + `request_id` (`already_applied` on prefix) |
| `request_id_reused` | New body needs new `request_id` |
| `not_granted`, `role_not_admitted` | Missing/unlisted `role` |
| `role_in_environment` | Unset `ONT_ROLE=lead` before `ap` writes (`ONT_ROLE` is for `ont fn`) |
| `not_the_lead` | Session != `lead_session` |
| `invalid_parameter` / `submission_criteria` | Fix invalid field or `failed` criterion |
| `revision_conflict` | Key exists/concurrent update — re-read or pick new key |
| `wrong_value_type` (`/where`) | Pass full Id in ref filter |
| `result_too_large` | Narrow query with `status` or ref filter |
| `projection_stale` | Repair schema/projection mismatch |
| `store_busy` | Retry after short wait (`ap` retries) |

Reconnect `ont` MCP after engine installs (`BUILD-AND-DELIVERY.md` section 5). Backups: `/var/lib/ontology-platform/ont/v2/backup/` (authorized Lead restores only). Scaling/archival: `ap-store-archive`, `ap-storage-check`, `docs/adr/ADR-001-storage-scaling-osv2-cloudsql.md`.
