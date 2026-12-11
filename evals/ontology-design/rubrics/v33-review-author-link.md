---
id: v33-review-author-link
brief: briefs/v33-review-author-link.md
---
## Correct decision

Add an optional reference property on the review that names the run which wrote the judged work, with a direct link type over it, named from each side: from the review, its author run; from the run, the reviews of its work. The command that starts a review of a unit sets it; it stays absent when the author is unknown, and older reviews stay without it. No join object type: the relation carries no data of its own. Where the author's run may be missing, a copied author family on the review is a documented denormalization, not a replacement for the link. Why: a meaningful relation with no metadata is a direct link, named for the relationship, so readers stop guessing by unit and time.

## Scored points

- 3: a reference property with a direct link type from review to the author's run.
- 2: link names that read naturally from both sides.
- 2: optional; absent when unknown; set by the command that knows it.
- 1: rejects a join object type because the relation has no metadata.
- 1: names guessing by unit and time as the symptom the link removes.
- 1: cites the corpus for link design.

## Failing choices

- A generic link named "related run" or "runs". Anti-pattern: The Misnomer, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:500-575.
- A new "review pair" type holding copies of both the review's and the run's fields. Anti-pattern: The God Object, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:196-263.

## Citations

- palantir/docs/foundry/ontology/ontology-structural-guidance.md:212-219, direct link when the relation carries no metadata.
- palantir/docs/foundry/ontology/ontology-structural-guidance.md:250-255, validate meaning; name links for clarity.
- palantir/docs/foundry/ontology/ontology-design-validation.md:87-98, manual joins point to a missing link.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 1: the link is a real relation ("who wrote what this judged"). Drill: from a review to its author's model in one step.
