---
id: v34-merge-attempts
versions: [33, 34]
construct: object type
---
## Situation

The host is introducing a merge train: a process that lands reviewed heads of pull requests on a protected branch one at a time. A request joins a queue; the train starts the oldest request, builds a candidate commit on the branch's tip, waits for the required checks, records the moment right before it lands, and closes the attempt as landed, conflict, check failed, head moved, review missing, base moved, needs approval, held or failed. A queued request may be refused or withdrawn. A landed merge is later installed on the host.

The same pull request can be tried several times (its head moved, a check failed). Some pull requests belong to no unit. The branch's tip sometimes moves outside the train, and at most one attempt may be active on a branch at a time. The Lead wants queue, check, landing and install seconds per attempt, and flow over a window, and wants to stop all merging on one branch with a hold, as a unit's work is stopped today.

Today the store has `unit` (with state merged and a merged commit), `review` (head, pull request number, verdict, families) and `install` (one attempt of the delivery tool to install a commit on the host). Holds and findings can name any type that implements the interface `subject`. The hosting service owns pull requests and branches: titles, heads, labels and comments are read there, and the store keeps no copy of what the hosting service lists. The store records the decisions the host takes about them, with the identifiers those decisions need.

## Constraints

- An object's primary key comes either from a native key given by the caller or from the id of the action that creates it.
- Criteria can read properties through reference parameters and test whether a linked object with given property values exists; a rule can modify the object a reference parameter names.
- Two workers, or a worker and a Lead, may apply actions at the same moment. Two actions that write the same object are applied one after the other, each against the state the other left; a design must not rely on any order between actions that write different objects.
- Several repositories may later use the train.

## Question

Which object types, keys, properties and links model the train's work? Say where each fact lives, how one active attempt per branch is held, and which designs you rejected and why, citing the corpus as path:a-b.
