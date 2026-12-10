# The gate (`ap gate`)

Purpose: wait on a pull request's required checks (`ap gate`). `ap gate merge` is retired with `specs/ap/merge.md#R16`.

Design basis (corpus citations):
- Apollo advances an entity to the latest state that passes all constraints and issues actions only while constraints hold (`/root/workspace/external/reference-docs/palantir/docs/apollo/core/plans-and-constraints.md:49,115-119`).

## Requirements

- R1: Retired with the merge train.
- R2: Retired with the merge train.
- R3: Retired with the merge train.
- R4: Retired with the merge train.

## Interface

- CLI: `ap gate < request.json`
- Implementation: `crates/ap/src/gate.rs`
- Tests: `crates/ap/tests/gate.rs`
