# Judging: designs, specs, units and findings

Read to write/attack a design, judge a unit, triage findings, take over, pick tiers, ask a question, or record a result.

## 1. Design vs Spec, and the design attack

Every `objective` intent needs a reviewed Design linked via `ap intent` JSON `op: design` before `ap unit ready` / `ap unit review` (`design_missing`, `design_not_reviewed`; `specs/ap/unit.md` R53). Check table syntax first via `ap intent check-design <abs-path>` (structural only — does not verify symbol liveness or approve intent).

- **Design (HOW)**: `docs/designs/<topic>.md` (`<owner>/<repo>:<path>[@<sha>]`; or task-dir `DESIGN-<topic>.md`).
- **Spec (WHAT)**: `specs/<area>/<name>.md` — EARS contract, refusal codes, `- R<n>:` (`[draft]` allowed spec-first; code PR drops `[draft]` and cites `spec: specs/ap/<file>.md#R<n>`).
- **Entry modes**: `Requirements-First` (Spec -> Design, product) or `Design-First` (Design -> Spec, infra).

Required Design sections: `0.` verified facts, user decisions/plan rows, and departures from today's reads (never from memory), `1.` use (first user/route/run), `2.` decision + rejected alternatives/non-goals + `## Ontology` 6-column table (use `ontology-engineering` for schema changes; gaps in its `references/engine-map.md` are findings), `3.` invariants + executable checks + crash-walk, `4.` ordered PRs, `5.` undo + migration point, `6.` open owner points, `7.` least sure of. Principles: one implementation, one authority per fact, one effect shape (record attempt, refuse while open -> perform once -> read target -> close), proportion.

**Design attack** (fresh cross-family reviewer via `ap run` / `ap unit review`; give path, revision, boundaries, <=4 ROUTES.md `path:line` ranges; read-only, no memory/subagent): test decisions/plan rows, re-verify section 0 facts, break invariants with counterexamples/crashes. First line `Verdict: sound | sound with changes | unsound`, then `Counterexamples`, `Departures from decisions and plan`, `Wrong facts`, `What the design does not answer`, `Not verified`; Lead rewrites the Design. Whole-intent designs (>~10 units, store, delivery, login) get a second pass.

## 2. What blocks & judging accepted units

- Blocking needs a command/test + reachable path; always blocking: data loss/exposure, unguarded irreversible effect, gained effect/credential/bypass, check changed outside write set. Never add a commit to a verifier-accepted head.
- Machine checks before reading. `plain` merges on verifier accept; `contract` auto-approves unless guarded; guarded heads and all `effect` units stop at `accepted` (`waits lead: approve`) -> read production diff, then `ap unit approve` (reason) or `ap unit reject`. Single-unit accepts do not prove integration: run one real E2E use first.

## 3. Stopped units, triage, and tiers

- `ap status <key>` names cause; class by `references/page-looks.md` section 4 (class (a): Lead fixes write-set cause under ~30 lines directly, else `ap unit amend` + `ap unit run`; one repair; second stop in same area -> redesign; answer `page_cannot_hold` by amending page, never weakening rules).
- Treat structures adversarially (live routes, consumers, size, check-to-merge latency); if a plan balloons past user words, pause dispatch. Hand off to fresh Lead before context bottlenecks (never mid-effect: credential creation..readback, half-read `effect` verdict, post-handoff effect) with next action + check, prohibitions, unverified items.
- Every finding gets one disposition (decide now, unit, later point, keep with reason). User correction -> update owning file; second repeat -> `evals/lead/` case. Broken rule -> add a check, not prose.
- Tiers (`policy.json` `routing.map`): `High`/large/verifier use large row or above; effort <= `high`.

## 4. Questions, results, and function-before-file

- **Question**: `ont action apply` `ask_question` (`question`, `from`, `to` `user`|`design_lead`, `class`, `text`, `intent`/`wave`/`unit`, `default_answer`, `due_at`); never a QUESTIONS section.
- **Result**: `ont fn sql_wave_result <<< '{"parameters":{"wave":"<wave>"}}'`.
- **Live functions** (`ont fn`): `sql_wave_exceptions`, `sql_next_units` (advisory), `sql_stop_disposition`, `sql_write_set_overlap` (advisory — keep concurrency/lease rules), `sql_units_owing_use` (advisory — keep closeout gate), `sql_waste` (`since`/`until`, `[since, until)`), `sql_pace` (`pool`), `sql_pool_daily_share`, `sql_active_suppressions`, `sql_wave_brief`, `sql_wave_result`. Not yet built, never called: `sql_decisions_due`, `sql_approval_route`, `sql_precedents`.
- **Kickoff**: `ont fn sql_wave_brief <<< '{"parameters":{"wave":"<wave>"}}'`, `sql_pace` / `ap status --quota`, open questions.
