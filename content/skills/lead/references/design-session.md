# Design session and wave handover

Read when designing whole-host work, opening/handing over a wave, or resolving a design question mid-wave.

## 1. Who designs

Whole-host design (engine, door, cutover, breaking schema, guarded paths, wave order) runs in an owner-opened design session (no agent opens one). Its model runs no stage and never reviews its own design; an independent cross-family reviewer attacks the design before handover and again after revision.

## 2. Gather before reading

1. Pools: `ap status --quota | scripts/pool-room.py` (ranks by remaining % x policy capacity, never % alone) and `ont fn sql_pool_daily_share <<< '{}'`.
2. Measures: `ap status --sql-brief`; `ont fn` `sql_cost_by_role`, `sql_waste` (`{"parameters":{"since":"<iso>","until":"<iso>"}}`, `[since, until)`; its `checks_by_host` rows ended with the CI ingest), `sql_merge_flow`, `sql_relevels` (`since`/`until`), `sql_units_owing_use` (advisory), `sql_open_questions`, `sql_pace` (`{"parameters":{"pool":"<pool>"}}`).
3. Evidence: `scripts/journal-extract.sh <evidence-dir>` and bounded read-only `scripts/sweep.py` sweeps (low tier for counts, high tier for judgment; guard short window; change prompt rather than retrying unchanged).
4. Read answers, then open only ranges a decision rests on; never dump unit descriptions or full JSON answers.

## 3. Handover & wave modes

- Handover specifies: mode, unit rows (objective, cause `path:line`, check, write set), fixed invariants, Lead choices, bar + measuring call, stop trip, kickoff. No unit pages in handover (written at wave open after re-reading cited ranges: by general Lead for `compiled`, by wave Lead for `standing`).
- Parallel waves declare file ownership first; the dispatcher serializes overlapping units (`ont fn sql_write_set_overlap <<< '{}'`, advisory only — concurrency/isolation rules still apply).
- **`compiled`**: unambiguous pages, fixed write-set order, guarded packets ready, typed `use_check`.
- **`standing`**: measures before building, shared guarded files, cross-unit stop judgment, external writes, or new mechanism (a tripped `compiled` wave becomes `standing`).
- Concurrency: one standing platform, one compiled platform, one domain wave under general Lead; an extra standing wave needs owner word + separate intent (two standing Leads cannot hold one intent).

## 4. While executing & store discipline

- Design invariant blocker -> `ask_question` to `design_lead` with default; defer unit, record answer in `notes`, continue others. Open design choice -> `record_decision` (`choice_where_silent`). With no design session open, wait for owner unless general Lead cites deciding `path:line`. Read bars from named calls or kept offline proofs.
- Full Ids for ref params (`ONTOLOGY-USE.md`); test one action before batching.
- Confirmed defect -> `open_finding` (`path:line`; repeat -> `see_finding_again`); dispose via `plan_finding_as_intent`/`plan_finding_as_unit`/`close_finding`/`dismiss_finding`.
- Owner default decision -> `ask_question`; irreversible act or one needing owner word -> parked act with command, readback, undo, done only on owner's verified word (`references/owner-word.md`). Same cause in 3 units within 6 h blocks next ready on that repo (except the fix unit).
