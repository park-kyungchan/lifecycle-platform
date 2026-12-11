---
id: v29-clarification-rounds
versions: [28, 29]
construct: property
---
## Situation

An `intent` is the store's record of an outcome the user wants. It moves from draft to confirmed when the user confirms it. Before that, the Lead asks the user clarifying questions in rounds. Each round has an index, a round number and a focus (for example scope, acceptance or risk); the user's answers are already recorded as separate `request` objects. A design-first intent may need several rounds and up to 25 questions.

The rounds are read only together with their intent. Nobody searches rounds across intents, and nothing else refers to one round.

Today the intent has one free-text notes property, and its only amend action sends a confirmed intent back to draft whenever any property changes. Recording a round, or fixing the intent's directory, design path, notes or how its work starts (requirements first or design first), therefore throws its confirmation away.

## Constraints

- The schema language supports scalar properties, value types (closed lists of values), arrays and structs.
- An intent's confirmation must still be reset when its outcome or its criteria change.
- Agents read an intent with one call and should find its clarification history there.

## Question

How should the schema hold the rounds and the start mode, and how should an intent's metadata be updated without losing its confirmation? Name the properties and their types, and the actions. Say which other designs you rejected and why, citing the corpus as path:a-b.
