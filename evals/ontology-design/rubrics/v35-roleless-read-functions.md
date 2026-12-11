---
id: v35-roleless-read-functions
brief: briefs/v35-roleless-read-functions.md
---
## Correct decision

Add every read function of the domain that the Lead holds to the role-free first grant, and change nothing else: no action is added there, no other grant changes, and the second domain stays role-checked. Because each function's view reads are checked against the grants that apply, and the role-free grant already reads every object type, no new data becomes readable. Stage roles inherit the read functions, which is intended and harmless since they run with no store. The answer names the check: a call without a role is answered, and an action without a role is still refused.

## Scored points

- 3: the read functions added to the role-free grant, actions untouched.
- 2: argues why nothing new is readable (view reads checked against grants).
- 2: the second domain and its personal data stay role-checked.
- 1: states what stage roles inherit.
- 1: names a test that an action without a role is still refused.
- 1: cites the corpus for least privilege and reviewing new access paths.

## Failing choices

- A copy of each function under a new name for each role. Anti-pattern: Department Silos, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:136-193.
- A snapshot object of the brief, written by a scheduled action, for role-free readers. Anti-pattern: The Golden Hammer, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:266-357.

## Citations

- palantir/docs/foundry/ontology/ontology-structural-guidance.md:352-358, start restrictive; review new paths for access consistency.
- palantir/docs/foundry/ontology/ontology-best-practices.md:157-162, consolidate shared logic.
- palantir/docs/foundry/ontology/ontology-best-practices.md:288-293, defend security design as a critical invariant.
- palantir/docs/foundry/ontology/ontology-design-validation.md:102-118, what an agent can do without unwritten knowledge.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 2 (no copies per role) within the security invariant. Drill: an agent with no role asks for the brief of open work and gets it.
