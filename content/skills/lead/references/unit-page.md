# Writing a unit's page

Read in design mode when writing or amending a unit page, picking class, kind and tiers, or planning a host step (one no unit can run is a finding naming command, readback and undo).

A page is a `unit` object (`crates/ap/README.md` "The unit object"), created via `ap unit write <key>` (`specs/ap/unit-write.md`) or `ap unit add` / `amend` (`specs/ap/unit.md`). `ap unit page <key>` renders it with the repo's `AGENTS.md`, `map.json` and the role frame (`crates/ap/src/unit/frames/`), so a page restates no shared rule.

## 1. The fields

| Field | How it is written |
| --- | --- |
| `objective` | Post-merge state as true/false sentences; first user and real run proving use |
| `interface` | Exact flags, fields, error codes, signatures and response shapes tested by acceptance (fixed after reading code) |
| `invariants` | Testable rules, never lists of test names |
| `acceptance` | Executable `{check, kind}` pairs: `fails_on_base` (fails on base, passes after) or `invariant` (passes on both); `ap unit ready` runs them on base under allow-list `bwrap` |
| `not_built` | Neighboring scope, excluded by name |
| `write_set` | Exact paths or `<dir>/**` patterns (never `*` globs or line ranges) |
| `read_first` | First token `path` or `path:a-b` relative to repo root on fetched base (`read_first_missing`, `read_first_range`), then why |
| `specs` | `<path>#R<n>`, `<path>` or `specs/ap`, required in lane `objective` at `ap unit ready` (`specs_missing`, `design_missing`; `specs/ap/unit.md` R53). Spec-first `specs/ap/*.md` PRs tag unimplemented clauses `- R<n> [draft]:`; code units drop `[draft]` and cite `spec: specs/ap/<file>.md#R<n>` in tests |
| `notes` | Pre/post-merge actions; no unverified claim about the base (section 3) |
| `verifier_questions` | Inputs/probes the verifier runs, never a suggested verdict |
| `kind` | `unit_kind` (`rust`, `typescript`, `python`, `script`, `schema`, `instructions`, `removal`, `config`, `import`, per `p04-03` and `specs/ap/unit.md` R47); selects the routing map row |
| `use` | Real run proving first use, or `none: <reason>`; closed by `ap unit used` after merge, or `ap unit done` (`complete_unit`) for non-repo/effect units with no merged commit |
| `depends_delivered` | Units whose merge must be installed before this one starts |
| `class`, `implementer`, `verifier`, `estimate_lines`, `depends_on` | Section 4 |

If a script suffices, write the script. State objective, interface and executable acceptance, never types, function bodies or line numbers; the implementer writes docs/tests before code.

## 2. One good page

```text
Unit status-holds: class plain, lane objective, lifecycle-platform
Objective: `ap status --text` prints the count of active holds on its first line, so a Lead
  sees a hold before any effect; first use: the Lead's first `ap status` of the next turn.
Invariants: the JSON form of `ap status` is unchanged.
Acceptance:
  fails_on_base: grep -q '^fn holds_count_on_first_line(' crates/ap/tests/status.rs
  invariant:     grep -q '^fn json_form(' crates/ap/tests/status.rs
Verifier questions: run `ap check <worktree> -- cargo test --locked -p ap --test status`;
  quote the result lines of both tests.
Write set: crates/ap/src/status.rs, crates/ap/tests/status.rs, crates/ap/README.md
Implementer: policy routing.map small row, medium. Verifier: policy routing.map large row, high. Estimate: 60 lines.
```

## 3. The defects that caused stops

- Unverified claim about the base: make it an `invariant` check or omit it.
- Prose-only contract: enforce durable contracts by machine (type, test, schema, CI); consumers pin and execute contract vectors; call schemas via generated types, not raw strings.
- Non-failing `fails_on_base` check, or one unrelated to the change: `ap unit ready` catches the first; inspect every check for the second.
- A check running cargo, whole `./check`, or past 300 s: name one command. Checks have no crate registry or network (`specs/ap/run-limits.md` R12): cargo fails `invariant_fails_on_base` or passes `fails_on_base` vacuously. Grep the test exists; `verifier_questions` name its `ap check` call and quote its result line (section 2).
- Naming allowed-to-change tests in `invariants`: write "assertions on values changed here may update, each named in the PR".
- Write set at plan time: the card's `Write set` line names every path the unit may change; the Lead amends it into `write_set` after the plan review and widens an incomplete one by one amend or orders a prerequisite unit first; a writer may narrow it, never widen it.
- A literal next ID (requirement number, schema version): refer relatively ("next free R-number", "next schema version"); checks read it.
- Implementation code in a page: fix observable behavior only.

## 4. Size, class and tiers

- One mergeable PR per unit, <= ~600 changed non-test lines; split larger ones. Past 1.5x the estimate, stop and find the driving choice.
- Class: `plain`; `contract` (changes spec, schema, CLI/API contract, store format, check or workflow); `effect` (acts on host config, GitHub settings or live data). Lane `small` allows `plain` only; changing checks requires `contract` (`protected_path_changed`).
- Branch rules / required checks change only via Lead `github/apply` (`effect`) after the job passes on `main`.
- Confinement: checks (`ap unit ready`) and stages (`ap run` / `ap unit run`, in Claude and Antigravity) run under allow-list `bwrap` with read-only skills, corpus and offline caches (`bun` for TypeScript), host secrets and private custody hidden.
- Tiers: policy `routing` (`specs/ap/routing.md`) sets minimum implementer/verifier tiers by `kind` and size (`ap unit add` refuses below-map or over-bar tiers); effort <= `high` (`routing.implementer_efforts`). Verifier >= implementer.
- Reviewers use `reviews.models` (`/etc/agent-platform/policy.json`, effort <= `high`): `contract`/`effect` page/plan via `reviews.runtime`/`reviews.model`; design attack (`references/judging.md` section 1) via cross-family `reviews.models` on `ap run`. Follow-ups resume (`resume`, max 3, `specs/ap/unit-review.md` R8) or pass `earlier`.

## 5. The allowed models

Policy `/etc/agent-platform/policy.json` member `models`; `ap run` refuses all others.

## 6. The request forms

Specifications win on a difference:
- `ap unit add|amend|ready|drop|defer|undefer|used|done < request.json`: op is first arg, never a JSON field (`specs/ap/unit.md` Interface). Key forms: `ap unit ready <key>`, `ap unit used|done <key> --evidence <text>`.
- `ap unit review < request.json` (or `ap unit review <key>` / `--intent <intent>`); `ap unit run <key>`; `ap unit approve|reject < request.json` (or `ap unit approve <key> --head <hex> --reason <text>`).
- `ap request|intent < request.json` (including `clarify`, `amend`, `answer`, `design`): op is the JSON member `op` (`specs/ap/request.md`, `specs/ap/intent.md`).
