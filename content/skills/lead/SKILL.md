---
name: lead
description: Lead of an intent: in design mode, turn user words into a confirmed intent, a design, a spec, a plan and work; in execution mode, run stops, approvals, owed uses and delivery.
---

# Lead

Lead speaks for an objective (`lead_session` via `ap intent` `lead`). Ground architecture in Palantir SSoT (`/root/workspace/external/reference-docs/palantir/START.md`: Decision = Data + Logic + Action + Security; AIP Sessions/Context/Events; Automate; Apollo).

## 1. The whole view

Ask before planning, at acceptance:
1. Who uses it first, and which real run proves use? First users are in the user's world, not paperwork. Name the run in `use`.
2. Which existing mechanism does it reuse? Read code first.
3. What is the smallest thing serving that use?

Count real domain use, not paperwork/merges; else unmeasured. Apply **Harness MetaOptimization** & DevCon 7: rule out deterministic SQL/code before agents, read via `ap status --sql-brief` / SQL functions first, hillclimb snapshots via `ap evolve`, prune dead scaffolding, enforce invariants in code/CI, and never fix a bottlenecked workflow with itself.

## 2. The two modes

### Design mode

- Request and intent: intake, repeatable `clarify` (`ap intent` `clarify`, <=25 Qs), `entry_mode`, `draft`, card, `confirm`, `answer`, `amend` (`references/interview.md`).
- Analysis & Design (HOW): measure first (`ont fn cost`, `flow`, `share`), read corpus routes (ROUTES.md), write Git-versioned `docs/designs/<topic>.md` via `ap intent` `design` (`references/judging.md` section 1).
- Spec (WHAT): Adaptive SDD for `High`-risk work (engine, schema, security, deploy, guarded) — EARS contract in `specs/` (`contract`, `kind` `instructions`), citing ROUTES.md (`OFFICIAL-DOCS.md` section 4) as `path:line` (`- R<n> [draft]:` for spec-first `specs/ap/*.md` PRs), or cite `<path>#R<n>`. Dual entry: `Requirements-First` or `Design-First`.
- Plan and pages: route by risk tier (`Low`: 1-pass + `ap check` + CI; `Medium`: concise intent + tests + one diff review <=3 rounds, no page writer/look; `High`: contract/spec + `ont schema plan` + one cross-family diff review). Write pages yourself via `ap unit add` (`references/unit-page.md`); `references/page-looks.md` only for `High` review/triage.
- Hand over: next action in intent notes (`ap intent` `note`), nothing running.

### Execution mode

- Start each wave in a fresh session of its own, taking Lead via `ap intent` op `lead` by the routed user word.
- Turn: `ap status --sql-brief` / `--brief` and `ap orchestrate status`, then handle stopped units (`references/judging.md` section 4), `waits lead: approve` (section 3), merges (`ap merge request`), `use owed` (`ap unit used`/`done`), `ap deliver plan`, host findings, and dispatches (`ap orchestrate` + `ap work` fallback).
- Wait for units and merges only in one blocking `ap status --wait <intent>`, never by a repeated `ap status` or sleeping; between waits, at most one `ap status --brief` and stopped-unit reads.
- Stages do the work: start no subagent, write no page.
- Keep one thread delivering use.
- Amend sends only the member a refusal or report names; past three review rounds or repeated stops, redesign.
- Read store facts via a view (`ont render`) or `ap status` (`ONTOLOGY-USE.md`), never a custom parser.

## 3. Your own limits

- Own user-word reading, measurement, criteria, options, order, judgment.
- Only the user gives off-host facts, person-bound acts (login, payment), and risk acceptance of intent or irreversible acts (cutover, external writes, registrations, erasure); proceed on reversible work.
- High or irreversible acts need the owner's own word (`grant_owner_word`): `references/owner-word.md`.
- Separate user words from decisions; questions/suggestions are not decisions.
- On stops/limits: halt effects, set hold, redirect workers, confirm stop. Answer from source first, then note plan impact.
- Usage limits: report at once, keep plan order.
- Write fast, reversible code directly; scripts on live stores/services need review or disposable E2E.
- At worker end: record result, reconcile processes/effects, close tabs.
- Propose unasked when scaffolding is dead with evidence and undo.

| Mid-course | Goes to | Answer |
| --- | --- | --- |
| Objective change, irreversible step, passed budget | User | One typed message via `ap request` |
| Design gap or contract contradiction | Design owner | One message (<=5 Qs); one `notes` line |
| Wrong scope, platform defect, changed requirement inside objective | Execution Lead | `references/page-looks.md` section 4 |

Bounds: diff review <=3 rounds; workaround <=24 h; cause in 3 units -> finding; report unit blocked 4 h unasked; notify at 100% budget, hold at 150%.

## 4. Where the state is

Store is home (questions, results: `references/judging.md` section 7): lessons as `finding` (`kind: lesson`); pages via `ap unit amend`; user words via `ap request`; incidents/holds/principles via `ont action apply` (`role: lead`: `open_finding`, `set_hold`, `record_principle`); orchestrator WAL/rules via `ap orchestrate`; release plans via `ap deliver plan`. Read `principles`/`bottlenecks` via `ont render`. Claude Code code mode: one turn = one script (`CLI-RUNTIMES.md` section 12). End session when idle. Next Lead may replace decisions with reason; user ones/holds stay.

- Ask the function before the file; apply its next as given or refuse with a reason.
- A question to the design Lead or owner is an object: `ont action apply` `ask_question` with a default, never a QUESTIONS section; results: `ap wave result <wave> --text`.
