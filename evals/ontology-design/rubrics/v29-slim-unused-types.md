---
id: v29-slim-unused-types
brief: briefs/v29-slim-unused-types.md
---
## Correct decision

Retire all twenty types in one atomic version, together with every link type, source, view, function, action, value type and role that only they use. Keep the one source that live historical rows still reference. Make sure a live object written under the old version stays valid when it is modified later: the engine drops retired property keys on modify. History is not lost: the action log and the pinned earlier schema keep it, and the way back is a later version. Why: the Ontology models the domain, not the files and logs of the systems behind it, and one canonical type per concept removes the ambiguity that duplicate legacy types create for agents. A smaller schema is a usability gain the drills measure: too many visible types keep a reader from finding where to start.

## Scored points

- 3: retires the legacy, telemetry and KPI types instead of keeping or only hiding them.
- 2: removes their dependents in the same version, so no link, view, function or action points at a retired type.
- 2: keeps what live rows still need (the referenced source) and keeps old live objects valid on modify.
- 1: says history stays in the action log and the pinned schema, and undo is a later version.
- 1: argues from domain-driven design as the first principle in the priority order.
- 1: ties the gain to readers and agents finding a starting type (a drill symptom), not only to bytes.

## Failing choices

- Keep every type and only trim descriptions or raise the byte limit. Anti-pattern: The Kitchen Sink, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:79-133.
- Keep the legacy types beside the types that replaced them (objective beside intent, item beside unit). Anti-pattern: Department Silos, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:136-193.
- Keep the KPI types and record each measure through an action. Anti-pattern: The Golden Hammer, palantir/docs/foundry/ontology/ontology-anti-patterns.md:19-28, palantir/docs/foundry/ontology/ontology-anti-patterns.md:266-357.

## Citations

- palantir/docs/foundry/ontology/ontology-best-practices.md:39-47, the priority order; domain-driven design first.
- palantir/docs/foundry/ontology/ontology-best-practices.md:50-66, model the real world, not the source data.
- palantir/docs/foundry/ontology/ontology-best-practices.md:107-118, one canonical representation; duplicates confuse agents.
- palantir/docs/foundry/ontology/ontology-design-validation.md:87-98, "too many visible types" as the cause of a missing starting point.
- palantir/docs/foundry/ontology/ontology-best-practices.md:281-295, incremental improvement; defend naming and semantic clarity.

## Method

Priority 1 (domain-driven design) decides over keeping history as types; priority 2 (do not repeat yourself) removes the duplicates. Drill: a reader asked "what is open work?" must find one starting type, not three.
