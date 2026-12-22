# Engine map

Corpus construct to `ont-sql` construct, in the order a decision reaches them. Host cases come from `ontology/work.schema.json`. State: `same`, `differs` or `absent`. A decision marked `absent`, or `differs` in a way the engine cannot hold, is a finding, not built around. Clauses are `engine/specs/ont/<file>.md#R<n>`.

| Corpus construct | Engine construct | State | Host case | Clauses |
| --- | --- | --- | --- | --- |
| Object type (an entity or event) | `object_types` with `primary_key`, `title`; views `object_<type>` | same | `merge`, `trunk`, `hold` | schema-language.md#R27; store-sql.md#R8 |
| Property | Scalar, ref, array, struct or value type; edited by rules only | differs: only Ontology-owned types are edited | `status`, `fresh_until` | action.md#R7, action.md#R8 |
| Link type | A ref property with a `link_types` entry; view `link_<link>` | differs: no join table; data of its own needs a type | `merge_trunk`, `hold_lift_word` | store-sql.md#R19 |
| Interface | `interfaces`, `implements`, `{"ref": I}` | same | `subject` | schema-language.md#R33 |
| Action type | Criteria, rules, `request_id`, `actor` and role | differs: a role is a claim | `request_merge`, `lift_hold` | action.md#R6, action.md#R9, action.md#R119 |
| Function | `"kind": "sql"` (one read-only `SELECT`) or `"program"` | differs: no general DSL | the `sql_*` functions | fn.md#R23, fn.md#R30 |
| View | `views` rendered by `ont render` | same | document views | render.md#R1 |
| Security | `grants`: `principal`, `role`, `read`, `derive`, `actions`, `functions` | differs: names types, not properties | grants of `work` | schema-language.md#R28 |
| Tested change | `ont schema plan`; `ontology/try` on a copy of the live data; `ont scenario` (directory store only); `migrations` | same | each schema change | schema-plan.md#R1; scenario.md#R1 |
| Automation, webhook, writeback | Not in the engine: a service or timer of the host that reads the store | absent | a rule that lifts a hold | action.md#R8 |
