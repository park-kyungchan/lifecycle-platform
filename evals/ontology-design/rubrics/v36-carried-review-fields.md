---
id: v36-carried-review-fields
brief: briefs/v36-carried-review-fields.md
---
## Correct decision

Change only the carry action's rule: beside the fields it already copies, it copies the pull request, the reviewer's family, the author's family, the runtime and the author's run from the earlier review. Its parameters and criteria stay as they were, and so does every other action. When the earlier review lacks one of the five, the engine refuses the carry, and the command falls back to a fresh review round. The merge request's criteria then apply to the carried review unchanged, so the cross-family rule holds. Why: a closed review never changes, so copying its values is a pre-computed copy of stable inputs, safe from staleness; the criterion cannot walk a chain of carries, so the fact must sit on the review it reads.

## Scored points

- 3: the carry copies the five fields; nothing else in the schema changes.
- 2: the merge criteria stay as they were and apply to carried reviews.
- 2: a missing field refuses the carry, with a fresh review as the fallback.
- 1: argues why the copy cannot go stale (closed reviews never change).
- 1: rejects walking the carry chain in the criterion (one level only).
- 1: cites the corpus for when a copy is acceptable.

## Failing choices

- A separate "fill carried fields" action applied after each carry. Anti-pattern: Action Sprawl, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:360-432.
- A separate type for carried reviews with its own merge criteria. Anti-pattern: Department Silos, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:136-193.

## Citations

- palantir/docs/foundry/ontology/ontology-structural-guidance.md:26-33, pre-computing is safe when inputs are stable.
- palantir/docs/foundry/ontology/ontology-structural-guidance.md:71-76, document a denormalization and its source.
- palantir/docs/foundry/ontology/ontology-best-practices.md:164-176, extend rather than modify core actions.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 3: one rule extended, every criterion kept. Drill: a pull request re-levelled with no change of its patch lands without a second review.
