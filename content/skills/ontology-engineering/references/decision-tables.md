## Entity or event

| The thing | Construct | Corpus | Engine |
| --- | --- | --- | --- |
| Keeps one identity through states (unit, branch, PR) | One object type; `status` property; never copy per state | palantir/docs/foundry/ontology/ontology-anti-patterns.md:472-497 | engine/specs/ont/action.md#R7 |
| Repeating event on an identity (land try, install, check) | Own object type keyed by `$action_id`, linked to identity | palantir/docs/foundry/ontology/ontology-best-practices.md:99-102 | engine/specs/ont/action.md#R32 |
| Event needs duration and end state | `status`, phase times set by its actions with `$now`; seconds as properties | palantir/docs/foundry/ontology/ontology-structural-guidance.md:26-33 | engine/specs/ont/action.md#R52 |
| No identity/links, read only with owner (question round) | Struct array property on owner, no type | palantir/docs/foundry/ontology/ontology-structural-guidance.md:78-91 | engine/specs/ont/action.md#R65 |
| One property means two things by state | One property per meaning, named by it | palantir/docs/foundry/ontology/ontology-anti-patterns.md:208-213 | engine/specs/ont/schema-plan.md#R1 |

## Links

| The thing | Construct | Corpus | Engine |
| --- | --- | --- | --- |
| Record names a store object | Ref property + link type for every object it names | palantir/docs/foundry/ontology/ontology-structural-guidance.md:212-219 | engine/specs/ont/store-sql.md#R19 |
| Relation carries its own data (who allowed, when, used) | Object type linked from both ends | palantir/docs/foundry/ontology/ontology-structural-guidance.md:212-219 | engine/specs/ont/action.md#R108 |
| Targets span several types | Interface implemented by types; ref to interface | palantir/docs/foundry/ontology/ontology-best-practices.md:223-236 | engine/specs/ont/schema-language.md#R33 |
| Hosting service lists it (title, labels) | No link/copy; store only the identifier a decision needs | palantir/docs/foundry/ontology/ontology-anti-patterns.md:53-60 | engine/specs/ont/action.md#R8 |
| Link named "related" | Name each end by role | palantir/docs/foundry/ontology/ontology-structural-guidance.md:250-255 | engine/specs/ont/schema-language.md#R27 |

## Who applies an action

| The thing | Construct | Corpus | Engine |
| --- | --- | --- | --- |
| A person or agent decides (create, withdraw, lift) | An action type of one business step, for the role that decides, gated by the `actor` criterion | palantir/docs/foundry/ontology/ontology-best-practices.md:28-29 | engine/specs/ont/action.md#R6 |
| A hook only records what happened | The hook role gets the record action alone; creating and withdrawing stay with the Lead | palantir/docs/foundry/ontology/ontology-structural-guidance.md:298-303 | engine/specs/ont/schema-language.md#R28 |
| A reaction needs no judgement | An automation, not an action by hand | palantir/docs/foundry/ontology/ontology-anti-patterns.md:306-315 | engine/specs/ont/action.md#R6 |
| Is the role a boundary? | No: a claim and a guard; the host holds the boundary | palantir/docs/foundry/ontology/ontology-structural-guidance.md:343-358 | engine/specs/ont/action.md#R119 |
| A caller with no role must read | One grant without `role`; no copy per role | palantir/docs/foundry/ontology/ontology-best-practices.md:157-162 | engine/specs/ont/schema-language.md#R29 |

## Criteria that hold an invariant

| The thing | Construct | Corpus | Engine |
| --- | --- | --- | --- |
| At most one active attempt per branch | Shared object: the branch names the active attempt; start refuses when set and sets it, close clears it | palantir/docs/foundry/action-types/consistency-guarantees.md:130-148 | engine/specs/ont/action.md#R71 |
| Use once | One action: `status` criterion, `none` of `linked` uses, rule marks used | palantir/docs/foundry/action-types/submission-criteria.md:15-17 | engine/specs/ont/action.md#R6 |
| Supersede what others depend on | Refuse while a live dependent links to it | palantir/docs/foundry/ontology/ontology-anti-patterns.md:400-431 | engine/specs/ont/action.md#R29 |
| Order in time (word after hold) | Compare full UTC texts with `le` and `$now` | palantir/docs/foundry/action-types/submission-criteria.md:15-17 | engine/specs/ont/action.md#R57 |
| Store cannot verify (e.g. verified flag) | Call it a claim; no criterion makes it true | palantir/docs/foundry/ontology/ontology-design-validation.md:102-118 | engine/specs/ont/action.md#R13 |

## Stored, derived or read

| The thing | Construct | Corpus | Engine |
| --- | --- | --- | --- |
| Stable inputs, read often | A property set by the action that sets the inputs | palantir/docs/foundry/ontology/ontology-structural-guidance.md:26-33 | engine/specs/ont/action.md#R45 |
| Live state across objects | A SQL function | palantir/docs/foundry/ontology/ontology-anti-patterns.md:349-356 | engine/specs/ont/fn.md#R23 |
| A count kept by hand | None; derive it | palantir/docs/foundry/ontology/ontology-structural-guidance.md:35-40 | engine/specs/ont/fn.md#R29 |
