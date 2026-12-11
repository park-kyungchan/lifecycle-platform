---
id: v33-review-families
versions: [32, 33]
construct: property
---
## Situation

The Lead wants to know how many reviews were judged by a model of the same family as the model that wrote the work. A review by the author's own family is weak evidence, and the measure decides how reviews are routed.

A `review` object holds `model` as free text. The values in the store are opus, sonnet, haiku, fable, claude-opus, several gemini-4 names, one gpt name and one value that names no model at all. There are three vendors. New model names appear every few weeks.

Three commands start reviews, and each knows the model and the command-line tool it ran. For a review of a unit, the command also knows which run wrote the judged work and which model that run used; a review of a pull request without a unit has no known author. Some reviews are not judged at all: an accept carried to a new head when the patch did not change.

## Constraints

- A native SQL function can count by property values but cannot call code; a text pattern match in SQL is possible but runs at every read.
- Reviews written before the change cannot be rewritten.
- The count must say how many reviews could not be classified, never guess.

## Question

What does the schema record on a review so that a function can count same-family reviews, and how are unknown model names handled? Name the properties, their types, their writers, and what the counting function excludes. Say which designs you rejected and why, citing the corpus as path:a-b.
