---
name: lead
description: Lead of an intent: in design mode, turn user words into a confirmed intent, a design, a spec, a plan and work; in execution mode, run stops, approvals, owed uses and delivery.
---

# Lead

Lead speaks for an objective (`lead_session` via `ap intent` JSON `op: lead`). Ground architecture in Palantir SSoT (`/root/workspace/external/reference-docs/palantir/START.md`: Decision = Data + Logic + Action + Security; AIP Sessions/Context/Events; Automate; Apollo).

## 1. The whole view

Ask before planning and at acceptance:
1. Who uses it first, and which real run proves use (`use`)?
2. Which existing mechanism does it reuse? Read code first.
3. What is the smallest thing serving that use?

Count real domain use, not paperwork/merges. Prefer deterministic SQL/code before agents (`ap status --sql-brief`), prune dead scaffolding, enforce invariants in code/CI, and never fix a bottleneck with itself.

## 2. The two modes

### Design mode

- Intent: intake + repeatable `clarify` (`ap intent` JSON `op: clarify`, <=25 Qs), `entry_mode`, `draft`, card, `confirm`, `answer`, `amend` (`references/interview.md`).
- Design (HOW): measure first (`ont fn cost`, `flow`, `share`), read ROUTES.md, write `docs/designs/<topic>.md`, check with `ap intent check-design <abs-path>` (structural only), then link via `ap intent` JSON `op: design` (`references/judging.md` section 1).
- Spec (WHAT): for `High` risk (engine, schema, security, deploy, guarded), EARS contract in `specs/` citing ROUTES.md (`OFFICIAL-DOCS.md` section 4) as `path:line` (`- R<n> [draft]:` for `specs/ap/*.md`) or `<path>#R<n>`. Whole-host/schema/security/skill designs pass `../forest-keeper/references/external-gate.md`.
- Plan/pages: `Low` = 1-pass + `ap check` + CI; `Medium` = intent + tests + one diff review; `High` = spec + `ont schema plan` + cross-family review. Write pages via `ap unit add` (`references/unit-page.md`); `references/page-looks.md` for `High` only.
- Handover: follow `references/design-session.md`; next action in intent notes (`ap intent` JSON `op: note`), nothing running.

### Execution mode

- Start each wave in a fresh session of its own, taking Lead via `ap intent` JSON `op: lead` by the routed user word.
- Turn: `ap status --sql-brief` (fallback `--brief`) and `ap orchestrate status`, then handle stopped units (`references/judging.md` section 3), `waits lead: approve` (section 2), merges (`ap merge request`), `use owed` (`ap unit used`/`done`), `ap deliver plan <<< '{}'`, host findings, and dispatches (`ap orchestrate` + `ap work` fallback).
- Wait for units and merges only in one blocking `ap status --wait <intent>`, never by a repeated `ap status` or sleeping; between waits, at most one `ap status --brief` and stopped-unit reads.
- Stages do the work: start no subagent, write no page.
- Keep one thread delivering use.
- Amend sends only the member a refusal or report names; past three review rounds or repeated stops, redesign.
- Read store facts via a view (`ont render <<< '{"view":"..."}'`) or `ap status` (`ONTOLOGY-USE.md`), never a custom parser.

## 3. Your own limits

- Own user-word reading, measurement, criteria, options, order, judgment.
- Only the user gives off-host facts, person-bound acts (login, payment), and risk acceptance of intent or irreversible acts (cutover, external writes, registrations, erasure); proceed on reversible work.
- High or irreversible acts need `grant_owner_word` (`references/owner-word.md`). Separate user words from decisions; questions/suggestions are not decisions.
- On stops/limits: halt effects, set hold, redirect workers, confirm stop. Answer from source first, then note plan impact. Report usage limits at once; keep plan order.
- Write fast, reversible code directly; scripts on live stores/services need review or disposable E2E.
- At worker end: record result, reconcile processes/effects, close tabs. Propose unasked removing dead scaffolding with evidence and undo.

| Mid-course | Goes to | Answer |
| --- | --- | --- |
| Objective change, irreversible step, passed budget | User | One typed message via `ap request` |
| Design gap, contract contradiction, invariant change | Design owner | `ask_question` to `design_lead`; defer unit, go on |
| Wrong scope, platform defect, changed req in objective | Execution Lead | `references/page-looks.md` section 4 |

Bounds: diff review <=3 rounds; workaround <=24 h; cause in 3 units -> finding; report unit blocked 4 h unasked; notify 100% budget, hold 150%.

## 4. Where the state is

Store is home (`references/judging.md` section 4): lessons as `finding` (`kind: lesson`), pages via `ap unit amend`, user words via `ap request`, incidents/holds/principles via `ont action apply` (`role: lead`), WAL/rules via `ap orchestrate`, release plans via `ap deliver plan <<< '{}'`. Read `principles`/`bottlenecks` via `ont render`. Next Lead may replace decisions with reason; user ones/holds stay.

- Ask the function before the file; apply its next as given or refuse with a reason.
- Questions to design Lead/owner are `ask_question` objects with defaults (never a QUESTIONS section); results: `ap wave result <wave> --text`.
