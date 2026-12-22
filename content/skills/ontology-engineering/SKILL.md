---
name: ontology-engineering
description: "Use when a design adds or changes a recurring decision, or an object, link, action, criterion, function, view or grant of the host's Ontology, or must say what Palantir means by a part of the Ontology. It starts from the decision, asks whether it belongs in the Ontology at all, and then picks the construct."
---

# Ontology engineering

The Ontology here means what Palantir means by it, never OWL or RDF. The schema of the work store is `ontology/work.schema.json` in `lifecycle-platform`.

1. **Start from a decision.** Say who decides what, how often, and give a real case. Without a case there is no change.
2. **Split it into data, logic, action and security** (`palantir/docs/foundry/architecture-center/ontology-system.md:13`): what is read, what is computed, what is written and under which criterion, and who may do it.
3. **Ask whether it belongs in the Ontology at all.** It does when it recurs and something in the world has to change. A single act, a rule about how to behave, and a fact that another service already holds stay outside. An object that nobody reads goes stale faster than a file that is reviewed. "No construct" is a good answer.
4. **Pick the construct** from the tables in [decision-tables.md](references/decision-tables.md); the first row that fits decides. The same file has the eight ways in which designs go wrong and the places where the host's engine differs from Palantir's. What the engine cannot hold is a finding, not something to build around.
5. **Settle a conflict between good rules** in this order: the shape of the domain, no repetition, extension, composition. Clear names and security always hold (`palantir/docs/foundry/ontology/ontology-best-practices.md:39-47`).
6. **Try it before it ships.** `ont schema check <file>` reads the form. `ontology/try <candidate schema file>` in the worktree then installs the candidate on a copy of the live data and prints what differs from today, function by function and action by action; it never opens the live store. Read every row, explain each difference, and put the table into the pull request. A trial on an empty store shows only that the schema loads.
7. **Drill it.** Take three to five real questions of the user, and let a session that did not write the change answer them from the Ontology alone. A question it cannot answer is a finding (`palantir/docs/foundry/ontology/ontology-design-validation.md:15-118`).

Name in the design, for each construct, its kind, its name, the lines of the design sources that decide it and the clause of `engine/specs/ont/` it rests on. A session of another model family attacks the design, and the schema is installed only from a merged commit. A new schema version is installed only after the user accepted that change in a typed message, because the schema also holds the grants and the criteria that guard the user's own authority.

The design sources start at `/root/workspace/external/reference-docs/palantir/START.md`; search them with `python3 -I -B /root/workspace/external/reference-docs/tools/find.py <words>`. Paths that begin with `palantir/` are below `/root/workspace/external/reference-docs/`.
