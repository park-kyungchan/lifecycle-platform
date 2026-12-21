# External Design Gate

No hardcoded models/schemas or live `/etc/agent-platform/policy.json` edits (PR+deliver).

|Scope|S1/S2|Check|
|-|-|-|
|Whole-host/orch/del|`agy --task design` / `auto --task review --author-sidecar <s1> --target-artifact <d>`|`check-design --strict`+`mark_design_reviewed`|
|Schema/Engine/Sec/Pol|REQ|`check-ontology-pr.py`+`check-schema-criteria.py`|
|Skills/`AGENTS.md`|REQ|`check-content.py`+`check-ontology-pr.py`|
|Med/Low|Opt|`ap check`|

## Guards
- `--check-design-strict`->`ap intent check-design --strict` (`design_gate_failed`); `--context-file` post-assembly `<=MAX_AGY_PROMPT_BYTES` (`context_size_exceeded`).
- AGY: tool-forbidden preamble, no skip-permissions. Codex 5h: strict home (`account_aliases`), `<floor`=`codex_5h_quota_below_floor`, missing/stale=`codex_5h_quota_unmeasured`.

## Rounds, Provenance & Confirm
`<=3`: R1 Neon, R2+ Helium patch. Uncited=`[Must-Fix]`. Stop on drift/quota/cap.
Stage 1 tests NO/`construct=none`; Stage 2 flags framing bias or omitted NO as `[Must-Fix]`.
Sidecar: `exit_code==0`, `failure_reason==null`, `timed_out==false`, `dry_run==false`, `output_sha256`==review SHA-256, `author_provenance` in (`verified_sidecar`|`explicit_flag`), `model_family`!=`author_family` (!=null/`"unknown"`), `target_artifact_sha256`==design SHA-256. SHA-256 proves local integrity.
Confirm (JSON stdin, `specs/ap/intent.md#R11,R27`, `ontology/rehearsal.sh:271-274`; preflight `{"op":"readiness","intent","for","agent","session",...}` no `request_id` -> `ready==true`): 1) `ap intent` `{"op":"design",...}` (no `ONT_ROLE=lead`); verify Stage 2 `Verdict: ACCEPT` + `0` Must-Fix + `verified_sidecar` + live file/report SHA-256 match -> 2) `ONT_ROLE=lead ont action apply` `start_unit_review` (`kind="plan"`, full `Id` `intent`) -> 3) `close_unit_review` (`review` `Id` from `result.edits[]`, `verdict="accept"`, `parameters.session`=review session, `report`, `report_sha256`) -> 4) single `ont get` readback of `intent`+`review` (verify live file SHA-256 == `review.head` == `digest`) then `mark_design_reviewed` (`intent`,`review`,`digest`->`intent.plan_design`, `expected` revisions) -> 5) if `draft`/`assumed`, `ap intent` `{"op":"confirm",...}` (fresh user `by` `said_at>amended_at`, never bypass `by_older_than_amendment`; or `delegation` request ref + `reason`) + `{"op":"show"}` readback.
