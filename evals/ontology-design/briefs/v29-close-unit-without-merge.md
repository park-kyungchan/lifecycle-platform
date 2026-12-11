---
id: v29-close-unit-without-merge
versions: [28, 29]
construct: action type
---
## Situation

A `unit` is the store's record of one piece of planned work. Its states are draft, ready, running, accepted, stopped, merged, done and dropped. A unit that changes a repository reaches `merged` through the merge action, which records the merged commit, and is `done` after its use is shown.

Some units change no repository: an effect on the host (an install, a host declared in the store) or a unit whose work ended without any commit to merge. Today every path from ready, running, accepted or stopped toward `done` passes through the merge action, which needs a merged commit. These units therefore stay open forever and inflate every count of open work that agents read.

Whether such a unit's work is complete is a judgement: the Lead reads the evidence (a read-back of the host, an install record, a report) and decides. No other role should be able to close a unit this way.

## Constraints

- An action is applied only when every one of its submission criteria holds; the action log records who applied it, with what parameters and when.
- A unit already has the properties `state`, `ended_at` and an optional merged commit.
- Units that do change a repository must keep reaching `done` only after a real merge.

## Question

How should the schema let such a unit be closed? Name the construct, its parameters, who may apply it, from which states, what it records, and what it must refuse. Say which other designs you rejected and why, citing the corpus as path:a-b.
