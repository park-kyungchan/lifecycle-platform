---
id: v34-merge-attempts
brief: briefs/v34-merge-attempts.md
---
## Correct decision

Two new object types. One per protected branch, keyed by a native key of repository and branch, holding the tip, the active attempt (an optional reference) and when it was declared; it implements the interface that lets holds and findings name it, so a hold on it stops the train there. One per attempt, keyed by the action that creates it, holding the branch, repository, pull request number, head, review, head branch, optional unit and intent, requester, status (queued, started, closed), an outcome from a closed list starting pending, the candidate and base, the merged commit, and the queue, check, landing and install seconds. Links join the attempt to its branch, review, unit and install, and the branch to its active attempt. One active attempt per branch is held by criteria on the branch's active reference, which every start writes and every close clears, so two starts at once write the same object and the later one is refused. No pull request type: the hosting service owns pull requests, so an attempt names its pull request by repository and number. Why: the branch is an entity, an attempt is an event about a pull request, and each retry is a new linked record rather than an overwrite or a copy.

## Scored points

- 3: a separate attempt type, one object per try, with status, outcome and timings.
- 2: a branch type with tip and active attempt; one active attempt held by criteria on that reference, which every start writes.
- 2: links to review, unit (optional), install; pull requests without a unit work.
- 1: the branch type implements the shared interface for holds and findings.
- 1: keys chosen deliberately (native for the branch, action id for the attempt).
- 1: cites the corpus for identity versus events and linked history.

## Failing choices

- Merge status, queue and timing properties on the unit. Anti-pattern: The God Object, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:196-263.
- A full copy of the pull request's record for each attempt. Anti-pattern: The Time Machine, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:435-497.

## Citations

- palantir/docs/foundry/ontology/ontology-best-practices.md:99-102, separate identity from observation.
- palantir/docs/foundry/ontology/ontology-anti-patterns.md:472-497, one object per entity, history in linked objects.
- palantir/docs/foundry/ontology/ontology-structural-guidance.md:137-152, interfaces for shared shape.
- palantir/docs/foundry/ontology/ontology-best-practices.md:223-236, compose capabilities through interfaces.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 1 separates branch, attempt and unit; priority 4 lets the branch join holds through the interface. Drill: "why did this pull request wait an hour?" traced from branch to attempt to check time.
