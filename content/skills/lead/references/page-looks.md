# Page looks

Read in design mode at `ap unit add` of a unit of class `contract` or `effect`, when `ap unit write` ends and before `ap unit ready`; in execution mode at a bottleneck and at a wave's end.

## 1. When a page is looked at

`ap unit write <key>` looks at the page it wrote (`specs/ap/unit-write.md` R9). After its `accept`, make the unit ready (`ap unit ready <key>`) and start no look. Start a page look (`ap unit review <key>`) only after you amended a field of the page yourself (`ap unit amend`), or with `--again <reason>` (the member `again`) whose reason names the fact that moved since the closed look: a base commit, a merged dependency, a design line. Without it, a look at a digest that has a closed `accept` or `repair` is refused `already_reviewed`.

## 2. The card

At `ap unit add` of each unit of class `contract` or `effect`, the design owner (who wrote the design the intent links) writes the unit's readings card into its `notes`: lines `<owner> <UTC time>: <kind>: <text>`, the kinds `Reading, Interface, Acceptance, Constraint, Spec, Write set`. The card is at most 2,000 bytes and holds no base line number, no `path:from-to` and no shell command. A fix unit's card comes from the owning intent's design owner. A unit with a card gets no consult before its writer.

The consult stays mid-course for three triggers: a report line `blocking <kind>: decision needed:`, a stop `page_cannot_hold`, and a card the base contradicts (a page naming a departure from a card line included). A writer's other choice comes to the design owner only as a look's `decision needed`. Bring them to the design owner in one message of at most five questions; the answer, one `<owner> <UTC time>:` line, goes into `notes` by `ap unit amend` before the writer starts again.

A unit lacks a card only when its `notes` hold none (a unit added before this rule): when it comes onto the horizon, the execution Lead asks its design owner for the card lines and amends them in once. A writer that a pass of `ap work` lists under `pages.not_restarted` (`specs/ap/work.md` R25) is no sign of a missing card: before `ap unit write` again, the execution Lead reads that unit's `notes` and asks for a card only where they hold none.

## 3. Before ready

Read `What I could not check` of the report that accepted the page. Each line that names a fixture, an install or a program's behaviour: run it where it changes nothing (a scratch store, a copy under `mktemp -d`) and keep its output, or write it into the `notes` for the implementer. Then `ap unit ready <key>`.

## 4. A bottleneck mid-course

The execution Lead classes each bottleneck found mid-course and resolves it:

- (a) wrong page: amend only the member the report names; the page is looked at again by section 1.
- (b) platform defect, whatever its size: a finding of kind `bottleneck` (`open_finding`) whose `evidence` names the workaround and an expiry within 24 h, or a fix unit (its card by section 2).
- (c) changed requirement: the user's words recorded by `ap request`; a page whose cited requirement was reworded since its accepting look is looked at again with `--again` naming it; inside the confirmed objective, a re-plan scoped to the horizon; an objective change goes to the user by the escalation table of `SKILL.md`.
- (d) design gap: the design owner by section 2's consult; a design change outdates the pages that rest on it.

A line that informs and decides nothing becomes a finding of kind `note`, never a `notes` amend of an accepted page. At a wave's end the execution Lead reports the wave's repair causes by `evals/readout.py --pages`: one row for each first blocking kind it prints, with its class (a) to (d), its count and the unit keys, in skill `report` form; `unmeasured` until that flag is merged.
