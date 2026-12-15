---
id: v36-carried-review-fields
versions: [35, 36]
construct: action type
---
## Situation

When a pull request's head changes only by merging `main`, and the patch of the pull request is byte-for-byte unchanged, the accepting review of the earlier head is carried to the new head. An action, given the earlier review, the unit and the new head, creates a closed, accepting review for the new head and copies from the earlier review: model, effort, prompt and its digest, repository, unit, report and its digest. It also records which review it was carried from. A carry can follow a carry, so a chain of carried reviews grows with each merge of `main`.

To request a merge, a command finds the head's closed, accepting review by the pull request's number; the merge request action then checks, among its criteria, that the review accepts and that the reviewer's model family and the author's are both recorded and differ, reading the review's family and author family. A carried review has none of these three, nor the reviewer's runtime or the author's run, so the command cannot find it, or the action refuses it, and the pull request waits for a fresh review of a patch that was already judged. Readers that start from a review, or from the run whose work it judged, should find on a carried review what they find on the review it carries.

A review never changes after it is closed. Some older reviews lack one or more of these five fields; for those the command can fall back to a fresh review round.

## Constraints

- A rule can set a property to a parameter's value or to a property read through a reference parameter; when that property is absent, the engine refuses the whole apply as `rule_value_unavailable`.
- A value the calling command passes as a parameter is its claim: the store does not compare it with the earlier review.
- A criterion reads properties through a reference parameter one level deep; it cannot follow a chain of carried reviews of unknown length.
- The cross-family rule must hold for carried reviews as for any other.

## Question

How should the schema change so that a carried review can be merged while the cross-family rule still holds? Name what changes and what stays as it was. Say which designs you rejected and why, citing the corpus as path:a-b.
