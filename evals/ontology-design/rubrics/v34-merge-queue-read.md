---
id: v34-merge-queue-read
brief: briefs/v34-merge-queue-read.md
---
## Correct decision

A named view over the attempts, filtered to the statuses queued and started and ordered by the time queued, ascending, named for what it shows (the merge queue). A native SQL function beside it gives the richer read (waits, per-branch order) and the write-set overlap. The order is derived from the queued time at every read, never stored. Grants: the dispatching role, the watcher, the measure role and the train read the queue; the Lead reads everything. Why: the queue is a search over objects whose status already holds the fact; a stored position would be a manually kept value that every action must update.

## Scored points

- 3: a view filtered by status and ordered by queued time.
- 2: no stored position or second queue type; order derived at read.
- 2: a function for richer reads beside the view.
- 1: a name that says what it holds.
- 1: grants to the roles that read it, and no more.
- 1: cites the corpus for deriving instead of maintaining values.

## Failing choices

- A queue position stored on each attempt and renumbered by every action. Anti-pattern: The Golden Hammer, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:266-357.
- Separate types for queued, started and closed attempts, an attempt copied from one to the next. Anti-pattern: The Time Machine, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:435-497.

## Citations

- palantir/docs/foundry/ontology/ontology-structural-guidance.md:35-40, values maintained by hand go stale.
- palantir/docs/foundry/ontology/ontology-structural-guidance.md:62-69, derived values at low scale.
- palantir/docs/foundry/ontology/ontology-anti-patterns.md:317-347, examples of the wrong tool for a derived value.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 2: the status is the one fact; the queue is a read of it. Drill: "what lands next?" answered by one read.
