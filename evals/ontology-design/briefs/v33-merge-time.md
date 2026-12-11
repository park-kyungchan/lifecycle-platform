---
id: v33-merge-time
versions: [32, 33]
construct: property
---
## Situation

A finding asks how often pull requests are re-levelled with `main` before they merge. The store's measure counts, for the units merged in a window, the reviews carried to a new head. It needs to know when each unit was merged.

A `unit` has `ended_at`. The merge action sets it when the unit is merged. Later, a merged unit is closed as `done` by another action, which sets `ended_at` again to the time it was closed. Five units are already done and have lost their merge time this way. Units that never merge (effects) are also closed by that action.

## Constraints

- Units written before the change cannot be rewritten, and their merge time is known only as `ended_at` where they are still merged.
- Other readers use `ended_at` as "when the unit stopped being open work".

## Question

How should the schema keep the time a unit was merged? Name the change, who writes it, what reads it and how older units are read. Say which designs you rejected and why, citing the corpus as path:a-b.
