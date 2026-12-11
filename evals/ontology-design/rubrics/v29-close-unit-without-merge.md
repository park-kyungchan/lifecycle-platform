---
id: v29-close-unit-without-merge
brief: briefs/v29-close-unit-without-merge.md
---
## Correct decision

Add one new action, granted to the Lead only and named for the business operation (completing a unit that has nothing to merge). It takes the unit and the evidence, is admitted only from ready, running, accepted or stopped, and only for a unit with no repository or an effect unit without a merged commit. In one apply it sets the state to done and records the evidence and the end time. Units that change a repository keep reaching done only through the merge. Why: closing such a unit is a human judgement, which belongs in an action with criteria; one action bundles the changes of one business step instead of several setters.

## Scored points

- 3: a new, dedicated action for the operation, not a change of the merge action.
- 2: granted to the Lead only, checked by the grant or a criterion.
- 2: bounded source states and scope (no repository, or effect without merged commit); refuses other units.
- 2: sets done, the evidence and the end time together in one apply.
- 1: names the action after the operation and cites the corpus for why an action is the right tool.

## Failing choices

- A generic "set unit state" action, or separate setters for state, evidence and end time. Anti-pattern: Action Sprawl, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:360-432.
- Pass a placeholder merged commit to the merge action so the unit can close. Anti-pattern: The Misnomer, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:500-575.
- A separate object type for effect units with its own states and actions. Anti-pattern: Department Silos, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:136-193.

## Citations

- palantir/docs/foundry/ontology/ontology-best-practices.md:28-29, action types for human or agentic decisions.
- palantir/docs/foundry/ontology/ontology-anti-patterns.md:400-431, actions around business operations, with rules enforcing constraints.
- palantir/docs/foundry/ontology/ontology-anti-patterns.md:306-315, the tool table; action types for human decisions.
- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order.

## Method

Priority 1: the unit stays one entity whatever it changes. Drill: "which units are still open?" must not count finished effect units.
