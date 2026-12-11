---
id: v33-run-duration
brief: briefs/v33-run-duration.md
---
## Correct decision

Add two optional properties to the run: an integer duration in whole seconds and an end state as a short bounded text kept apart from the existing state. The tool that knows them writes them: the close action takes the seconds from the run record's start to its end, and the hourly session recording takes the stage record's end state and seconds. The measuring function sums seconds by end state, falling back to state where end state is absent. Runs from before the change carry no duration, and a window starting before the install is reported as not covered, never counted as zero. Why: the duration is fixed once the run ends, so it is computed once at write time from stable inputs; a function cannot derive it here, and should not when it can be stored once.

## Scored points

- 3: an integer duration property written when the run closes.
- 2: an end state property separate from state, so neither changes meaning.
- 2: names the writers (close, session recording) and that they hold the inputs.
- 1: older runs reported as not covered, not as zero.
- 1: the function reads the stored values over a window.
- 1: cites the corpus for pre-computing values with stable inputs.

## Failing choices

- Derive the duration from the UTC texts in the function at every read. Anti-pattern: The Golden Hammer, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:266-357.
- Keep measuring with the task script over its own run files. Anti-pattern: System Silos, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:30-76.
- Overwrite state with the stage's end state, so state means different things by run kind. Anti-pattern: The God Object, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:196-263.

## Citations

- palantir/docs/foundry/ontology/ontology-structural-guidance.md:26-33, pre-computed versus dynamically derived values.
- palantir/docs/foundry/ontology/ontology-anti-patterns.md:349-356, ask whether a value can be pre-computed before writing a function.
- palantir/docs/foundry/ontology/ontology-design-validation.md:87-98, manual joins and exports as a drill symptom.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 2 (one canonical value) over a second measure outside the store. Drill: "how many minutes did timeouts cost this week?" answered by one call.
