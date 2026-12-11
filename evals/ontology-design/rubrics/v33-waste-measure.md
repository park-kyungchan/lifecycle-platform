---
id: v33-waste-measure
brief: briefs/v33-waste-measure.md
---
## Correct decision

One native SQL function over the objects, with parameters since, until and an optional intent. It returns run minutes by end state, reviews by author-to-reviewer family pair, and checks by host and reason. With an intent it counts the runs and reviews of that intent directly or through their unit, and no checks; without one, the whole host. It counts only reviews closed with a verdict and not carried, and objects older than the change are not covered. It is granted to lead and to measure. Why: the measures depend on live objects across several types, which is the job of a function; each fact is stored once and the measure is derived, not recorded by hand.

## Scored points

- 3: one function over the stored objects with a window and an optional intent.
- 2: the intent filter joins through the unit; checks excluded from an intent.
- 2: excludes carried and abandoned reviews; reports not covered before the change.
- 1: grants to lead and measure only.
- 1: rejects recording measures as objects through an action.
- 1: cites the corpus for when a function is the right tool.

## Failing choices

- Bring back a KPI type and record each measure through an action. Anti-pattern: The Golden Hammer, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:266-357.
- Keep the task script over its own files as the measure. Anti-pattern: System Silos, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:30-76.

## Citations

- palantir/docs/foundry/ontology/ontology-anti-patterns.md:306-315, functions for computations across objects that depend on live state.
- palantir/docs/foundry/ontology/ontology-structural-guidance.md:17-24, store each fact once; derive the rest.
- palantir/docs/foundry/ontology/ontology-structural-guidance.md:35-40, counts maintained by hand go stale.
- palantir/docs/foundry/ontology/ontology-design-validation.md:45-63, questions from the operating rhythm.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 2: one canonical measure. Drill: the Lead's weekly question "where did we waste time?" answered in one call.
