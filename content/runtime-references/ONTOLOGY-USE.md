# Using the Ontology work store

Read when reading work state from the store or writing as Lead: requests, intents, criteria, units, runs, reviews, findings, holds, principles, installs, hosts. Default store core is `ont-sql` (per-domain WAL SQLite under `/var/lib/ontology-platform/ont/v2/`, e.g. `work.sqlite`, `academy_memory.sqlite`).

## 1. Who may do what

| Who | Allowed |
| --- | --- |
| Every agent | `ap status`, `ap request` (`op: list`), `ont` reads (`help`, `describe`, `search`, `around`, `get`, `aggregate`, `render`, `fn`, `action list`, `action validate`) |
| Lead & authorized helpers | `ap request`, `ap intent`, `ap unit`, `ont action apply` (`role: lead`, section 4), `ont schema plan` / `install` |
| Stages | Read-only (no writes) |

Roles are checked against `deploy/roles.json` (`specs/ap/roles.md`). Inspect live schema/actions via `ont describe < /dev/null` and `ont action list < /dev/null` (without `< /dev/null` they block on stdin).

## 2. Reads and functions

```sh
set -o pipefail
ap status --brief        # open intents in current task dir
ap status --text         # all open work and Lead waits
printf '%s\n' '{"view":"intents_open"}' | ont render
ap status --brief "$KEY" # one intent from anywhere
printf '{"view":"units_of_intent","args":{"intent":"%s"}}\n' "$KEY" | ont render
printf '{"id":{"object_type":"intent","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"%s"}}\n' "$KEY" | ont get
```

- Zero-arg views: `intents_open`, `units_live`, `runs_running`, `findings_open`, `holds_on_work`, `principles`, `requests_unrouted`, `installs`, `bottlenecks`.
- Single-arg views (native key): `units_of_intent` / `criteria_of_intent` (`intent`), `runs_of_unit` / `reviews_of_unit` (`unit`), `requests_by_topic` (`topic`).
- Store functions (`ont fn <name>` with JSON parameters on stdin): active `work.schema.json` functions `horizon`, `cost`, `flow`, `share`; candidate SQL functions (`ontology/work.v30.candidate.schema.json`, `ont-sql`) `sql_cost_by_role`, `sql_unit_trace`, `sql_check_host`, `sql_open_sessions`, `sql_release_plans`.
- Schema planning: `ont schema plan <schema-file>` diffs a candidate schema against installed domain bytes and lists every head touched by breaking changes before `ont schema install`.
- Response fields: `search`/`around` -> `result.objects[].head.fields.<prop>.value`; `get` -> `observations[]` matching `head`; `render` -> `markdown`, `rows`, `truncated`. Check `result.basis.qualified` (`false` = incomplete) and loop on `result.continuation` until null.

## 3. Ids

Full Id: `{"object_type","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key"}`. Reference filters in `search` and action parameters take full Ids; view args and `ap` verbs take native keys. Lead picks keys for intents, units, findings, and principles; requests and holds generate keys.

## 4. The Lead's writes

- User words: `ap request` (`specs/ap/request.md`).
- Intents (`draft`, `clarify`, `amend`, `answer`, `note`, `lead`, `design`, `assume`, `confirm`, `criterion`, `close`, `retire`, `end_delegation`): `ap intent` (`specs/ap/intent.md`), never hand-applied.
- Units (`add`, `amend`, `ready`, `drop`, `defer`, `undefer`, `used`, `done`, `run`, `approve`, `reject`): `ap unit` (`specs/ap/unit.md`, `specs/ap/unit-run.md`).
- Direct Lead actions via `ont action apply --client <cli>` (dry-run with `ont action validate`) using stable `request_id`, `"role":"lead"`, `agent`, `session`:

| Action | Purpose |
| --- | --- |
| `open_finding`, `see_finding_again`, `close_finding`, `reopen_finding`, `dismiss_finding` | Lifecycle of a fault, drift, bottleneck, note, or `lesson` |
| `plan_finding_as_intent`, `plan_finding_as_unit` | Link finding to an intent or unit |
| `set_hold`, `lift_hold` | Block/unblock an effect until condition holds (one active hold per effect) |
| `record_principle`, `amend_principle`, `retire_principle`, `set_intent_principles` | Standing user wants and intent bindings |
| `declare_host` | Register a tailnet worker node (`host`, `node`, `machine`) |

## 5. Refusals and recovery

Fix what `code`, `field`, `rule`, and `hint` name; never retry a refused call unchanged.

| Refusal | Cause & fix |
| --- | --- |
| Uncertain end / `ap` refusal with `after` | Retry exact body + `request_id` (applied prefix returns `already_applied`) |
| `request_id_reused` | New body requires a new `request_id` |
| `not_granted`, `role_not_admitted` | Missing/unlisted `role` |
| `role_in_environment` | Unset `ONT_ROLE=lead` before writing `ap` calls (`ONT_ROLE` is for `ont fn`) |
| `not_the_lead` | Caller session != intent `lead_session` |
| `invalid_parameter` / `submission_criteria` | Fix invalid field or failed criterion in `failed` |
| `revision_conflict` | Key exists or concurrent update — re-read, reopen, or pick new key |
| `wrong_value_type` (`/where`) | Pass full Id, not native key, in reference filter |
| `result_too_large` | Narrow query with `status` or reference filter |
| `projection_stale` | Schema/projection mismatch — repair before reads |
| `store_busy` | Retry after short wait (`ap` retries automatically) |

Reconnect `ont` MCP after engine installs (`BUILD-AND-DELIVERY.md` section 5). Backups live under `/var/lib/ontology-platform/ont/v2/backup/` (legacy: `/var/lib/ontology-platform/ont/backup/`); only an authorized Lead restores them.
