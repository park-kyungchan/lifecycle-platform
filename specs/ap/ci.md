# The hosted check: once for a tree, the test job only when a test input changed, in shards

Purpose: the workflow of the hosting service (`.github/workflows/rust.yml`) checks a tree once, skips the job `test` only for changes that no step of it reads, and runs that job in parallel shards of the one check script, while the required check keeps its name `rust`. Design record: `docs/designs/cicd-merge-lifecycle.md`, section 2.5.

Design basis (corpus citations):
- A check runs for each resource a change touches, and all must pass before the merge (`/root/workspace/external/reference-docs/palantir/docs/foundry/global-branching/core-concepts.md:77-81`).

## Requirements

- R1: A tree that passed is not checked again. On a push to the trunk branch every job but the aggregate ends with success in the first step after the checkout, running no build and no test, when the pushed commit already has a check `rust` of GitHub Actions with the conclusion `success`, or when it is a two-parent commit whose tree equals its second parent's tree and that parent has one. The step reads the check runs with the workflow's own read-only token; a read that fails runs the job in full. The jobs run in full all the same when the push changed `Cargo.lock`, `rust-toolchain.toml`, a path under `engine/`, any `Cargo.toml` or a path under `.cargo/`, and on a schedule every fifth day on the trunk branch, so that the caches the pull requests restore are saved; each shard of R2 saves its cache under a key of its own.
- R2 [draft]: The shards. `./check test --shard <name>` runs one entry of `ci/test-shards.json`: a set of test binaries of `crates/ap/tests`, or the entry `tail` with every other step of the mode `test` (the installer test, the unit and documentation tests, the scope step, the rehearsal, the tests that need the built engine, the suites and the guard of the work directory). An unknown name is `usage` (exit 2). `./check test` without `--shard` runs every step as before. The job `test` of the workflow is a matrix over the entries. A test of `ci/` fails when a file `crates/ap/tests/*.rs` is named by no entry or by two.
- R3 [draft]: The no-test set. The job `test` ends with success in its first step, running nothing, only when a base to compare exists and every path the pull request or the push changed matches a pattern of the member `no_test` of `ci/job-inputs.json`; a path that matches none, a run without a base (the schedule, a first push) and a failed comparison run the job. The set holds `docs/**`, `content/**`, `specs/**` and the root `README.md`, and never `specs/ap/roles.md`, `specs/evals/questions.md` or another README. A test of `ci/` fails when a Rust source under `crates/` or `engine/` (by `include_str!`, `include_bytes!` or a path joined to `CARGO_MANIFEST_DIR`), a step of the mode `test` of `check`, or a file of `ci/` that only that mode runs names a path that a pattern of the set matches. The jobs `python` and `lint` run for every change; `engine` keeps its own rule.
- R4 [draft]: Drafts. For a draft pull request no job runs and the aggregate job does not run either, so the head gets no check `rust`. The event `ready_for_review` always runs the jobs.
- R5: The aggregate. The job `rust` needs every other job and passes when each ended with success, a job ended by R1 or R3 being one that ended with success; it fails when one failed, was cancelled or was skipped by the workflow. Its name and the creator of its check do not change.
- R6: The candidate of the train. A push to `refs/heads/train/**` runs the jobs as a pull request's push does, with R3's changed paths (until `ci/job-inputs.json` brings R3's no-test set, the workflow's existing scope rule) and the `engine` job's diff taken against the candidate's first parent (`HEAD^1`, the trunk's tip; the checkout fetches depth 2) instead of `github.event.before`; the train deletes the branch after the merge closes (`specs/ap/merge.md#R10`).
- R7 [draft]: The unit path. A unit's implementer stage opens the unit's pull request as a draft. `ap unit run` starts a verifier's round (`specs/ap/unit-run.md#R19`) on a head only when the record of `ap check` (`specs/ap/check.md`) holds a run of `./check` that ended with exit 0 for the unit's repository and that head; without one it runs `ap check` on the unit's worktree itself, and a failure stops the unit with the cause `check_failed`. It does not wait for the hosting service's check before the verifier. When the verifier accepts the head, it marks the pull request ready and the gate of `specs/ap/unit-run.md#R17` waits for the required check on that head, before the approval of a guarded head and before the merge is requested (`specs/ap/merge.md#R15`); a required check that fails there sends the unit to its implementer as a `repair` does and counts in the limit of `specs/ap/unit-run.md#R21`.

## Interface

- Workflow: `.github/workflows/rust.yml`
- Lists: `ci/test-shards.json`, `ci/job-inputs.json`
- Script and tests: `ci/tree-checked.sh`, `ci/test_tree_checked.py`, `ci/test_ci_lists.py`

## Not included

- No self-hosted runner, no change of the required checks of a ruleset, no selection of single tests inside a job.
