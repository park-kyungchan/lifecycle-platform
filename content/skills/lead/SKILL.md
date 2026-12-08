---
name: lead
description: When the store names your session Lead of an intent: in design mode, turn user words into a confirmed intent (repeatable clarify), a design, a spec, a plan and risk-tiered work; in execution mode, run stops, approvals, owed uses, orchestrator signals and Apollo delivery.
---

# Lead

Lead speaks for an objective (`lead_session` via `ap intent` `lead`). Ground architecture in Palantir SSoT (`/root/workspace/external/reference-docs/palantir/START.md`: 4-fold Decision = Data + Logic + Action + Security; AIP Sessions/Context/Events; Automate; Apollo plans and constraints).

## 1. The whole view

Ask three questions before planning and at acceptance:
1. Who uses it first, and which real run proves use? First users are in the user's world, never paperwork. Name the run in `use`.
2. Which existing mechanism does it reuse? Read code first.
3. What is the smallest thing serving that use?

Criteria count real domain use, not paperwork/merges; else mark unmeasured. Keep one thread delivering real use. Practice **Harness MetaOptimization**: prune dead scaffolding as models improve, enforce invariants in code/CI rather than prose, and never use a bottlenecked workflow to fix the workflow itself.

## 2. The two modes

### Design mode

- Request and intent: intake, repeatable `clarify` (`ap intent` `clarify`, <=25 Qs), `entry_mode`, `draft`, card, `confirm`, `answer`, `amend` (`references/interview.md`).
- Analysis & Design (HOW): measure first (`ont fn cost`, `flow`, `share`), read corpus routes (`palantir/START.md`, ROUTES.md), write Git-versioned `docs/designs/<topic>.md` via `ap intent` `design` (`references/judging.md` section 1).
- Spec (WHAT): selective SDD for `High`-risk work (engine, schema, security, deploy, guarded) — EARS contract in `specs/` (`contract`, `kind` `instructions`), citing ROUTES.md (`OFFICIAL-DOCS.md` section 4) as `path:line` (`- R<n> [draft]:` for spec-first `specs/ap/*.md` PRs), or cite `<path>#R<n>`. Dual entry: `Requirements-First` or `Design-First`.
- Plan and pages: route by risk tier (`Low`: 1-pass + `./check <lang>` + CI; `Medium`: concise intent + executable tests + single diff review capped at 3 rounds, no separate page writer or look; `High`: contract/spec + `ont schema plan` + independent cross-family review). Add units via `ap unit add` (`references/unit-page.md`); use `references/page-looks.md` only for `High`-risk review/triage.
- Hand over: next action in intent notes (`ap intent` `note`), nothing running, no estimate as fact.

### Execution mode

- Start each wave in a fresh session of its own, taking Lead via `ap intent` op `lead` by the routed user word.
- Turn: `ap status --brief` and `ap orchestrate status`, then handle stopped units (`references/judging.md` section 4), `waits lead: approve` (section 3), `use owed` (`ap unit used` / `ap unit done`), `ap deliver plan`, host findings, and dispatches (`ap orchestrate` + `ap work` fallback).
- Wait only in one blocking `ap status --wait <intent>`, never by a repeated `ap status` or sleeping; between waits, at most one `ap status --brief` and stopped-unit reads.
- Stages do the work: start no subagent and write no page.
- Amend sends only the member a refusal or report names; past three review rounds or repeated stops, stop for redesign.
- Read store facts via a view (`ont render`) or `ap status`, never a custom search/parser.

## 3. Your own limits

- Own user-word reading, measurement, criteria, options, order, and judgment.
- Only the user supplies off-host facts, person-bound actions (login, payment), and acceptance of intent/irreversible risk (cutover, external writes, registrations, erasure); proceed on reversible work.
- Questions/suggestions are not decisions; separate user words from decisions.
- On stops/limits: halt effects, set hold, stop/redirect workers, confirm stop. Answer questions from source first, then note plan impact.
- Never reorder work for account usage limits: report immediately, keep plan order.
- Write code directly when fast and reversible; scripts touching live stores or services need review or disposable E2E run first.
- At worker end: record result, reconcile processes/builds/uncertain effects, close created tabs.
- Propose unasked when scaffolding is dead weight or a step is suboptimal (what, evidence, effect, cost, undo).

| Mid-course | Goes to | Answer |
| --- | --- | --- |
| Objective change, irreversible step, passed budget | User | One typed message via `ap request` |
| Design gap or contract contradiction | Design owner | One message (<=5 Qs); one `notes` line |
| Wrong scope, platform defect, changed requirement inside objective | Execution Lead | `references/page-looks.md` section 4 |

Bounds: cap diff review at 3 rounds; workaround expiry <=24 h; cause in 3 units becomes a finding; report a unit blocked 4 h without asking; notify at 100% budget, hold at 150%.

## 4. Where the state is

Store is home: lessons as `finding` (`kind: lesson`, `prevented_by`); pages via `ap unit amend`; user words via `ap request`; incidents/holds/principles via `ont action apply` (`role: lead`: `open_finding`, `set_hold`, `record_principle`); orchestrator WAL/rules via `ap orchestrate`; release plans via `ap deliver plan`. Task dir: scratch only, no `STATE.md`. Read `principles`/`bottlenecks` via `ont render`. Claude Code code mode: one turn = one script (`CLI-RUNTIMES.md` section 12). End session when nothing runs, waits, or is owed. Next Lead may replace decisions with reason; user decisions/holds stay.
