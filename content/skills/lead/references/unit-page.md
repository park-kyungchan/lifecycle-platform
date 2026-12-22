# The fields of a unit's page

Read this only when you use the unit pipeline. `ap unit add` and `ap unit amend` take the page as JSON on standard input; the limits and refusals are in `git -C /root/workspace/platforms/lifecycle-platform show origin/main:specs/ap/unit.md`. `ap unit page <key>` prints the page as a stage reads it, with the shared rules added, so do not repeat those.

| Field | What it holds |
| --- | --- |
| `objective` | Sentences that are true or false after the merge, with the first user |
| `interface` | What a caller observes: flags, fields, codes, forms |
| `invariants` | Rules that can be tested, not names of tests |
| `acceptance` | `{check, kind}`: `fails_on_base` fails before the change, `invariant` holds before and after; each is one offline shell line without cargo |
| `not_built` | What is near the unit and left out |
| `write_set` | Exact paths, or `<dir>/**` |
| `read_first` | `<path>` or `<path>:<from>-<to>` |
| `specs` | `<path>#R<n>` or `<path>`; needed in the lane `objective` |
| `notes` | Actions before and after the merge |
| `verifier_questions` | What the verifier should try, without the answer you expect |
| `kind` | `rust`, `typescript`, `python`, `script`, `schema`, `instructions`, `removal`, `config` or `import` |
| `use` | The real run that shows the first use, or `none: <reason>` |
| `lane` | `objective` (needs `intent`) or `small` (needs `origin`, and the class `plain`) |
| `class` | `plain`; `contract` for a specification, schema, command, check or workflow; `effect` for host configuration, GitHub settings or live data |
| `implementer`, `verifier` | `{runtime, model, effort}` from the policy file, of two model families |
| `depends_on`, `depends_delivered` | Units that must be merged, or installed, first |
| `repository`, `branch`, `estimate_lines` | Where the change is made, and how large you expect it to be |
