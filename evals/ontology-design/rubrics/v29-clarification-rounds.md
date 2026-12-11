---
id: v29-clarification-rounds
brief: briefs/v29-clarification-rounds.md
---
## Correct decision

Hold the rounds as one optional property of the intent whose type is an array of structs (index, round, focus), and the start mode as an optional property of a closed value type (requirements first, design first). Add a clarify action that appends a round and may be repeated without changing the intent's status, and one metadata amend action that updates directory, start mode, notes, design and rounds together without resetting confirmation; the existing amend of outcome and criteria still resets it. Why: a round has no identity, no links and no life of its own and is always read with its intent, so a struct groups its fields as one concept; actions bundle the changes of one business step.

## Scored points

- 3: an array-of-structs property for the rounds on the intent.
- 2: a clarify action that records rounds without resetting the status.
- 2: one metadata amend action for the listed fields that keeps confirmation, while outcome or criteria changes still reset it.
- 1: the start mode as a closed value type, not free text.
- 1: explains why a separate round object type is not needed here (no identity, links or own lifecycle).
- 1: cites the corpus for structs and for bundled actions.

## Failing choices

- A new intent object, or a version property, for each round. Anti-pattern: The Time Machine, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:435-497.
- Numbered flat properties on the intent (round one focus, round two focus, and so on), mostly empty. Anti-pattern: The God Object, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:196-263.
- One setter action per metadata field. Anti-pattern: Action Sprawl, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:360-432.

## Citations

- palantir/docs/foundry/ontology/ontology-structural-guidance.md:78-91, structs for multi-field and multi-valued values.
- palantir/docs/foundry/ontology/ontology-structural-guidance.md:129-135, define the struct; fields used together.
- palantir/docs/foundry/ontology/ontology-anti-patterns.md:425-431, bundle related changes; optional parameters.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 1 keeps the round inside its intent, the entity it describes. Drill: "what was asked before this intent was confirmed?" is answered by one read of the intent.
