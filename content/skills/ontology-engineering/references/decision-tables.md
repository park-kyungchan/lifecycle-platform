## Entity or event

| The thing | Construct | Corpus | Engine |
| --- | --- | --- | --- |
| Keeps one identity through states (unit, branch, PR) | One object type; `status` property; never copy per state | palantir/docs/foundry/ontology/ontology-anti-patterns.md:472-497 | engine/specs/ont/action.md#R7 |
| Repeating event on an identity (land try, install, check) | Own object type keyed by `$action_id`, linked to identity | palantir/docs/foundry/ontology/ontology-best-practices.md:99-102 | engine/specs/ont/action.md#R32 |
| Event needs duration and end state | `status`, phase times set with `$now`; fixed seconds as properties | palantir/docs/foundry/action-types/rules.md:39-44 | engine/specs/ont/action.md#R52 |
| No identity/links, read only with owner | Struct array property on owner, no type | palantir/docs/foundry/ontology/ontology-structural-guidance.md:78-91 | engine/specs/ont/schema-language.md#R31 |
| One property means two things by state | One property per meaning, named by it | palantir/docs/foundry/ontology/ontology-anti-patterns.md:208-213 | none |

## Links

| The thing | Construct | Corpus | Engine |
| --- | --- | --- | --- |
| Record names a store object | Ref property + link type for every object it names | palantir/docs/foundry/ontology/ontology-structural-guidance.md:212-219 | engine/specs/ont/store-sql.md#R19 |
| Relation carries its own data | Object type linked from both ends | palantir/docs/foundry/ontology/ontology-structural-guidance.md:212-219 | engine/specs/ont/store-sql.md#R19 |
| Targets span several types | Interface implemented by types; ref to interface | palantir/docs/foundry/ontology/ontology-best-practices.md:223-236 | engine/specs/ont/schema-language.md#R33 |
| Hosting service lists it (title, labels) | No link/copy; store only the identifier a decision needs | host decision | none |
| Link named "related" | Name each end by role | palantir/docs/foundry/ontology/ontology-structural-guidance.md:250-255 | engine/specs/ont/schema-language.md#R27 |

## Who applies an action

| The thing | Construct | Corpus | Engine |
| --- | --- | --- | --- |
| A person or agent decides (create, withdraw, lift) | One business-step action, for the deciding role, gated by grant or `actor` | palantir/docs/foundry/ontology/ontology-best-practices.md:28-29 | engine/specs/ont/action.md#R6, engine/specs/ont/action.md#R15 |
| A hook only records what happened | The hook role gets the record action alone; creating and withdrawing stay with the Lead | palantir/docs/foundry/ontology/ontology-structural-guidance.md:298-303 | engine/specs/ont/schema-language.md#R28 |
| A reaction needs no judgement | Automation, not a hand action; engine lacks them, so a host service or timer reads the store | palantir/docs/foundry/ontology/ontology-anti-patterns.md:306-315 | none |
| A caller with no role must read | One grant without `role`; no copy per role | engine clause | engine/specs/ont/schema-language.md#R29 |

## Criteria that hold an invariant

| The thing | Construct | Corpus | Engine |
| --- | --- | --- | --- |
| At most one active attempt per branch | Shared object: branch names active attempt; start refuses when set and sets it, close clears it | palantir/docs/foundry/action-types/consistency-guarantees.md:130-148 | engine/specs/ont/action.md#R4, engine/specs/ont/action.md#R5 |
| Use once | One action: if ref is required, check status + `none` of `linked` uses and modify it used; if an exempt role may omit it, keep one action, never modify the optional ref (absent target refuses `invalid_parameter`), branch via `any` (`actor` or `all` with `present`, `exists`, status, `none` of `linked` uses), and set it on create | palantir/docs/foundry/ontology/ontology-anti-patterns.md:425-431 | engine/specs/ont/action.md#R6, engine/specs/ont/action.md#R65, engine/specs/ont/action.md#R71, engine/specs/ont/action.md#R108 |
| Cap or invariant across objects | Submission criterion on the gated action calling a read-only SQL function (construct: `criterion`, not function alone) | palantir/docs/foundry/ontology/ontology-anti-patterns.md:306-315 | engine/specs/ont/fn.md#R35, engine/specs/ont/action-sql.md#R22 |
| Supersede what others depend on | Refuse while a live dependent links to it | engine clause | engine/specs/ont/action.md#R6, engine/specs/ont/action.md#R29 |
| Order in time (event after event) | Compare full UTC texts with `le` and `$now` | engine clause | engine/specs/ont/action.md#R57, engine/specs/ont/action.md#R62 |
| Store cannot verify (e.g. verified flag) | Call it a claim; no criterion makes it true | engine clause | engine/specs/ont/action.md#R13 |

## Stored, derived or read

| The thing | Construct | Corpus | Engine |
| --- | --- | --- | --- |
| Stable inputs, read often | Property set by the action that sets the inputs | palantir/docs/foundry/ontology/ontology-structural-guidance.md:26-33 | engine/specs/ont/action.md#R45 |
| Live state across objects (read only) | SQL function (to gate an action, use a criterion above) | palantir/docs/foundry/ontology/ontology-anti-patterns.md:306-315 | engine/specs/ont/fn.md#R23 |
| A count kept by hand | None; derive it | palantir/docs/foundry/ontology/ontology-structural-guidance.md:35-40 | engine/specs/ont/fn.md#R23 |

## Eight ways a design goes wrong

From palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28. Read the section before ruling a pattern out.

| Pattern | Section | Host case |
| --- | --- | --- |
| System Silos | palantir/docs/foundry/ontology/ontology-anti-patterns.md:30-76 | Script over local files that no other decision can read. Store it as an object. |
| Kitchen Sink | palantir/docs/foundry/ontology/ontology-anti-patterns.md:79-133 | Keeping unused types. Add a type only when a decision reads it. |
| Department Silos | palantir/docs/foundry/ontology/ontology-anti-patterns.md:136-193 | Second merge type only the train writes. One type with role-gated actions. |
| God Object | palantir/docs/foundry/ontology/ontology-anti-patterns.md:196-263 | Queue, status and timings on the unit. Give the merge its own type. |
| Golden Hammer | palantir/docs/foundry/ontology/ontology-anti-patterns.md:266-357 | Hand action to lift a hold when an allowance appears; that is an automation. |
| Action Sprawl | palantir/docs/foundry/ontology/ontology-anti-patterns.md:360-432 | Approve action before an unchanged act. One action, one criterion. |
| Time Machine | palantir/docs/foundry/ontology/ontology-anti-patterns.md:435-497 | Copy of a PR per try. One identity, an event per try. |
| Misnomer | palantir/docs/foundry/ontology/ontology-anti-patterns.md:500-575 | A `date` property or "related run" link. Name by meaning and role. |

## Where the engine differs from Palantir

| Construct | On this host | Clause |
| --- | --- | --- |
| Property | Actions edit only Ontology-owned types; external sources are read | engine/specs/ont/action.md#R8 |
| Link | Ref property + `link_types` entry; no join table, so relation data is a type | engine/specs/ont/store-sql.md#R19 |
| Role | Caller claim checked by engine, not a boundary; host holds the boundary | engine/specs/ont/action.md#R119 |
| Function | One read-only `SELECT` or program; no general function language | engine/specs/ont/fn.md#R23, engine/specs/ont/store-sql.md#R33 |
| Security | Grants name types, actions and functions, not properties | engine/specs/ont/schema-language.md#R28 |
| Tested change | `ont scenario` is directory-store only; live data uses `ontology/try` | engine/specs/ont/scenario.md#R1 |
| Automation, webhook, writeback | Absent | none |
