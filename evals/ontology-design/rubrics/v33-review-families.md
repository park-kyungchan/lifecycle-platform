---
id: v33-review-families
brief: briefs/v33-review-families.md
---
## Correct decision

Add a closed value type of model families (anthropic, google, openai) and two optional properties on the review: the reviewer's family and the author's family, plus the reviewer's runtime as a short text. The command that starts the review writes them by one mapping (opus, sonnet, haiku, fable and every claude name to anthropic; every gemini name to google; every gpt name to openai); any other value leaves the family absent, never guessed. The counting function keys pairs as author to reviewer, counts unknown separately, and excludes carried, running and abandoned reviews and reviews from before the change. Why: the family is fixed when the review starts and is known to its writer, so it is stored once with a closed set of values and a name that says whose family it is.

## Scored points

- 3: a closed value type and two qualified properties (reviewer's, author's).
- 2: written once by the command with a stated mapping; unknown left absent.
- 2: the function excludes carried and unjudged reviews and reports unknown.
- 1: reviews before the change are not covered, not guessed.
- 1: runtime recorded beside the family.
- 1: cites the corpus for naming and for storing a fixed value once.

## Failing choices

- Match model name patterns in the function at every read. Anti-pattern: The Golden Hammer, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:266-357.
- One unqualified family property, or free text, that does not say whose family it is. Anti-pattern: The Misnomer, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:500-575.
- One review type per vendor. Anti-pattern: Department Silos, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:136-193.

## Citations

- palantir/docs/foundry/ontology/ontology-structural-guidance.md:264-272, naming rules; qualify ambiguous terms.
- palantir/docs/foundry/ontology/ontology-structural-guidance.md:26-33, pre-computed values from stable inputs.
- palantir/docs/foundry/ontology/ontology-anti-patterns.md:541-574, specific names, valid values described.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 1 and naming as a critical invariant. Drill: "how many reviews last week were same-family?" with an unknown count beside it.
