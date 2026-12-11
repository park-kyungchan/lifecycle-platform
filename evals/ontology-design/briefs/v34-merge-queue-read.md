---
id: v34-merge-queue-read
versions: [33, 34]
construct: view
---
## Situation

Assume the store records each attempt to land a pull request as an object with a status (queued, started or closed), the time it was queued, its repository, pull request, head and requester.

The dispatching tool, the watcher and the Lead need one answer, many times an hour: what is waiting on the train now, and in what order will it run? The train always starts the oldest queued attempt of a branch first. Attempts are queued and closed all day; about a hundred close each week.

## Constraints

- The schema language has views (a named search of one object type with filters and an order), native SQL functions over views, and properties written by actions.
- A view and a function are granted per role.
- Agents read the schema's names to find what to call.

## Question

How should the schema give the readers the current queue in order? Name the construct, its filter and its order, what else (if anything) is added for richer reads, and who may read it. Say which designs you rejected and why, citing the corpus as path:a-b.
