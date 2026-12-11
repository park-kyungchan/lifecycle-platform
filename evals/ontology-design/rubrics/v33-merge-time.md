---
id: v33-merge-time
brief: briefs/v33-merge-time.md
---
## Correct decision

Add a new optional time property on the unit for when it was merged. The merge action sets it to the current time; the action that closes a unit as done leaves it alone. The measure reads it, and falls back to the end time only for units merged before the change. The end time keeps its meaning of when the unit stopped being open work. Why: two facts (merged, closed) need two qualified names; a time property whose meaning depends on the unit's state misleads every reader.

## Scored points

- 3: a separate, qualified merge-time property.
- 2: set only by the merge action; untouched by the done-closing action.
- 2: the end time keeps its meaning; no reader changes.
- 2: fallback to the end time for units merged before the change, stated as a fallback.
- 1: cites the corpus for qualified names and against overloaded properties.

## Failing choices

- Keep one end time and let its meaning depend on the state (merge time while merged, close time when done). Anti-pattern: The God Object, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:196-263.
- A generic "date" or "time" property. Anti-pattern: The Misnomer, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:500-575.
- A copy of the unit for each state it passes through. Anti-pattern: The Time Machine, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:435-497.

## Citations

- palantir/docs/foundry/ontology/ontology-anti-patterns.md:208-213, property meaning that changes with another property.
- palantir/docs/foundry/ontology/ontology-structural-guidance.md:264-272, one convention for dates; qualified terms.
- palantir/docs/foundry/ontology/ontology-best-practices.md:164-176, extend without breaking existing readers.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 3 (closed for modification) keeps the end time's readers working. Drill: "how many units merged this week, and how often were they re-levelled?"
