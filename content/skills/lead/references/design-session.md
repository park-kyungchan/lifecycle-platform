# The design session and the handover of a wave

Read when you design work that touches the whole host, hand a wave over, open a wave, or meet a design question while executing.

## 1. Who designs

Whole-host design (engine, door, cutover, breaking schema, guarded paths, the order of waves) is written in a design session the owner opens. No agent opens one. Its model runs no stage and reviews no design of its own; an independent reviewer of another model attacks the design before the handover, and the revision is attacked again.

## 2. Gather before you read

1. Pools: `ap status --quota | scripts/pool-room.py` ranks by remaining percent times the capacity of the policy file. Never rank by percent.
2. Measures: `ap status --sql-brief`; `ont fn` `sql_cost_by_role`, `sql_waste`, `sql_merge_flow`, `sql_ci_flow`, `sql_relevels` (`since` and `until`), `sql_units_owing_use`, `sql_open_questions`.
3. Evidence: `scripts/journal-extract.sh <evidence-dir>` (journals of every service, transient units, the check and merge ledgers).
4. Sweeps: one question a sweep, run as read-only stages by `scripts/sweep.py` on the pool with the most room; counting goes to the low tier, judgment over code to the high tier. A prompt names the evidence paths, what is known, a scratch directory for its scripts, and the answer's form: first line, a line limit, cause at `path:line`, cost, smallest fix, "not verified". The script guards the pool's short window and flags a run that did no work: change that prompt, never rerun it unchanged.
5. Read the answers, then open every range a decision rests on. Cut every output line; print no unit description and no whole JSON answer.

## 3. Hand over each wave

- Mode, unit rows (objective, cause at `path:line`, check, write set), the invariants the execution Lead may not change, the choices left to it, the bar with the call that measures it, the trip that stops it, and a kickoff.
- No unit pages: the Lead that runs the wave writes them when it opens, after reading each cited range again.
- Waves that run side by side name which wave writes which files first; the dispatcher makes an overlapping unit wait, the naming avoids the wait.

## 4. The mode of a wave

- `compiled`: every page holds without a question, write sets overlap only in a fixed order, each guarded head has its packet, each use has a typed `use_check`.
- `standing` (a Lead of the class the policy file names): the wave measures before it builds, units share guarded files and their order may change, a stop needs a judgment across units, a unit writes outside the host, or the mechanism is new. A compiled wave that trips becomes standing.
- Live at once under the general Lead: one standing platform wave, one compiled platform wave, one domain wave. One more standing wave only as a session the owner runs by the owner's word, under an intent of its own (two standing Leads cannot hold one intent). A new intent names the line it joins or the intent it replaces.

## 5. While executing

- A design invariant is not yours to change: `ask_question` to `design_lead` with your default, defer the unit, go on. Units that depend on it wait on it; the rest of the wave goes on. In a standing wave you write the pages when you open it, as design mode does.
- A choice the design left open is yours: `record_decision` (`choice_where_silent`); the general Lead reads these against the invariants at the wave's close.
- With no design session open, a question to `design_lead` waits for the owner's next session, unless the general Lead answers it by citing the design line that decides it (`path:line` in the answer; read again at the wave's close).
- A bar is read from its named call or a kept offline proof, never from a report.

## 6. The store makes the order a fact

- A reference parameter is a full Id (`ONTOLOGY-USE.md`); apply one action and read its answer before a batch.
- Every confirmed problem: `open_finding` with its cause at `path:line`. Every finding: `plan_finding_as_intent` to its owner, `close_finding` with the lines that fixed it, or `dismiss_finding` with a reason. Open then means: nobody owns this yet. One finding a cause; a later sighting is `see_finding_again`.
- Every decision of the owner: `ask_question` with a default; a parked act with its command, read-back and undo.
- A cause seen in three units within six hours blocks the next ready of that repository, except for the unit that fixes it.
