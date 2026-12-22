# Lightweight RSI Seam-Catching Protocol (`[draft]`)

Status: `[draft]` (Wave 21 PR-1b; zero PG17 DDL, zero `engine/` edits, `0 B` `content/` prose delta).

This specification is the single source of truth for the repository's lightweight recursive self-improvement (RSI) seam-catching protocol. It reuses existing `work@59` ontology objects (`Finding`, `Principle`, `Intent`, `Criterion`, `ServicePass`) and Phase 0 deterministic CI checks instead of introducing a daemon, custom DSL, or store-writing design gate.

## Requirements

- R1 [draft]: Closure Ratchet. No `Severity::Act` finding or owner-discovered structural seam defect is closed without either (1) a merged deterministic test executed by CI covering the defect class — a Layer-1 static invariant in `ci/` or a crate unit/integration test (the default, covering Wave 20 Bugs #3 and #7) — or (2) an explicit `non-automatable rationale` in the closing record plus a concrete check entry registered in one of the four Layer-2 seam axes (`config-consumer`, `mutator-detector`, `spec-runtime`, `metric-validity`). Process-discipline defects such as Wave 20 Bug #4 (bypassing `specs/ap/ci.md` under `build.lock` contention) remain tracked on the `spec-runtime` seam axis alongside Wave 20 `#914` (`ap check --verify-ready` / exit `75`).

- R3: Retired with the removal of the seam audit script.

- R4: Retired with the removal of the seam audit script.

- R5 [draft]: Domain Closed-World Invariants and Standing Limits. Phase 0 closed-world invariants in `ci/` run deterministically via `./check python` (zero LLM calls, zero sibling-repo reads in CI): (a) `ci/test_policy_consumption.py` enforces disjoint top-level ownership and closed-world child keys on `host/etc/agent-platform/policy.json` subtrees anchored to real consumer files; (b) `ci/test_systemd_timers.py` enforces parity between `deploy/*.timer` and `crates/ap/src/watch/detect.rs` `TIMERS` with non-empty `UNWATCHED_BY_DESIGN` reasons and zero stale keys; (c) `ci/test_workflow_hygiene.py` enforces least-privilege permissions, concurrency, timeouts, branch/tag push filters, pinned action SHAs, and a `workflow_dispatch` without inputs on `.github/workflows/*.yml` with loud PyYAML failure; (d) `ci/test_static_antipatterns.py` enforces Rules A (no socket `.exists()`/`.try_exists()`/`metadata(` in `crates/ap/tests/**/*.rs`) and B (no bare `fs::rename(` in `crates/ap/src/door.rs` or `crates/ap/src/door/**/*.rs`) with explicit reason-tagged allowlists and no `"origin/main"` grep-lint Rule C. Standing limits: zero new daemons, zero custom DSL, zero PG17 DDL, zero `engine/` edits, zero autonomous merges or skill overwrites, zero per-commit whole-repo LLM scans, zero direct `psql` store bypasses, and zero PII or credentials in prompts or outputs.

## Non-Normative Escalation Banding (`PROJECTED`)

Future operational escalation (no normative requirement ID; calibrated in Wave 22+) follows three informal bands: `L1-log` (single transient signal — log only), `L2-diagnose` (repeated signal — bounded read-only diagnosis), and `L3-escalate` (dual-cited seam — human-reviewed PR or `Intent`, never auto-merge).

## Canonical Adversarial Preamble (`ADVERSARIAL_PREAMBLE_V1`)

Single canonical source consumed by `scripts/ap-adhoc-run` (PR-2). Trailing newline normalized via `.rstrip("\n")`.

```text adversarial-preamble-v1
--- AP ADVERSARIAL PREAMBLE (v1) ---
Neutral-framing gate (Phase 0):
1. Do NOT mirror user or brief framing. Steelman the underlying goal, then actively test the null hypothesis: NO (do not build), construct=none, or reuse existing primitives.
2. Refute flawed premises directly using verified repository or Corpus path:line citations; mark unverified claims explicitly.
3. Strictly separate MEASURED facts from PROJECTED estimates.
--- END AP ADVERSARIAL PREAMBLE ---
```
