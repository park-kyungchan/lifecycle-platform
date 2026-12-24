# The gate (`ap gate`)

Purpose: wait on a pull request's required checks (`ap gate`). `ap gate merge` is retired with `specs/ap/merge.md#R16`.

Design basis (corpus citations):
- Apollo advances an entity to the latest state that passes all constraints and issues actions only while constraints hold (`/root/workspace/external/reference-docs/palantir/docs/apollo/core/plans-and-constraints.md:49,115-119`).

## Requirements

- R1: Retired with the merge train.
- R2: Retired with the merge train.
- R3: Retired with the merge train.
- R4: Retired with the merge train.
- R5: Where the required check is read. The required check is the job `rust` of one workflow file of the repository: `.github/workflows/check.yml` in `park-kyungchan/lifecycle-corpus`, `.github/workflows/rust.yml` in every other. It is read from the Actions API with the repository's credential as it is (`Actions: read-only` of a stage token, `github/README.md`), in public and private repositories alike: `gh api repos/<r>/actions/runs?head_sha=<sha>`, then `gh api repos/<r>/actions/runs/<id>/jobs?filter=latest` (100 a page, at most 10 pages). `statusCheckRollup` and the check runs are not asked for, because a fine-grained token cannot read them in a private repository; the id, status and conclusion of a job are those of its check run. No other credential is tried: a reading that fails is no reading and never a pass.
- R6: Which run decides. Only runs whose `head_sha` is the asked commit and whose `path` is the file of R5 count: of the event `pull_request` for the head of a pull request; of `push`, `workflow_dispatch` or `schedule` for a commit itself (a candidate of the train, the tip of the trunk). The newest by `created_at` decides, a tie by the higher id, so a newer run that has not ended wins over an older one that passed. For the head of a pull request a run whose job was skipped is set aside (`specs/ap/merge.md#R7`). No run, or a run without a job `rust`, is a check that has not passed: it is waited for as a pending one. A list that names more entries than its pages hold, or an entry without its id or time, is no reading.
- R7: What the answer says of the reading. The answers of `ap gate` and of `ap merge request` hold `credential`: `token` when `units.github.stage_tokens` names the repository, else `host` (the login of the caller's `gh`). A reading that GitHub refuses because the credential may not make it (an error of the type `FORBIDDEN`, or the message `Resource not accessible by personal access token`) cannot pass by waiting: `ap gate` ends `github_unreadable` with `unreadable` `forbidden` at the first reading, and `ap merge` refuses `process_failed`. Every other failed reading is read again until the bound of the phase. Both then hold in `detail` what `gh` said, the messages of the answer alone and redacted; `no_answer` stands only where `gh` said nothing.
- R8: The status `lead-review`. `ap gate` lists it after the judged check with `judged` `false`, read once at the end from `repos/<r>/commits/<head>/status`, when the head has one; its `state` is `null` when that read failed. It never decides.

## The judgment of required checks

The runs of the required check on the head (R5, R6) are judged as `specs/ap/merge.md#R7` says: a run that concluded `SKIPPED` is no evidence either way and is set aside before the newest run is chosen, so a skipped run (that of a draft in a repository whose workflow skips drafts) neither passes the head, nor fails it, nor hides an earlier `SUCCESS` of the same name; among the other runs only the newest decides. A run of another event than `pull_request`, as one started by hand, is not judged. A check whose runs are all skipped waits as a pending one, whether or not the gate marked the pull request ready, and ends at the bound of the phase (`check_timeout`), never as passed and never as `check_failed`. A commit status is not judged.

## Interface

- CLI: `ap gate < request.json`
- Implementation: `crates/ap/src/gate.rs`, `crates/ap/src/gate/required.rs`
- Tests: `crates/ap/tests/gate.rs`
