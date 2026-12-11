---
id: v34-train-grants
brief: briefs/v34-train-grants.md
---
## Correct decision

A new role for the train, holding exactly its actions (start, permit landing, close, refuse, sync the tip, mark the unit merged, open a finding) and the functions it reads (queue, flow), and admitted for the train's user in the roles file. The dispatching role gains request and withdraw and the queue and overlap reads; deliver gains marking a landed merge installed; watch and measure gain the reads they use; the Lead keeps every action. The new types are readable wherever installs are. The train's actions check the caller's role in their criteria, and withdraw checks the requester, so a requester cannot land its own request. The answer states that a claimed role guards against mistakes, not against a hostile root process, and that the roles test changes with the grants.

## Scored points

- 3: a dedicated least-privilege role for the train's actions.
- 2: requesting and landing in different roles, checked by criteria.
- 2: existing roles gain only what they use; the Lead keeps all.
- 1: read access to the new types follows the existing pattern.
- 1: states the limit of claimed roles.
- 1: cites the corpus for least privilege and domain-aligned boundaries.

## Failing choices

- A second copy of the merge type that only the train may write. Anti-pattern: Department Silos, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:136-193.
- One generic "update merge" action granted to the train that writes any field. Anti-pattern: Action Sprawl, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:360-432.

## Citations

- palantir/docs/foundry/ontology/ontology-structural-guidance.md:298-303, security in domain terms, least privilege.
- palantir/docs/foundry/ontology/ontology-structural-guidance.md:343-358, start restrictive; no duplicate types for security.
- palantir/docs/foundry/ontology/ontology-best-practices.md:207-221, security boundaries for extensions.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 3 (closed for modification) keeps existing roles' grants as they were. Drill: "who may land a merge?" answered by one role.
