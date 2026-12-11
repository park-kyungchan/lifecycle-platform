---
id: v33-owner-allowance
versions: [32, 33]
construct: object type
---
## Situation

Some acts on the host are high-risk or cannot be undone: lifting a hold, a host install done by a Lead by hand, key custody, deleting files, removing a secret, and merging past the repository's protections. The owner wants each such act done only on the owner's own word, and wants to see afterwards which message allowed which act.

The store has no human principal. The owner's messages reach it as `request` objects recorded by a hook, with the words read from the session record: `words_verified`, `record` (where the line is), `said_at`, a kind (order, decision, answer or preference) and whether the request is current or superseded. Lifting a hold and installing a file are actions of the store; the other four acts happen outside the store and leave no object.

The owner's rules: one message allows one act; an allowance can be withdrawn while it is unused; an allowance that was used cannot be used again; an allowance for a hold is only valid if the words came after the hold was set.

## Constraints

- A criterion can compare a reference read through one parameter with another reference parameter, and a boolean property with a literal.
- One action can modify two objects named by two required reference parameters. A modify rule on an optional reference parameter that is absent refuses the whole apply.
- The action log records successful applies only; it records nothing for an act done outside the store.
- `words_verified`, `record` and the caller's role are claims of the caller; the store cannot re-read the session record.

## Question

What does the schema add so that each such act is allowed by exactly one verified message of the owner? Name the types, properties, links and the actions that create, use and withdraw the allowance. Say what the store can and cannot guarantee, and which designs you rejected, citing the corpus as path:a-b.
