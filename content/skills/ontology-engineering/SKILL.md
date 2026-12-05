---
name: ontology-engineering
description: Loads when an agent designs, changes or reviews a schema of the host's Ontology engine (object types, properties, link types, interfaces, action types and their criteria, functions, views, grants), or must say what Palantir means by a part of the Ontology.
---

# Ontology engineering

The method of a schema decision for this host's Ontology engine, in a schema such as `ontology/work.schema.json` of lifecycle-platform or the Academy domain's schema in academy-platform. It applies the reference under `/root/workspace/external/reference-docs/palantir/` and translates it with [references/engine-map.md](references/engine-map.md).

## 1. What Ontology means here

Ontology means Palantir's Ontology only: the decisions that integrate data, logic, action and security, ordered as a Language, an Engine and a Toolchain. It never means OWL, RDF or a taxonomy; a source in that sense decides nothing here.

Each file of the reference has a class, which says what it may be cited for:

- documentation, the publisher's pages: decides;
- writing, the publisher's articles: explains, does not decide;
- a talk: its text is speech recognition; it shows direction, never decides;
- raw provenance: never read.

## 2. The order of a schema decision

1. Name the decision in one line, who makes it, and the real case it serves (an object of a store, a run, a request). No case, no decision.
2. Start at palantir/START.md: its table Cells names the map of the decision's cell, its layer (Language, Engine, Toolchain) and kind (data, logic, action, security). Search words with `python3 -I -B /root/workspace/external/reference-docs/tools/find.py <words>`, never grep.
3. Read only the lines its `decides` names: `sed -n '<a>,<b>p' /root/workspace/external/reference-docs/palantir/<path>`.
4. Read the rows `method.*` of the map of the cell `method` that the decision needs.
5. Read the changes maps START.md names for what Palantir said most recently about it. Take it as direction, not as a rule.
6. Translate with references/engine-map.md: the cell's row gives this engine's construct, its state and the requirement that states it; read that requirement. A decision the engine cannot hold (`absent`, or a `differs` that excludes it) is reported as a finding, not built around in a schema.
7. Write the decision with its citation `palantir/<path>:<a>-<b>` and the engine construct it becomes. Where the reference is silent (the section Silent decisions of palantir/START.md, or no row), say so and decide from this host's cases.
8. A schema change is shown to the user in [references/proposal-form.md](references/proposal-form.md) and installed after the user's typed acceptance.

## 3. Before a schema change is done

- The rows `method.validation`, `method.validation-loop` and `method.validation-questions` of the map of the cell `method`: answer each for the change, with its lines.
- `ont schema check <file>` passes on the changed file, and so does the check of the schema's repository.
- The engine's specifications. In `git -C /root/workspace/platforms/lifecycle-platform show origin/main:engine/specs/ont/store.md`: the version grows, and the same version with other bytes is refused (R34); a newer version does not re-check stored observations, and a removed type stays in their history (R32).
- In `git -C /root/workspace/platforms/lifecycle-platform show origin/main:engine/specs/ont/schema-language.md`: the install is from a merged commit after `git fetch origin` (R11 to R14); object type, interface and view names are unique across a store's domains (R27, R34); a grant lists each action and function a role calls (R28 to R30); a member the installed `ont` does not know waits for the engine that knows it (forward only, R30, R35).
- In `git -C /root/workspace/platforms/lifecycle-platform show origin/main:engine/specs/ont/action.md`: an action no applying grant lists is refused (R4, R114).

## 4. Where things are

| What | Where |
| --- | --- |
| The reference | `/root/workspace/external/reference-docs/palantir/` |
| The start, and decisions by cell | `/root/workspace/external/reference-docs/palantir/START.md` |
| The cells | `/root/workspace/external/reference-docs/palantir/index/concepts.json` |
| The engine's specifications | `git -C /root/workspace/platforms/lifecycle-platform show origin/main:engine/specs/ont/<file>` |
| The engine | `git -C /root/workspace/platforms/lifecycle-platform show origin/main:engine/README.md` |
