# Judging: designs, specs, units and findings

Read to write or attack a design, judge a unit, triage findings, take over, pick tiers, ask a question or record a result.

## 1. Design vs Spec, and the design attack

Every `objective` intent needs a reviewed Design linked via `ap intent` `design` before its units pass `ap unit ready` or Lead `ap unit review` (`design_missing`, `design_not_reviewed`; `specs/ap/unit.md` R53). Keep **Design (HOW)** and **Spec (WHAT)** apart:

- **Design** (`docs/designs/<topic>.md` in the owning repository, linked `<owner>/<repo>:<path>[@<sha>]`; a task-dir `DESIGN-<topic>.md` also passes).
- **Spec** (`specs/<area>/<name>.md` in the owning repository): WHAT — the verifiable contract, EARS requirements, interfaces, refusal codes, trace IDs `- R<n>:`. A spec-first PR may mark an unimplemented requirement `- R<n> [draft]:`; its code PR removes `[draft]` and cites the test `spec: specs/ap/<file>.md#R<n>` (`ci/check-spec-trace.py`).
- **Entry modes**: `Requirements-First` Spec then Design (product); `Design-First` Design then Spec (infra).

Write section 0 first, from facts read or run today (command or `file:line`), never from memory:

```markdown
# DESIGN: <topic>
0. Verified facts; user decisions and plan rows on this topic, plus every departure.
1. Use: first user, route, real run proving use.
2. Decision: chosen architecture; rejected alternatives and why; explicit non-goals.
   Ontology: each decision added or changed, with its data, logic, action and security.
   Schema change: load the skill ontology-engineering; show the change in its references/proposal-form.md; a decision its references/engine-map.md marks absent, or differing in a way the engine cannot hold, is a finding, not built around.
3. Invariants, each with an executable check; for effects, crash-walk between every two steps.
4. Pull requests in order: what each makes usable, rough size.
5. Undo, and the point after which undo needs a migration.
6. Open points only the user can decide.
7. Least sure of: what the reviewer should break first.
```

Design principles to verify:
- **One implementation**: reuse the existing engine, crate, contract or service.
- **One authority per fact**: no mirror of Git, GitHub or filesystem state; derived stores rebuild, not migrate.
- **One effect shape**: record attempt before effect (refuse while open); perform once; record outcome; close an open attempt only by reading the real target.
- **Proportion**: instruments stay smaller than what they measure.

**Design attack** (fresh-context reviewer via `ap run` or `ap unit review` that did not write the Design):
- Give the design path, target worktree/revision, boundaries and up to four ROUTES.md (`OFFICIAL-DOCS.md` section 4) `path:line` ranges. Read-only outside the output dir; no memory tool or subagent.
- Order: (1) test every user decision and plan row (unnamed departure = finding); (2) re-verify every section 0 fact (wrong or unread = finding); (3) break each invariant with counterexample inputs, event orders, mid-step crashes.
- First line: `Verdict: sound`, `Verdict: sound with changes`, or `Verdict: unsound`; then `Counterexamples`, `Departures from decisions and plan`, `Wrong facts`, `What the design does not answer`, `Not verified`. Lead rewrites the Design.
- Whole-intent designs (>~10 units, store, delivery, login) get a second pass.

## 2. What blocks

Blocking needs a command/test and what reaches it (Use, check, invariant, cited clause, crashing admitted input, caller `file:line`); always blocking: data loss/exposure, unguarded irreversible effect, gained effect/credential/read/bypass, check changed outside the write set. A listed departure passes if fixed parts hold and nothing relied on changes; else note. Never add a commit to a verifier-accepted head.

## 3. Judging an accepted unit

- Machine checks before reading, none left to prose.
- `plain` units merge on verifier accept (`ap unit run`); Lead reads the report.
- `contract` units auto-approve under policy unless touching a guarded path; guarded heads and all `effect` units stop at `accepted` (`waits lead: approve`): Lead reads the production diff, then `ap unit approve` (reason) or `ap unit reject`. A `sample:` finding asks an audit of a policy-approved merge.
- Single-unit accepts do not prove integration: run one real E2E use before building on merged units, and pin/execute cited contracts in their consumers.

## 4. Judging a stopped unit

`ap status <key>` names the cause; class it by `references/page-looks.md` section 4; one repair. Class (a), a wrong page: Lead fixes a cause in the write set under ~30 lines directly, else amends the page (`ap unit amend`; a page look only for a unit without a repository) and re-runs `ap unit run`; classes (b)-(d) follow that section. Answer `page_cannot_hold` by amending the page, not weakening a rule. A second stop in the same area ends the unit for redesign (section 5).

## 5. Evaluation and triage

Treat structures adversarially: measure live routes, consumers, size and check-to-merge latency; ask who uses it, what it duplicates, what is dead. If a plan balloons past the user's words, pause dispatch and compare the cost-driving choice with the smallest native one. Record pivots with rejected alternative and undo.

When your context is the bottleneck, hand off to a fresh Lead, never mid-effect (between credential creation and readback, an `effect` verdict half-read, an effect after the handoff). The hand-over holds next action + check, prohibitions, unverified items.

Every finding gets one disposition: decide now, unit, named later point, or keep with reason. On a user correction: find the scope, update the one owning file, confirm the delta in a sentence; a second repeat becomes a Lead eval case (`evals/lead/`). A broken rule gets a check, not another sentence.

## 6. Implementer tiers

A `High` unit, a large unit and every verifier take the large row of `routing.map` (`policy.json`) or above; only a narrow small unit its checks decide takes the small row. Effort <= `high` (`routing.implementer_efforts`).

## 7. Questions, results and the kickoff

- **Question** to the design Lead or the owner: an object, never a QUESTIONS section. No `ap` verb: `ont action apply` of `ask_question` (`question`, `from`, `to` `user`|`design_lead`, `class`, `text`, `intent`/`wave`/`unit`, `default_answer` you go on with, `due_at`); past due it lists in `sql_wave_exceptions` as `question_due`.
- **Result**: `ap wave result <wave> --text` (`specs/ap/wave.md` R8; not in `ap --help`). A results file, when a kickoff asks, holds only what it does not: readbacks made, departures.
- **Function before file**: ask the function first; apply its next as given or refuse with a reason. Built: `ont fn sql_wave_exceptions`, `sql_next_units`, `sql_stop_disposition`, `sql_write_set_overlap`, `ap wave brief`, `ap wave result`. Not yet built, never called: `sql_decisions_due`, `sql_pace`, `sql_approval_route`, `sql_precedents`.
- **Kickoff**: `ap wave brief <wave> --text`, the pace line of `ap status --quota` (until `sql_pace`), the open questions as objects. A hand-over is the intent's notes plus these reads.
