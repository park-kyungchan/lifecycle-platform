---
name: ontology-engineering
description: Loads when a design adds or changes a recurring decision, or an object, link, action, criterion, function, view or grant of the host's Ontology engine, or must say what Palantir means by a part of the Ontology. Starts from the decision, asks whether it is Ontology at all, then picks the construct from ordered tables.
---

# Ontology engineering

A method for a recurring decision, on this host's Ontology engine (`ontology/work.schema.json`). Palantir's Ontology only, never OWL or RDF. The corpus is `/root/workspace/external/reference-docs/palantir/`; the engine specs are `engine/specs/ont/`.

## Method

1. **Name the decision**: what is decided, by whom, how often, from which real case. No case, no decision.
2. **Split it in four**: the data it reads, the logic that judges, the action that changes the world, and the security of who may act (`palantir/docs/foundry/architecture-center/ontology-system.md:13`).
3. **Ask if it is Ontology at all.** It must change in the world and be decided again and again. A one-time act, a rule of conduct, or a fact the hosting service owns stays text or stays outside; answer `construct=none`.
4. **Choose the construct** by the tables in [references/decision-tables.md](references/decision-tables.md), in their order: entity or event, links, who applies an action, criteria that hold an invariant. Take the first row that fits; each row gives its corpus range and engine clause.
5. **Check the eight anti-patterns** in [references/anti-patterns.md](references/anti-patterns.md).
6. **Settle a conflict by the order of the principles** (`palantir/docs/foundry/ontology/ontology-best-practices.md:39-47`): domain, no repetition, extension, composition. Naming and security are held at every step.
7. **Validate** by plan (`ont schema plan`), by scenario (`ont scenario`) and by drill: real questions answered from the Ontology alone (`palantir/docs/foundry/ontology/ontology-design-validation.md:15-118`).
8. **Present** the change in [references/proposal-form.md](references/proposal-form.md), ending in its answer line. Install after the user accepts in a typed message.

Translate with [references/engine-map.md](references/engine-map.md). A decision it marks `absent` is a finding, not a workaround.

## Where things are

| What | Where |
| --- | --- |
| Corpus start | `/root/workspace/external/reference-docs/palantir/START.md` |
| Search the corpus | `python3 -I -B /root/workspace/external/reference-docs/tools/find.py <words>` |
| Engine specs | `git -C /root/workspace/platforms/lifecycle-platform show origin/main:engine/specs/ont/<file>` |
