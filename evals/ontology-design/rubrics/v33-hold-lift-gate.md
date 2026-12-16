---
id: v33-hold-lift-gate
brief: briefs/v33-hold-lift-gate.md
---
## Correct decision

The lift action gains a required allowance parameter. Its criteria hold that the allowance is granted, of the hold-lift class and names this hold; its rules, in the same apply, lift the hold, set on the hold the allowance used and the lift time, and mark the allowance used with its time, so its status holds use-once for lifts. The install action gains an optional allowance parameter and one criterion of two branches: a caller under the deliver role passes without it (a constraint the machine holds: merged commit, accepting review); any other role needs a granted host-install allowance that names this installed file and that no install links yet. The install it creates records the allowance, and that link consumes it: no modify rule on the optional parameter, since one would refuse every install of the delivery tool. A second install action kept for hand installs is not the decision: it repeats the install's effect under another name, and the role test already tells the two callers apart. Why: the human decision and its consumption are one business operation, so the check and the effect belong to the act's own action; a separate approve step would always run in sequence, and the delivery tool's calls stay as they are.

## Scored points

- 3: required allowance on the lift, checked for status, class and hold, consumed in the same apply.
- 3: one install action with an optional allowance; the deliver role exempt by a criterion on the caller's role, every other role needing a granted allowance for this file.
- 2: use-once on install held by testing that no install links the allowance yet, not by a modify rule on an absent optional reference.
- 1: lift records which allowance and when on the hold.
- 1: cites the corpus for bundling the act and its checks in one action.

## Failing choices

- A separate "consume allowance" or "approve" action applied before or after the unchanged act. Anti-pattern: Action Sprawl, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:360-432.
- An automation that lifts a hold as soon as an allowance for it appears. Anti-pattern: The Golden Hammer, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:266-357.

## Citations

- palantir/docs/foundry/ontology/ontology-anti-patterns.md:400-431, actions bundle changes; rules enforce constraints.
- palantir/docs/foundry/ontology/ontology-anti-patterns.md:306-315, actions for human decisions, automations for reactions.
- palantir/docs/foundry/ontology/ontology-best-practices.md:164-176, extend core actions without breaking their consumers.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 3 (open for extension): the delivery tool's installs keep working unchanged. Drills: "which allowance lifted this hold?" read from the hold; "which install used this allowance?" read from its link.
