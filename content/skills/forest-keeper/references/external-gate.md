# External Design & Cross-Family Review Gate

Route via `/etc/agent-platform/policy.json` and `/usr/local/bin/ap-adhoc-run`. Never hardcode model names or schema versions.

## Trigger Matrix

| Scope | Stage 1 Design | Stage 2 Review | Check |
| --- | --- | --- | --- |
| Whole-host / orchestration / delivery | `ap-adhoc-run --runtime agy --task design` | `ap-adhoc-run --runtime auto --task review --author-sidecar <s1> --target-artifact <design>` | `ap intent check-design` + `mark_design_reviewed` |
| Schema / Engine / Security / Policy | REQUIRED | REQUIRED | `ci/check-ontology-pr.py` + `ci/check-schema-criteria.py` |
| Cross-repo `content/skills/` or `AGENTS.md` | REQUIRED | REQUIRED | `ci/check-content.py` + `ci/check-ontology-pr.py` |
| Medium single-module change | Optional | PR diff review | `ap check` + CI |
| Low doc/typo/JSON edit | Exempt | Exempt | `ap check` |

## Sidecar Provenance (`/var/lib/agent-platform/runs/adhoc/<trace>.run.json`)

Metadata-only, atomic (never under `/root/workspace/work/`). Fields: `task_class`, `runtime`, `model`, `model_family`, `exit_code`, `timed_out`, `dry_run`, `failure_reason`, `output_bytes`, `output_sha256`, `author_family`, `author_provenance` (`verified_sidecar|explicit_flag|null`), `author_sidecar`, `target_artifact_sha256`, `candidates_skipped`, `fallback_reason`.

Pre-existing/external designs pass `--author-family {anthropic,google,openai}` (`explicit_flag`) and log origin, family, SHA-256, and check note in the review log.

## Gate & Refusals

Stage 1 tests NO/`construct=none`; Stage 2 flags framing bias or omitted NO as `[Must-Fix]`. Before `mark_design_reviewed`: clear `[Must-Fix]`, confirm `exit_code == 0`, `failure_reason == null`, non-empty review == `output_sha256`, `author_provenance` in `(verified_sidecar, explicit_flag)` (never `null`), `model_family not in (author_family, "unknown")`, and for `verified_sidecar` design == `target_artifact_sha256` (`explicit_flag` logs external SHA-256). SHA-256 proves local integrity. Refusals: `author_sidecar_invalid`, `author_sidecar_artifact_mismatch`, `author_family_mismatch`, `same_family_reviewer_forbidden`, `no_cross_family_reviewer`. On exhaustion, stop.
