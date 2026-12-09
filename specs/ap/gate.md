# The gate and deterministic merge-relevel loop (`ap gate`)

Purpose: wait on a pull request's required checks (`ap gate`) and, in `ap gate merge`, deterministically re-level an accepted pull request against a moving base branch, carry forward its accepting review, wait for required checks, and merge with `--match-head-commit` without spending a Lead turn per base move.

Design basis (corpus citations):
- Parallel pull requests that are each green on stale bases can break trunk together and require re-leveling against current `main`, serializing only on overlap (`/root/workspace/external/reference-docs/youtube/aidotengineer/2026-11-09-hX140a5klW0.md:21,25,63`).
- Parallel agent pull requests need an automated re-leveling merge loop rather than manual re-basing turns (`/root/workspace/external/reference-docs/youtube/aidotengineer/2026-11-10-TlOAhw9t5DA.md:45`).
- Apollo advances an entity to the latest state that passes all constraints and issues actions only while constraints hold (`/root/workspace/external/reference-docs/palantir/docs/apollo/core/plans-and-constraints.md:49,115-119`).

## Requirements

- R1 [draft]: Deterministic merge-relevel interface. When invoked as `ap gate merge < request.json`, `ap gate` validates one JSON object holding required `repository` (`owner/name`), positive integer `pull_request`, and 40-hex accepted `head`, and optional `max_rounds` (1 to 10, default 3), `check_minutes` (1 to 1440, default 90), `autoreview` (`false` or login string), `autoreview_minutes` (1 to 1440, default 40), `store`, `clone`, `remote`, and `scratch_dir`. Any unknown or malformed member or extra CLI argument is refused with `invalid_input` or `usage` (exit 2) before any subprocess or filesystem effect.
- R2 [draft]: Bounded re-level, carry-forward, check wait, and merge rounds. For up to `max_rounds` rounds, `ap gate merge` reads the pull request via `gh pr view`, stops immediately if the pull request is already merged (`already_merged`, exit 10), closed (`closed`, exit 10), or at an unexpected head (`head_differs` on round 1 or `head_moved`, exit 10), and checks in an owned mode-0700 scratch clone (removed on exit) whether `origin/<baseRefName>` is an ancestor of the current head. When `main` has moved ahead, it merges `origin/<baseRefName>` into the current head without resolving conflicts, pushes the new head to `refs/heads/<headRefName>`, and carries the accepted review forward via `ap review start` (`specs/ap/review.md` R1 to R4); it then waits for the required checks on the current head using `ap gate` and calls `gh pr merge <number> --repo <repository> --merge --admin --match-head-commit <head>`, answering with `end: "merged"` (exit 0) and one JSON object listing each round.
- R3 [draft]: Conflict, check-failure, and round-bound stops. If `git merge` fails with a conflict, `ap gate merge` collects conflicted paths via `git diff --name-only --diff-filter=U --ignore-submodules=all`, aborts the merge without resolving it, and stops with `end: "conflict"` (exit 11) and `conflicts`. If the required-check wait ends other than `passed`, `ap gate merge` stops with that gate end (e.g. `check_failed`, `check_not_started`, `check_timeout`, exit 11) without calling `gh pr merge`. If `gh pr merge` fails, `ap gate merge` re-fetches `origin/<baseRefName>`: when `main` moved ahead of the current head, the round records `outcome: "main_moved"` and continues up to `max_rounds` (stopping with `end: "max_rounds_exceeded"`, exit 11, when `max_rounds` is exhausted); otherwise it stops with `end: "merge_failed"` (exit 12).

## Interface

- CLI: `ap gate [merge] < request.json`
- Implementation: `crates/ap/src/gate.rs`
- Tests: `crates/ap/tests/gate.rs`
