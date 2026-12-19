# Whole-Host External Design & Cross-Family Review Gate

Route via `/etc/agent-platform/policy.json` and picker scripts (`/root/.agents/skills/agy-print/scripts/agy-pick`, `/root/.agents/skills/claude-print/scripts/claude-pick`). Never hardcode model names.

## Trigger Matrix

| Scope | Stage 1 Design | Stage 2 Review | Check |
| --- | --- | --- | --- |
| Whole-host architecture / multi-host / orchestration / delivery / new front-door or dashboard | REQUIRED (`agy-pick --task design`) | REQUIRED (`claude-pick --task review` or `ap-adhoc-run --runtime <family != Stage 1 author> --task review`) | `ap intent check-design <abs-path>` + `mark_design_reviewed` |
| Schema / Engine / Security / Policy (`ontology/work.schema.json`, `engine/`, `deploy/roles.json`, `ap-door`, `policy.json`) | REQUIRED | REQUIRED | `ci/check-ontology-pr.py` + `ci/check-schema-criteria.py` |
| Cross-repo `content/skills/` or `AGENTS.md` behavioral changes | REQUIRED | REQUIRED | `ci/check-content.py` + `ci/check-ontology-pr.py` |
| Medium single-module feature/bugfix | Optional | PR diff review | `ap check` + CI |
| Low doc/typo/declarative JSON edit | Exempt | Exempt | `ap check` |

## Adhoc Sidecar Contract (`/var/lib/agent-platform/runs/adhoc/<trace>.run.json`)

Write metadata-only sidecars atomically (never under `/root/workspace/work/`, which `ap measure sessions` scans as unit stages). Required keys: `trace_id`, `runtime`, `role`, `model`, `effort`, `account`, `session`, `started_at`, `ended_at`, `duration_seconds`, `exit_code`, `log_path` (optional: `task_class`, `lane`, `target_design_path`, `target_design_sha256`, `author_runtime`, `verdict`, `must_fix_count`, `should_fix_count`, `fallback_reason`). Zero prompt bodies, credentials, tokens, PII, or Academy text.

## Fallback (`claude-pick` exit `3`) & Pre-Confirm Gate

On exit `3`: run an independent separate-family reviewer (`ap-adhoc-run --runtime codex --task review` when Stage 1 author is `agy` and `codex` is allowed by `policy.json`, else `agy-pick --task review`), set `fallback_reason: "claude_pick_exhausted"`, and show on the opening board (`report`). If no separate-family reviewer is available, stop and report — never fall back to the same family. `ap intent check-design <abs-path>` is structural/storeless only. Record `name_design` and `mark_design_reviewed` (`kind: "plan"|"design"`, linked to `intent`) before `confirm_intent` (exempt from `watch:compliance` `review_unit_missing`).
