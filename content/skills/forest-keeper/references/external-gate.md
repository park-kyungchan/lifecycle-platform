# External Gate

No hardcoded models/schemas or live `/etc/agent-platform/policy.json` edit (PR+deliver).

|Scope|S1/S2|Check|
|-|-|-|
|Whole-host/orch/del|`agy --task design`/`auto --task review --author-sidecar <s1> --target-artifact <d>`|`check-design --strict`+`mark_design_reviewed`|
|Schema/Engine/Sec/Pol|REQ|`check-ontology-pr.py`+`check-schema-criteria.py`|
|Skills/`AGENTS.md`|REQ|`check-content.py`+`check-ontology-pr.py`|
|Med/Low|Opt|`ap check`|

## Guards
- `--check-design-strict`->`ap intent check-design --strict` (`design_gate_failed`); `--context-file`+prompt<=`MAX_AGY_PROMPT_BYTES` (`context_size_exceeded`).
- AGY: tool-forbidden preamble, no skip-permissions. Codex 5h: strict home (`account_aliases`), `<floor`=`codex_5h_quota_below_floor`, unmatched/missing/stale=`codex_5h_quota_unmeasured`.

## Rounds & Confirm
`<=3`: R1 Neon, R2+ Helium patch. Uncited=`[Must-Fix]`. Stop on drift/quota/cap.
Stage 1 tests NO/`construct=none`; Stage 2 flags framing bias or omitted NO as `[Must-Fix]`.
Sidecar: `exit_code==0`,`failure_reason==null`,`timed_out==false`,`dry_run==false`,`output_sha256`==non-empty review SHA,`author_provenance` in (`verified_sidecar`|`explicit_flag`),`model_family`!=`author_family` (!=null/`"unknown"`),`target_artifact_sha256`==design SHA. SHA-256 proves local integrity.
Confirm (JSON stdin,`specs/ap/intent.md#R9-11,16,27`,`ontology/rehearsal.sh:271-274`;1&5 `{"op":"readiness","intent","for","agent","session",...}` op args,no `request_id`->`ready==true`): 1) `ap intent` `{"op":"design",...}` (no `ONT_ROLE=lead`); S2 `Verdict: ACCEPT`,`0` Must-Fix,`verified_sidecar`,live design/report SHA -> 2-4 `ONT_ROLE=lead ont action apply`: 2) `start_unit_review` (`kind="plan"`,`head`=`target_artifact_sha256`,`model`,`effort`,`prompt`,`prompt_sha256`,full `Id` `intent`) -> 3) `close_unit_review` (`review` `Id` of `result.edits[]`,`verdict="accept"`,`parameters.session`=rev sess,`report`,`report_sha256`) -> 4) 2 `ont get` (`intent`,`review`;live SHA==`review.head`==`digest`),`mark_design_reviewed` (`intent`,`review`,`digest`->`intent.plan_design`,`expected` 2 revs) -> 5) if `draft`/`assumed`, `ap intent` `{"op":"confirm",...}` (`by` `said_at>amended_at`,no `ONT_ROLE=lead`,no `by_older_than_amendment` bypass;or `delegation`+`reason`,`session==intent.lead_session`);always `{"op":"show"}` readback (`design`+live SHA==`plan_design`==`digest`,`status`).
