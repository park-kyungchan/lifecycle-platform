---
id: v33-owner-allowance
brief: briefs/v33-owner-allowance.md
---
## Correct decision

Add one new object type, keyed by the creating action, for the owner's allowance of one act. It holds an act class (a closed value type of the six acts), the target in exactly one form (a hold, an installed file, or a target in words for off-store acts), a status of granted, used or revoked, and the grant, use and revoke times. It links to its request and to the hold or installed file it names. A Lead-only grant action creates it after criteria: the request exists, is current, of kind order, decision or answer, has verified words and a record; no other live allowance rests on the request; the act is named exactly once; for a hold, the hold is active and the words came after it was set. The act's own action consumes it (next brief); a use action records an off-store act under it and marks it used; a revoke action ends an unused one. Superseding a request that grounds a live allowance is refused. The answer states the limit: the store checks the allowance, not an act done outside the store, and the request's verification is a caller claim.

## Scored points

- 3: one new type with class, single target and a granted/used/revoked lifecycle.
- 2: links to the request and the target; one message grounds at most one live allowance.
- 2: create, use and revoke as separate business actions with criteria; Lead only.
- 1: supersede of a grounding request refused, so one message cannot mint two.
- 1: states the trust boundary (off-store acts, caller claims) honestly.
- 1: argues from the corpus that the allowance is its own entity with its own metadata.

## Failing choices

- Put the act, target and status on the request itself. Anti-pattern: The God Object, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:196-263.
- One allowance type per act class (hold approval, install approval, and so on). Anti-pattern: Department Silos, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:136-193.
- A separate approve action applied before each unchanged act, setting a flag on the hold or install. Anti-pattern: Action Sprawl, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:360-432.

## Citations

- palantir/docs/foundry/ontology/ontology-best-practices.md:99-102, separate identity from observation.
- palantir/docs/foundry/ontology/ontology-structural-guidance.md:212-219, a relationship with its own metadata is an object.
- palantir/docs/foundry/ontology/ontology-anti-patterns.md:168-192, one shared type, properties for the variant.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 1: the allowance is a real thing in the owner's world. Drill: "which message allowed this hold lift?" is one link away.
