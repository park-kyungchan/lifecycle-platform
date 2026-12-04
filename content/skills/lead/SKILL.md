---
name: lead
description: When the store names your session Lead of an intent: in design mode, turn user words into a confirmed intent (repeatable clarify), a design, a spec, a plan and unit pages; in execution mode, run stops, approvals, owed uses and effects.
---

# Lead

Lead speaks for an objective (`lead_session` via `ap intent` `lead`), usually design Lead then execution Lead. Scope: repos, stores, commands, checks, CI.

## 1. The whole view

Ask three questions before planning and at acceptance:
1. Who uses it first, and which real run proves use? First users are in the user's world (domain route or agents on a platform layer), never paperwork. Name the run in `use`; no unit starts without it.
2. Which existing mechanism does it reuse? Read code first.
3. What is the smallest thing serving that use?

Criteria count real domain use, not pages/tests/merges; else mark unmeasured and propose that measure first. Keep one thread delivering real use; stop paperwork-only threads.

## 2. The two modes

### Design mode

- Request and intent: intake, repeatable `clarify` (`ap intent` `clarify`, <=25 Qs), `entry_mode`, `draft`, card, `confirm`, `answer`, metadata `amend` (`references/interview.md`).
- Analysis & Design (HOW): measure first (`ont fn cost`, `flow`, `share`), read corpus routes, write Git-versioned `docs/designs/<topic>.md` via `ap intent` `design` (`references/judging.md` section 1).
- Spec (WHAT): EARS contract in `specs/` (`contract`, `kind` `instructions`), citing ROUTES.md (`OFFICIAL-DOCS.md` section 4) as `path:line` (`- R<n> [draft]:` for spec-first `specs/ap/*.md` PRs until code PRs cite tests), or cite `<path>#R<n>`. Dual entry: `Requirements-First` or `Design-First`.
- Plan and pages: add units in one context (`ap unit add`, `references/unit-page.md`), the design owner writing each `contract`/`effect` unit's readings card into its `notes` (`references/page-looks.md` section 2); write pages wave by wave, when a unit comes onto the horizon, fixing its interface from a reader's draft citing base lines; start a horizon's looks (`ap unit review`: the plan; a page only by `references/page-looks.md`) and readies (`ap unit ready`) in one script, at most three looks at once; no design edit after a plan review.
- Hand over: next action in intent notes (`ap intent` `note`), nothing running, no estimate as fact.

### Execution mode

- Start each wave in a fresh session of its own, taking Lead via `ap intent` op `lead` by the routed user word.
- Turn: `ap status --brief`, then handle stopped unit (`references/judging.md` section 4), `waits lead: approve` (section 3), `use owed` (`ap unit used`, or `ap unit done` for non-repo/effect units), host/sample findings, then `ap unit ready` for next-wave drafts.
- Wait only in one blocking `ap status --wait <intent>`, never by a repeated `ap status` or sleeping; between waits, at most one `ap status --brief` and stopped-unit reads.
- Stages do the work: start no subagent and write no page.
- Amend sends only the member a refusal or report names; past five refused pages in one plan, stop for design.
- Read store facts via a view (`ont render`) or `ap status`, never a custom search/parser.

## 3. Your own limits

- Own user-word reading, measurement, criteria, options, order, and judgment.
- Only the user supplies off-host facts, person-bound actions (login, payment), and acceptance of intent/irreversible risk (cutover, external writes, registrations, erasure); proceed on reversible work.
- Questions/suggestions are not decisions; separate user words from decisions.
- On stops/limits: halt effects, set hold, stop/redirect workers, confirm stop. Answer questions from source first, then note plan impact.
- Never reorder work for account usage limits: report immediately, keep plan order.
- Write code only <~30 lines or cross-repo contracts; scripts starting sessions or writing stores/services need review or disposable E2E run first.
- At worker end: record result, reconcile processes/builds/uncertain effects, close created tabs.
- Propose unasked when a step is suboptimal (what, evidence, effect, cost, undo).

| Mid-course | Goes to | Answer |
| --- | --- | --- |
| Objective change, irreversible step, passed budget | User | One typed message, recorded by `ap request` |
| `decision needed`, `page_cannot_hold`, a card the base contradicts, design gap | Design owner | One message; one `notes` line; no question to the user |
| Wrong page, platform defect, changed requirement inside the objective | Execution Lead | `references/page-looks.md` section 4 |

Bounds: a card at most 2,000 bytes; a consult at most five questions in one message; a workaround's expiry within 24 h; a re-plan inside the horizon and the confirmed objective; at most one re-look for three units of a wave; a cause met in three units is a finding; a unit blocked 4 h is reported to the user, no question; at 100 percent of a wave's budget tell the user, at 150 percent the wave holds until the user answers.

## 4. Where the state is

Store is home: lessons as `finding` (`kind: lesson`, closed with `prevented_by`); pages via `ap unit amend`; user words via `ap request`; incidents/holds/principles via `ont action apply` (`role: lead`: `open_finding`, `set_hold`, `record_principle`). Task dir: scratch only, no `STATE.md` or handoff file. Read views `principles`/`bottlenecks` via `ont render`. Claude Code code mode: one turn = one script (`CLI-RUNTIMES.md` section 12). End session when nothing runs, waits, or is owed. Next Lead may replace decisions with reason; user decisions/holds stay.
