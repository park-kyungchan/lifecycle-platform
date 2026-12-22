# Bounded Prompt and Artifact Optimization (`ap evolve`)

Purpose: evaluate a baseline target against an optional candidate over a deterministic evaluation suite under a strict iteration cap, emitting a structured JSON proposal (`accept` or `reject`) and optionally recording the evaluation outcome to the Ontology work store via `record_eval_run`.

## Requirements

- R1: CLI arguments and usage validation. `ap evolve --target <path> --goal <reduce_cost|improve_accuracy|reduce_latency> --suite <runner_path> [--candidate <path>] [--max-iterations <1..5>] [--record] [--store <path>]` validates all flags before running any suite; unknown flags, missing required flags, unsupported goals, or nonexistent `--target`, `--suite`, or `--candidate` files are refused with exit 2 and JSON error code `invalid_input` on standard error.
- R2: Iteration budget cap. `--max-iterations` defaults to `3` and must lie in `1..=5`; any value below `1` or above `5` (including non-positive or >5 integers) is refused with exit 2 and JSON error code `iteration_cap_exceeded` on standard error before invoking the suite.
- R3: Deterministic baseline vs candidate execution. `ap evolve` invokes `--suite <runner_path>` twice (once with `AP_EVOLVE_ROLE=baseline` and `AP_EVOLVE_SUBJECT=<target>`, once with `AP_EVOLVE_ROLE=candidate` and `AP_EVOLVE_SUBJECT=<candidate_or_target>`, plus `AP_EVOLVE_TARGET`, `AP_EVOLVE_CANDIDATE`, `AP_EVOLVE_GOAL`, and `AP_EVOLVE_MAX_ITERATIONS`), parsing each run's JSON summary (`passed`, `total`, `pass_rate`, `elapsed_ms`, optional `cost_usd_micros` and `suite`). A suite process that exits non-zero or emits invalid JSON is refused with exit 3 and error code `suite_failed`.
- R4: Delta computation and structured JSON proposal. Standard output receives one JSON proposal object holding `verdict` (`accept` or `reject`), `reason`, `goal`, `target`, `candidate_path`, `suite`, `iterations_budget`, `baseline`, `candidate`, and `delta` (`passed`, `pass_rate`, `elapsed_ms`, `cost_usd_micros`).
- R5: Goal-aware acceptance and regression guard. Any candidate whose `pass_rate` is strictly lower than baseline is always rejected (`accuracy_regressed`). Otherwise: `improve_accuracy` accepts iff `candidate.pass_rate > baseline.pass_rate`; `reduce_latency` accepts iff `candidate.elapsed_ms < baseline.elapsed_ms`; `reduce_cost` accepts iff `candidate.cost_usd_micros < baseline.cost_usd_micros`.
- R6: Store recording with `--record`. When `--record` is set, `ap evolve` invokes `ont` (`ONT_BIN` if set, else `ont` on `PATH`, passing `--store <path>` when given) with action `record_eval_run` under role `measure`, recording candidate `passed`, `failed`, `stopped: 0`, `score_bps`, and `cost_usd_micros` as an `eval_run` object, and includes the store response under `recorded` in the proposal JSON.
- R7: Help output and README documentation. `ap evolve --help` exits 0 and prints usage naming all supported flags; `ap --help` lists `evolve` pointing to section `## Evolve` of `crates/ap/README.md`.

## Interface

- CLI: `ap evolve --target <path> --goal <reduce_cost|improve_accuracy|reduce_latency> --suite <runner_path> [--candidate <path>] [--max-iterations <1..5>] [--record] [--store <path>]`
- Implementation: `crates/ap/src/evolve.rs`
- Tests: `crates/ap/tests/evolve.rs`
