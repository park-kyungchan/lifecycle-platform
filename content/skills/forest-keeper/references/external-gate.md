# Whole-Host External Design & Cross-Family Review Gate

Route strictly by task class and `/etc/agent-platform/policy.json` using picker scripts (`/root/.agents/skills/agy-print/scripts/agy-pick` and `/root/.agents/skills/claude-print/scripts/claude-pick`). Never hardcode model names.

## Trigger Matrix

| Scope / Trigger Condition | Stage 1: Independent Design (`--task design`) | Stage 2: Adversarial Review (`--task review`) | Mechanical Check |
| --- | --- | --- | --- |
| Whole-host architecture (multi-host VPS/PC/Cloud, orchestration, delivery topology, new front-door or dashboard) | REQUIRED (`agy-pick --task design`) | REQUIRED (`claude-pick --task review`, plan mode) | `ap intent check-design` + `mark_design_reviewed` before `confirm_intent` |
| Schema / Engine / Security / Policy (`ontology/work.schema.json`, `engine/`, `deploy/roles.json`, `ap-door`, `policy.json`) | REQUIRED | REQUIRED | `ci/check-ontology-pr.py` + `ci/check-schema-criteria.py` |
| Cross-repo `content/skills/` or `content/AGENTS.md` behavioral changes | REQUIRED | REQUIRED | `ci/check-content.py` + `ci/check-ontology-pr.py` |
| Medium-risk single-module feature or bugfix | Optional | Standard PR diff review | `ap check` + CI |
| Low-risk doc, typo, or declarative JSON content edit | Exempt | Exempt (deterministic build check) | `ap check` |

## Adhoc Run Sidecar Contract (`/var/lib/agent-platform/runs/adhoc/<trace>.run.json`)

Write metadata-only sidecars atomically under `/var/lib/agent-platform/runs/adhoc/` (never inside `/root/workspace/work/`, which `ap measure sessions` scans as unit stages). Required keys:

- `trace_id`, `runtime`, `role`, `model`, `effort`, `account`, `session`
- `started_at`, `ended_at`, `duration_seconds`, `exit_code`, `log_path`
- Optional: `task_class`, `lane`, `target_design_path`, `target_design_sha256`, `verdict`, `must_fix_count`, `should_fix_count`, `fallback_reason`

Never store prompt bodies, credentials, tokens, PII, or private Academy text in sidecars.

## Fallback When Primary Review Picker Exits `3` (`exhausted`)

If `/root/.agents/skills/claude-print/scripts/claude-pick --task review` exits `3`:

1. Invoke an independent alternate allowed reviewer via `/root/.agents/skills/agy-print/scripts/agy-pick --task review` (separate family from the design author whenever available).
2. Record `fallback_reason: "claude_pick_exhausted"` in the sidecar JSON.
3. Surface the fallback visibly on the opening board (`report` skill).

## Pre-Confirm & Store Gate

Keep `ap intent check-design <path>` strictly storeless (syntax + `## Ontology` + Corpus SSoT `path:line` checks). Record `name_design` and the accepting plan/design review (`kind: "plan"` or `"design"`, linked to `intent`) via `mark_design_reviewed` before `confirm_intent`. Pre-confirm `plan`/`design` reviews linked to an `intent` are exempt from `watch:compliance` `review_unit_missing`.
