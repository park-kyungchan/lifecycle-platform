# Reading and writing the work store

Read this when you need more from the store than `ap status --brief` gives, or when you write to it. The store holds what is asked, planned, running, held and broken. Use its own commands: a parser of your own drifts from the schema and reports a wrong state as healthy.

## Reading

| Question | Command |
| --- | --- |
| What is next in this task directory? | `ap status --brief` |
| What is open on the whole host? | `ap status --all --text`; it cuts long lists |
| What is the state of one intent or unit? | `ap status <key> --text` |
| Why did a unit stop, and what did its last review say? | `ap status <unit>`; `--full` prints every field |
| Which holds are active? | `ont search <<< '{"object_type":"hold","where":{"eq":["status","active"]},"limit":50}'` |
| Which intents, or findings, are open? | `ont render <<< '{"view":"intents_open"}'`, `ont render <<< '{"view":"findings_open"}'` |
| What waits in the merge train? | `ap merge status --text` |
| Which decisions are due to be judged? | `ont fn sql_decisions_due <<< '{"parameters":{"kind":"judge_decision"}}'` |
| Did a pull request land? | `ap status --wait --pr <n>` waits for the end; add `--installed` to wait for the installation |
| Which actions may submit this object under the criteria? | `ont action options <<< '{"id":<Id>}'` (optional `"action_type"`; read-only, criteria only, rules via `action validate`) |
| What does a rule, a refusal code or a word of the store mean? | `ap explain <word>` |

`ap explain <type>` says what a type is for, and `ont describe <<< '{"object_type":"unit"}'` prints every property of it, which is long; `ont describe < /dev/null` names all types, views and functions. The member `select` of `ont search` cuts an answer to the properties you name. A function takes its parameters on standard input: `ont fn sql_pace <<< '{"parameters":{"pool":"quota-agy"}}'`. Some answers are very large (all actions, all findings, all requests), so write such an answer to a file and read the part you need. Trust a filtered answer only when `basis.qualified` is true, and follow `continuation` until it is null.

The views `requests_by_topic`, `criteria_of_intent`, `units_of_intent`, `units_live`, `runs_running`, `merge_queue`, `wave_handover`, `principles` (the user's standing wishes) and `bottlenecks` answer narrower questions. The view `holds_on_work` leaves out every hold that names no subject, so it does not show that nothing is held. `ap status --brief` names the newest six active holds and counts the older ones; the member `holds` of `ap status --all` has every one. The times of checks, landings and installations are on the objects of type `merge`; read a failed hosted run on GitHub.

## Writing

The Lead writes with `ap request`, `ap intent`, `ap review` and `ont action apply --client <cli>`; the last takes `action_type`, `request_id`, `agent`, `session`, `"role":"lead"` and `parameters`. `ont action list <name>` prints the form of one action (no standard input body; omit `<name>` and pass `<<< '{"domain":"work"}'` to list one domain).

- A reference to an object is its full id, `{"object_type","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key"}`. The arguments of a view and of `ap` take the key alone.
- When you do not know whether a write arrived, send the same body with the same `request_id` again. After `request_id_reused` take a new one.
- Read `code`, `field`, `rule` and `hint` of a refusal and change what it names. `not_granted` means that your role may not do this, not that something is missing.
- `ont action validate` checks a call without changing an object, but a refused check still leaves a line in the action log.

Some actions are applied only by hand: `record_principle`, `amend_principle`, `retire_principle` and `set_intent_principles` for the user's standing wishes, where a new one names the request it comes from and retires the one it replaces; `revoke_owner_word` for a word that was recorded wrongly; `answer_question` and `withdraw_question`; `set_suppression` and `end_suppression` for a pause of a quota pool; `declare_host` and `upsert_repository` for the inventory; and for archives `import_offload_archive`, `stamp_offload_verified_at`, `auto_prune_offload_archive`, `grant_standing_prune_policy`, `promote_standing_prune_policy` and `revoke_standing_prune_policy`, where every deletion needs the user's word.

The schema still holds actions of the earlier way of orchestrating work: `open_wave`, `take_wave`, `block_wave`, `close_wave`, `upsert_automation_rule`, `start_agent_session` and `transition_agent_session`, of the retired PC attestation channel: `record_restore_attestation` and `record_key_canary`, of the retired dispatch pass: `note_unit_wait`, of the retired unit verb: `add_unit`, `amend_unit`, `mark_plan_reviewed`, `mark_design_reviewed`, `defer_unit`, `undefer_unit`, `approve_unit`, `approve_unit_by_policy`, `record_use`, `drop_unit`, `plan_finding_as_unit` and `record_approval_packet`, of the retired check-run ingest: `record_check_run`, of the readings of a host that nobody read back: `record_host_readings`, and the view `waves_of_intent` of the retired wave lease (no program calls it now). Build nothing new on them.

Only the Lead restores a backup of the store: use `docs/runbooks/ap-pg.md` ("Restore a dump") of `lifecycle-platform` on a host that still has its store, and `docs/runbooks/recover-host.md` on a bare machine only. After the engine was installed, reconnect the `ont` MCP server of a running session.

A change of the schema is designed with the skill `ontology-engineering` and tried on a copy of the live data with `ontology/try`.
