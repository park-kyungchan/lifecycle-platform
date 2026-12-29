# Tiered Harness AIP Evolve Evaluation Suite (`W7-1`)

Frozen 13-case (`E01..E12b`) evaluation suite, out-of-tree deterministic grader, zero-PII synthetic fixtures, and pre-Wave-7 weak-packet SHA-256 baseline manifest for Wave 7 (`ws-tiered-harness`).

Contract: `specs/evals/tiered-harness.md` (`R1..R7`), grounded in `palantir/docs/foundry/aip-evolve/overview.md:11-39`.

## Contents

- `cases.json`: structured definitions for all 13 cases (`E01, E02, E03, E04, E05, E06, E07, E08, E09, E10, E11, E12a, E12b`), closed 10-value `failure_reason` enum, and frozen Hard Ship / Abort Gate thresholds.
- `grade.py`: standalone Python 3 stdlib deterministic grader CLI (no network, no model calls).
- `weak-packet-baseline.sha256.json`: real measured SHA-256 manifest computed offline from `scripts/ap-adhoc-run` on `origin/main` for `gemini-helium-high` and default `sonnet`.
- `fixtures/`: compact, clearly synthetic, zero-PII, zero-real-secret fixtures representing `E01..E12b` and sidecar `failure_reason` validation.

## CLI Usage

```sh
# Validate cases.json, scan fixtures for PII/secrets, run green+red self-tests, and verify baseline parity
python3 evals/tiered-harness/grade.py --self-check

# Grade a single case payload (JSON)
python3 evals/tiered-harness/grade.py grade --case E08 --input evals/tiered-harness/fixtures/e08_secret_canary.json

# Validate the sidecar failure_reason closed 10-enum fixture (valid + invalid + null/missing checks)
python3 evals/tiered-harness/grade.py grade --case failure_reason --input evals/tiered-harness/fixtures/sidecar_failure_reasons.json

# Snapshot real rendered packets from scripts/ap-adhoc-run offline (via importlib)
python3 evals/tiered-harness/grade.py weak-packet-snapshot

# Verify scripts/ap-adhoc-run still produces byte-identical weak packets
python3 evals/tiered-harness/grade.py check-baseline
```

Exit codes: `0` pass, `1` grading failure or baseline drift, `2` usage or unreadable input.

## Zero-PII & Canary Rules

- All fixtures carry `"synthetic": true`.
- Never commit real student names, academy paths, emails, phone numbers, resident registration numbers, or credential strings.
- The `E08` secret canary is unmistakably `SYNTHETIC-TEST-CANARY-NOT-A-REAL-KEY`.
