---
id: v33-review-author-link
versions: [32, 33]
construct: link type
---
## Situation

To judge whether a review was independent, a reader must go from a `review` to the `run` that wrote the work the review judged, and from a run to the reviews of its work.

Runs are objects (role, model, unit, times); reviews are objects (kind, head, verdict, model). Both already name their unit. A unit has many runs (an implementer, then fixers) and many reviews over several heads, so matching a review to its author's run by unit and time is guesswork, and each reader does it differently.

The command that starts a review of a unit knows the author's run exactly. A review of a pull request without a unit has no author run in the store. The relation between a review and its author's run has no data of its own: no date, role or status beyond which run it was.

## Constraints

- The schema language has reference properties, link types defined over a reference property, and object types.
- Reviews written before the change cannot be rewritten.

## Question

How should the schema connect a review to the run that wrote the work it judged? Name the construct, its direction, its names from each side, and what happens when the author is unknown. Say which designs you rejected and why, citing the corpus as path:a-b.
