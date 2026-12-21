# External Design Gate

No hardcoded models/schemas or live `/etc/agent-platform/policy.json` edits (PR+deliver).

|Scope|S1/S2|Check|
|-|-|-|
|Whole-host/orch/del|`agy --task design` / `auto --task review --author-sidecar <s1> --target-artifact <d>`|`check-design --strict`+`mark_design_reviewed`|
|Schema/Engine/Sec/Pol|REQ|`check-ontology-pr.py`+`check-schema-criteria.py`|
|Skills/`AGENTS.md`|REQ|`check-content.py`+`check-ontology-pr.py`|
|Med/Low|Opt|`ap check`|

## Guards
- 0-token: `--check-design-strict` (auto on design `.md`) -> `ap intent check-design --strict`; fail=`design_gate_failed`.
- Budget: `--context-file` post-assembly (`ADVERSARIAL_PREAMBLE_V1`+AGY no-tools+context+target) `<=MAX_AGY_PROMPT_BYTES` else `context_size_exceeded`.
- AGY no-tools: tool-forbidden preamble; no skip-permissions.
- Codex 5h: strict home (`account_aliases`); `<floor`=`codex_5h_quota_below_floor`; unmatched/missing/stale=`codex_5h_quota_unmeasured`.

## Rounds & Provenance
`<=3`: R1 Neon, R2+ Helium surgical patch. Uncited=`[Must-Fix]`. Stop on drift/quota/cap.
Stage 1 tests NO/`construct=none`; Stage 2 flags framing bias or omitted NO as `[Must-Fix]`.
Sidecar: `exit_code==0`, `failure_reason==null`, `timed_out==false`, `dry_run==false`, `output_sha256` non-empty==review file SHA-256, `author_provenance` non-null (`verified_sidecar`|`explicit_flag`), `model_family` & `author_family` non-null `!="unknown"` and `model_family!=author_family`, `target_artifact_sha256`==design file SHA-256. SHA-256 proves local integrity.
