# External Design Gate

Policy & `ap-adhoc-run`. No hardcoded models/schemas/live `/etc/agent-platform/policy.json` edits (PR+deliver).

|Scope|S1 / S2|Check|
|-|-|-|
|Whole-host/orch/delivery|`agy --task design` / `auto --task review --author-sidecar <s1> --target-artifact <design>`|`ap intent check-design --strict`+`mark_design_reviewed`|
|Schema/Engine/Security/Policy|REQUIRED|`ci/check-ontology-pr.py`+`ci/check-schema-criteria.py`|
|Cross-repo `content/skills/` or `AGENTS.md`|REQUIRED|`ci/check-content.py`+`ci/check-ontology-pr.py`|
|Medium/Low|Optional/Exempt|`ap check`|

## Guards

- 0-token gate: `--check-design-strict` (auto on design `.md`) runs `ap intent check-design --strict`; fail=`design_gate_failed`.
- Budget: `--context-file` post-assembly (`ADVERSARIAL_PREAMBLE_V1`+AGY no-tools+context+target) `<= MAX_AGY_PROMPT_BYTES` else `context_size_exceeded`.
- AGY no-tools: tool-forbidden preamble; no skip-permissions.
- Codex 5h floor: strict home match (`account_aliases`); `<floor`=`codex_5h_quota_below_floor`; unmatched/missing/stale=`codex_5h_quota_unmeasured`.

## Rounds & Provenance

`<=3` rounds: R1 Neon, R2+ Helium surgical patch. Uncited=`[Must-Fix]`. Stage 1 tests NO/`construct=none`; Stage 2 flags framing bias or omitted NO as `[Must-Fix]`. Sidecar (`/var/lib/agent-platform/runs/adhoc/<trace>.run.json`): `exit_code==0`, `failure_reason==null`, `output_sha256`, `author_provenance`, `model_family!=author_family`, `target_artifact_sha256`. SHA-256 proves local integrity. Stop on drift/quota/cap.
