# Writing a unit's page

Read in design mode when writing/amending a unit page, picking class/kind/tiers, or planning a host step (a host step no unit can run is a finding naming command, readback, and undo).

A page is a `unit` object (`crates/ap/README.md` "The unit object"), written by Lead via `ap unit add` / `amend` (`specs/ap/unit.md`). `ap unit page <key>` renders it with repo `AGENTS.md`, `map.json`, and role frame (`crates/ap/src/unit/frames/`), so never restate shared rules.

## 1. Fields

| Field | Rule |
| --- | --- |
| `objective` | Post-merge true/false sentences; first user and real run proving use |
| `interface` | Caller-observable contract (flags, fields, codes, formats), <=4,000 B |
| `invariants` | Testable rules (never lists of test names; note allowed-to-change assertions) |
| `acceptance` | `{check, kind}`: `fails_on_base` (fails on base, passes after) or `invariant` (passes on both), run on base under offline `bwrap` (`specs/ap/run-limits.md` R12 — never cargo/whole `./check`/>300s) |
| `not_built` | Excluded neighboring scope |
| `write_set` | Exact paths or `<dir>/**` (no `*` globs or line ranges); complete at `add` |
| `read_first` | `path` or `path:a-b` relative to fetched base + why |
| `specs` | `<path>#R<n>` or `<path>` (required in `objective` at `ap unit ready`, R53); code units drop `[draft]` and cite `spec: specs/ap/<file>.md#R<n>` |
| `notes` | Pre/post-merge actions; no unverified base claims |
| `verifier_questions` | Probes verifier runs (`ap check` test cmd + quote result lines); no suggested verdict |
| `kind` | `rust`, `typescript`, `python`, `script`, `schema`, `instructions`, `removal`, `config`, `import` (`p04-03`, R47) |
| `use` | Real run proving first use (or `none: <reason>`); closed by `ap unit used` after merge or `ap unit done` (`complete_unit`) for non-repo/`effect` units with no merged commit |
| `depends_delivered` | Units whose merge must be installed first |
| `class`, `implementer`, `verifier`, `estimate_lines`, `depends_on` | Section 3 |

## 2. Example

```text
Unit status-holds: class plain, lane objective, lifecycle-platform
Objective: `ap status --all --text` prints active hold count on line 1; first use: next Lead turn.
Invariants: JSON form of `ap status --all` is unchanged.
Acceptance:
  fails_on_base: grep -q '^fn holds_count_on_first_line(' crates/ap/tests/status.rs
  invariant:     grep -q '^fn json_form(' crates/ap/tests/status.rs
Verifier questions: run `ap check <wt> -- cargo test --locked -p ap --test status`; quote both results.
Write set: crates/ap/src/status.rs, crates/ap/tests/status.rs, crates/ap/README.md
Implementer: policy routing.map small row, medium. Verifier: policy routing.map large row, high. Estimate: 60 lines.
```

## 3. Defects, class, and tiers

- Avoid: unverified base claims, prose-only contracts (consumers pin and execute contract vectors; call schemas via generated types), unrelated/vacuous `fails_on_base`, cargo/network inside `acceptance`, literal next IDs (use relative wording), implementation code in a page. If a script suffices, write the script; implementer writes docs/tests before code.
- Size: <= ~600 changed non-test lines/PR; stop past 1.5x estimate.
- Class: `plain`; `contract` (spec, schema, CLI/API, store, check, workflow; required for check edits, `protected_path_changed`); `effect` (host config, GitHub settings, live data). Lane `small` = `plain` only. Branch rules / required checks change only via Lead `github/apply` (`effect`) after the job passes on `main`.
- Confinement: `ap unit ready` / `ap run` / `ap unit run` run in offline allow-list `bwrap` (read-only skills/corpus/caches; host secrets & custody hidden).
- Tiers: `/etc/agent-platform/policy.json` `models` & `routing` (`specs/ap/routing.md`); effort <= `high`; verifier >= implementer. Reviewers use `reviews.models` (resume <=3 or `earlier`).

## 4. Request forms

Specs win on conflict:
- `ap unit add|amend|ready|drop|defer|undefer|used|done < request.json`: op is first arg, never a JSON field (`specs/ap/unit.md`). Key forms: `ap unit ready <key>`, `ap unit used|done <key> --evidence <text>`.
- `ap unit review < request.json` (or `<key>` / `--intent <intent>`); `ap unit run <key>`; `ap unit approve|reject < request.json` (or `<key> --head <hex> --reason <text>`).
- `ap request|intent < request.json`: op is the JSON member `op` (`specs/ap/request.md`, `specs/ap/intent.md`); `ap intent check-design <abs-path>` is the one positional form.
