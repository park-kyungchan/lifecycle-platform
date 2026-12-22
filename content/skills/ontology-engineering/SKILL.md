---
name: ontology-engineering
description: Loads when a design adds or changes a recurring decision, or an object, link, action, criterion, function, view or grant of the host's Ontology engine, or must say what Palantir means by a part of the Ontology. Starts from the decision, asks whether it is Ontology at all, then picks the construct from ordered tables.
---

# Ontology engineering

Palantir's Ontology only (never OWL/RDF) for `ontology/work.schema.json`. Corpus: `/root/workspace/external/reference-docs/palantir/`; engine specs: `engine/specs/ont/`.

## Method

1. **Name the decision** (what, who, cadence, real case; no case, no decision).
2. **Split in four**: Data, Logic, Action, Security (`palantir/docs/foundry/architecture-center/ontology-system.md:13`).
3. **Ask if Ontology at all**: must change in the world and recur; a one-time act, rule of conduct, or fact the hosting service owns stays text or outside (`construct=none`).
4. **Pick construct** from [references/decision-tables.md](references/decision-tables.md) in order; first fitting row wins.
5. **Check eight anti-patterns**: [references/anti-patterns.md](references/anti-patterns.md).
6. **Settle conflicts** (`palantir/docs/foundry/ontology/ontology-best-practices.md:39-47`): domain -> no repetition -> extension -> composition (naming & security always held).
7. **Validate**: `ont schema check`, then `ontology/try <candidate schema file>` in the worktree. It tries the candidate on a copy of the live data and prints what differs; read every row, and put the table in the pull request. Then a drill (`palantir/docs/foundry/ontology/ontology-design-validation.md:15-118`).
8. **Present** via [references/proposal-form.md](references/proposal-form.md), ending in its answer line; install after typed user acceptance.

Translate via [references/engine-map.md](references/engine-map.md) (`absent` = finding, not workaround). Corpus start: `/root/workspace/external/reference-docs/palantir/START.md`; search: `python3 -I -B /root/workspace/external/reference-docs/tools/find.py <words>`; specs: `git -C /root/workspace/platforms/lifecycle-platform show origin/main:engine/specs/ont/<file>`.
