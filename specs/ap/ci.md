# The hosted check: once for a tree, by inputs, in shards

Purpose: the workflow of the hosting service (`.github/workflows/rust.yml`) checks a tree once, runs a job only when its inputs changed, and runs the Rust tests in parallel shards, while the required check keeps its name `rust`. Design record: `docs/designs/cicd-merge-lifecycle.md`, section 2.5.

Design basis (corpus citations):
- A check runs for each resource a change touches, and all must pass before the merge (`/root/workspace/external/reference-docs/palantir/docs/foundry/global-branching/core-concepts.md:77-81`).

## Requirements

- R1 [draft]: A tree that passed is not checked again. On a push to the trunk branch every job but the aggregate ends with success in its first step, running no build and no test, when the pushed commit already has a passed check `rust` of GitHub Actions, or when it is a two-parent commit whose tree equals its second parent's tree and that parent has one. The step reads the check runs of the commit with the workflow's own read-only token; a read that fails runs the job in full.
- R2 [draft]: The shards. The job `test` is a matrix over the entries of `ci/test-shards.json`: each entry names a set of test binaries of `crates/ap/tests` or the tail (the unit tests, the rehearsal, the tests that need the built engine and the tests of the suites). `./check test` without a shard runs everything, as before. A test of `ci/` fails when a file `crates/ap/tests/*.rs` is named by no entry or by two.
- R3 [draft]: The inputs. `ci/job-inputs.json` names, for each of the jobs `python`, `lint`, `test` and `engine`, the path patterns whose change runs the job; a job whose patterns match no changed path of the pull request, or of the push, ends with success in its first step. A change of the workflow file, of `check` or of `ci/job-inputs.json` runs every job. A test of `ci/` fails when a Rust source under `crates/` reads, by `include_str!`, `include_bytes!` or a path joined to `CARGO_MANIFEST_DIR`, a path outside `crates/` that no pattern of the job `test` matches.
- R4 [draft]: Drafts. A push to a draft pull request runs no job; the event `ready_for_review` runs the jobs unless the head already has a passed check `rust`. `ap unit run` opens a unit's pull request as a draft and marks it ready when the verifier accepts the head.
- R5 [draft]: The aggregate. The job `rust` needs every other job and passes when each ended with success or was skipped by R1, R3 or R4; it fails when one failed or was cancelled. Its name and the creator of its check do not change.
- R6 [draft]: The candidate of the train. A push to `refs/heads/train/**` runs the jobs as a pull request's push does, with R3's inputs taken against the trunk branch; the train deletes the branch after the merge closes (`specs/ap/merge.md#R7`).

## Interface

- Workflow: `.github/workflows/rust.yml`
- Lists: `ci/test-shards.json`, `ci/job-inputs.json`
- Tests: `ci/test_ci_lists.py`

## Not included

- No self-hosted runner, no change of the required checks of a ruleset, no change of `./check` on a host.
