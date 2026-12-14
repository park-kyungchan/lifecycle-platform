# Judging: designs, specs, units and findings

Read when writing or attacking a design, separating Design from Spec, accepting or repairing a unit, triaging findings, taking over a task, hitting a second blocker in the same area, or picking tiers.

## 1. Design vs Spec, and the design attack

Every `objective` intent requires a reviewed Design linked via `ap intent` `design` before its units can pass `ap unit ready` or Lead `ap unit review` (`design_missing`, `design_not_reviewed`; `specs/ap/unit.md` R53). Separate **Design (HOW)** from **Spec (WHAT)**:

- **Design (`docs/designs/<topic>.md` versioned in the owning Git repository, linked as `<owner>/<repo>:<path>[@<sha>]`; a task-dir `DESIGN-<topic>.md` also accepted)**: captures HOW, in the sections below.
- **Spec (`specs/<area>/<name>.md` in the owning repository)**: captures WHAT — the verifiable contract, EARS-style requirements (`WHEN <condition/event>, THE SYSTEM SHALL <behavior>`), interfaces, refusal codes, and trace IDs (`- R<n>:`). A spec-first PR on `specs/ap/*.md` may mark an unimplemented requirement `- R<n> [draft]:`; its code PR removes `[draft]` and adds the test citation `spec: specs/ap/<file>.md#R<n>` (`ci/check-spec-trace.py`).
- **Dual entry modes**: `Requirements-First` (`entry_mode: requirements_first`) Spec, then Design (product/behavior); `Design-First` (`entry_mode: design_first`) Design, then Spec (infra/architecture/constrained systems).

Write section 0 of the Design first, from facts read or run TODAY with exact command or `file:line`; never design from memory:

```markdown
# DESIGN: <topic>
0. Verified facts; user decisions and plan rows on this topic, plus every departure.
1. Use: first user, route, and real run proving use.
2. Decision: chosen architecture; rejected alternatives and why; explicit non-goals.
   Ontology: the decisions this design adds or changes, each with its data, logic, action and security.
   Schema change: load the skill ontology-engineering; show the change to the user in that skill's references/proposal-form.md; a decision that its references/engine-map.md marks absent, or marks differs in a way the engine cannot hold, is a finding, not built around.
3. Invariants: each paired with an executable check; for effects, crash-walk between every two steps.
4. Pull requests in order: what each makes usable and its rough size in lines.
5. Undo, and the point after which undo requires a migration.
6. Open points only the user can decide.
7. Least sure of: what the reviewer should break first.
```

Design principles to verify:
- **One implementation**: reuse the existing engine, crate, contract or service; never rebuild it.
- **One authority per fact**: no mirror of Git, GitHub or filesystem state; derived stores rebuild rather than migrate.
- **One effect shape**: record attempt before effect (refuse while open); perform once on a fresh attempt; record outcome; close an open attempt only by reading the real target.
- **Proportion**: instruments stay smaller than what they measure; measure real services directly; build nothing for harmless incidents.

**Design attack** (fresh-context reviewer via `ap run` or `ap unit review` that did not write the Design):
- Give the design path, target code worktree/revision, read/call boundaries and up to four ROUTES.md (`OFFICIAL-DOCS.md` section 4) `path:line` ranges. Read-only outside output dir; scratch builds cleaned up; no memory tool, no subagent.
- Attack order: (1) test against every user decision and plan row (unnamed departure = finding); (2) re-verify every section 0 fact (wrong or unread today = finding); (3) break each invariant with counterexample inputs, event orders, or mid-step crashes.
- First line: `Verdict: sound`, `Verdict: sound with changes`, or `Verdict: unsound`; then sections: `Counterexamples`, `Departures from decisions and plan`, `Wrong facts`, `What the design does not answer`, `Not verified`. Lead decides edits and rewrites the Design.
- Whole-intent designs (>~10 units, store, delivery or login path) get a second fresh-context pass before planning units.

## 2. What blocks

Blocking needs a command/test and what reaches it (Use, check, invariant, cited clause, crashing admitted input, present caller `file:line`); always blocking: data loss/exposure, unguarded irreversible effect, gained effect/credential/read/bypass, check changed outside the write set. A listed departure passes if fixed parts hold and nothing relied on changes. Else note. Never add a commit to a verifier-accepted head.

## 3. Judging an accepted unit

- Machine checks before reading: never leave a verifiable check to prose.
- `plain` units merge on verifier accept via `ap unit run`; Lead reads the report.
- `contract` units auto-approve under policy unless touching a guarded path; guarded heads and all `effect` units stop at `accepted` (`waits lead: approve`): Lead reads the production diff, then runs `ap unit approve` (with reason) or `ap unit reject`. A `sample:` finding asks Lead to audit a policy-approved merge.
- Single-unit accepts do not prove integration: run one real E2E use before building on merged units as a new base, and pin/execute cited contracts in their consumers.

## 4. Judging a stopped unit

`ap status <key>` names the cause; class it by `references/page-looks.md` section 4. Allow one repair. Class (a), a wrong page: Lead fixes directly a cause in the unit's own write set under ~30 lines, else amends the page (`ap unit amend`; a page look only for a unit without a repository) and re-runs `ap unit run`; classes (b) to (d) follow that section. Answer `page_cannot_hold` by amending the page, never by weakening a rule. A second stop in the same area ends the unit for redesign (section 5).

## 5. Evaluation and triage

Treat existing structures adversarially: measure live routes, consumers, size by language/crate and check-to-merge latency. Ask: who uses it today, what it duplicates, what is out of proportion, what is dead. If a plan balloons past the user's words, pause dispatch and compare the cost-driving choice with the smallest native alternative. Record structural pivots with rejected alternative and undo, and report them next turn.

When your own context is the bottleneck, hand off to a fresh Lead (`lead` skill section 2), never mid-effect (between credential creation and readback, an `effect` verdict half-read, or with an effect after the handoff). Self-check the handoff prompt (next action + check, prohibitions, unverified items, worker-selection file); fix gaps in the docs and log it in `open_finding`.

Every finding gets one disposition: decide now, unit, named later point, or keep with reason. On a user correction: find the exact scope, update the single owning file, confirm the delta in one sentence; a second repeat becomes a Lead eval case (`evals/lead/`). When an existing rule was broken, build a command or check instead of adding another prose sentence.

## 6. Implementer tiers

A `High` unit, a large unit and every verifier take the large row of `routing.map` (`policy.json`) or above; only a narrow small unit its checks decide may take the small row. Effort <= `high` (`routing.implementer_efforts`).
