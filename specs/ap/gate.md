# The gate (`ap gate`)

Purpose: wait on a pull request's required checks (`ap gate`). `ap gate merge` is retired with `specs/ap/merge.md#R16`.

Design basis (corpus citations):
- Apollo advances an entity to the latest state that passes all constraints and issues actions only while constraints hold (`/root/workspace/external/reference-docs/palantir/docs/apollo/core/plans-and-constraints.md:49,115-119`).

## Requirements

- R1: Retired with the merge train.
- R2: Retired with the merge train.
- R3: Retired with the merge train.
- R4: Retired with the merge train.

## The judgment of required checks

The check runs of one required check name on the head are judged as `specs/ap/merge.md#R7` says: a run that concluded `SKIPPED` is no evidence either way and is set aside before the newest run is chosen, so a skipped run (that of a draft in a repository whose workflow skips drafts) neither passes the head, nor fails it, nor hides an earlier `SUCCESS` of the same name; among the other runs only the newest decides. A run of another event than `pull_request`, as one started by hand, is not judged. A name whose runs are all skipped waits as a pending one, whether or not the gate marked the pull request ready, and ends at the bound of the phase (`check_timeout`), never as passed and never as `check_failed`. A status context is judged as it is.

## Interface

- CLI: `ap gate < request.json`
- Implementation: `crates/ap/src/gate.rs`
- Tests: `crates/ap/tests/gate.rs`
