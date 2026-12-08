---
name: ontology-engineering
description: Loads when an agent designs, changes or reviews a schema of the host's Ontology engine (object types, properties, link types, interfaces, action types and their criteria, functions, views, grants), or must say what Palantir means by a part of the Ontology.
---

# Ontology engineering

Schema decision method for this host's Ontology engine (`ontology/work.schema.json` in lifecycle-platform or the Academy schema in academy-platform). Applies `/root/workspace/external/reference-docs/palantir/` and translates via [references/engine-map.md](references/engine-map.md).

## 1. What Ontology means here

Palantir's Ontology only: the 4-fold Decision integrating data, logic, action and security across Language, Engine and Toolchain (`palantir/docs/foundry/architecture-center/ontology-system.md:13,25-65`). Never OWL, RDF or a taxonomy.

Reference classes: documentation decides; writing explains; talks show direction only; raw provenance is never read.

## 2. The order of a schema decision

1. Name the decision in one line, who makes it, and the real case it serves (object, run, or request). No case, no decision.
2. Start at `/root/workspace/external/reference-docs/palantir/START.md`: its Cells table names the cell map, layer and kind. Search with `python3 -I -B /root/workspace/external/reference-docs/tools/find.py <words>` (lexical) or `tools/find.py --hybrid <words>` (semantic+lexical), never grep.
3. Read only lines `decides` names: `sed -n '<a>,<b>p' /root/workspace/external/reference-docs/palantir/<path>`.
4. Read needed `method.*` rows of the `method` cell map.
5. Read changes maps in `palantir/START.md` for direction (not binding rules).
6. Translate with `references/engine-map.md`: map the cell to this engine's construct and spec requirement. Report `absent` or incompatible `differs` as a finding rather than building workarounds in a schema.
7. Write the decision with `palantir/<path>:<a>-<b>` and its engine construct; where silent, decide from host cases.
8. Present schema changes in [references/proposal-form.md](references/proposal-form.md) and install after typed user acceptance.

## 3. Before a schema change is done

- **Palantir Task-Based Validation** (`palantir/docs/foundry/ontology/ontology-design-validation.md:15-118`): structural correctness does not prove usability. Test real operational business questions with both people and AI agents without application crutches, and answer `method.validation`, `method.validation-loop`, `method.validation-questions`.
- **Checks**: `ont schema check <file>` and the schema repository's `./check` pass.
- **SQL core & native logic** (`git -C /root/workspace/platforms/lifecycle-platform show origin/main:engine/specs/ont/<file>`):
  - `engine/specs/ont/store-sql.md`: `ont-sql`-only per-domain WAL SQLite core, `object_<type>` / `link_<link>` views, `fn_calls` audit log, read-only SQL authorizer (`ont_minutes`, `ont_day`), step/row bounds, ADR-001 Portable SQL Subset & expression indexes.
  - `engine/specs/ont/fn.md`: prefer native `"kind": "sql"` functions evaluated in-engine on read snapshots over external programs.
  - `engine/specs/ont/schema-plan.md`: run `ont --sql-store DIR schema plan FILE [--markdown]`; breaking changes require declared `migrations` (`drop`, `retire`, `backfill`, `narrow`) covering touched heads and `--accepted-by` plan digest.
  - `engine/specs/ont/scenario.md`: run `ont --sql-store DIR scenario` to dry-run actions and SQL functions in a rolled-back transaction (with optional candidate `schema` copy + planned install).
- **Compatibility & grants**: version strictly grows (`engine/specs/ont/schema-plan.md` R3, `engine/specs/ont/store-sql.md` R5-R8); install from merged commit after `git fetch origin` (`engine/specs/ont/schema-language.md` R11-R14); unique type/interface/view names across domains (R27, R34); grants list every action and function a role calls (R28-R30; `engine/specs/ont/action.md` R4, R114).

## 4. Where things are

| What | Where |
| --- | --- |
| The reference | `/root/workspace/external/reference-docs/palantir/` |
| Start & cells | `/root/workspace/external/reference-docs/palantir/START.md` |
| Concepts | `/root/workspace/external/reference-docs/palantir/index/concepts.json` |
| Engine specs | `git -C /root/workspace/platforms/lifecycle-platform show origin/main:engine/specs/ont/<file>` |
| Engine README | `git -C /root/workspace/platforms/lifecycle-platform show origin/main:engine/README.md` |
