---
id: v34-train-grants
versions: [33, 34]
construct: grant
---
## Situation

A merge train is being added to the store. Its process runs as root from a timer of the host. It must start the oldest queued attempt, record the permit right before landing, close or refuse attempts, record a branch tip that moved outside the train, mark the landed unit merged, open a finding when something fails, and read the queue and the merge flow.

The existing roles are `lead` (every action and function), `dispatch` (starts units and runs, and will request and withdraw merges), `deliver` (installs merged commits, and will mark a landed merge installed), `watch` and `measure` (read and record measures), and the stage roles, which run in a sandbox without a store. A role is a claim checked against a file that admits user ids per role; it guards against mistakes, not against a hostile root process. Criteria of an action can test the caller's role.

## Constraints

- Every role's grant lists its actions and functions by name; read access to object types is granted per role.
- A requester must not be able to land its own request without the train.
- The roles table is mirrored in a test of the command's code.

## Question

How should the grants change for the train's work? Name which role holds each new action and function, what each existing role gains, and how the actions check who calls them. Say which designs you rejected and why, citing the corpus as path:a-b.
