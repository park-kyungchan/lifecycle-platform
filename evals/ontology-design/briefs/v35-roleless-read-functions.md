---
id: v35-roleless-read-functions
versions: [34, 35]
construct: grant
---
## Situation

Every read function of the `work` domain (the brief of open work, cost, flow, the merge queue, the trace of a unit, and about fifteen more) is granted only to named roles. A caller that does not set its role in the environment is refused `not_granted`, even for the brief an agent reads first. Agents lose turns finding which role to claim, and some claim `lead` only to read.

The store's first grant has the principal `agent`, no role and no scope; it grants no action and already grants read on every object type of `work`. A grant without a role applies to every call, whatever role the caller claims. A native SQL function reads views only, and each view read is checked against the grants that apply to the call. The host has a second domain with personal data; its grants are role-checked and must stay so.

## Constraints

- Actions must stay role-checked.
- No object or property may become readable to a caller that cannot read it today.
- Stage roles run in a sandbox with no store, but are named in the grants.

## Question

How should the grants change so that a caller can call the read functions of `work` without claiming a role, without widening what can be read or done? Say exactly what changes, what does not, what stage roles inherit, and which designs you rejected and why, citing the corpus as path:a-b.
