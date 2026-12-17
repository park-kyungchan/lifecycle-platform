# DESIGN: the work method, the order of all remaining work, and the bottlenecks nobody had named (2026-12-17)

Design session opened by the owner (requests act-rq-075e615df8d980d2475304e6b2836cee, act-rq-bbd42217fe58a8fe1e75758af90999c0, act-rq-0394d660e559d2d218ac4469fbcbd5cf, act-rq-a184478ca00d92eceaaa657944ce47bf, act-rq-fa1e3bbd58a0637a5755c2ccce640978). Intent: work-consolidation. Code citations are at origin/main 14dcea69. Evidence files are in the task directory ws-work-consolidation/evidence/sweep-20261217/ (A.md services, B.md stage runs, C1b.md bounds, C2b.md failure paths, D.md corpus map, journal/, checks.jsonl), written by five read-only stages and spot-checked by the design Lead (nine code ranges and sixteen corpus ranges opened).

## 0. Verified facts (read 2026-12-17T10:27Z-10:45Z)

- F1 Cost by role, all time (ont fn sql_cost_by_role): lead 4,556 USD in 242 runs and 203,673 messages; reviewer 2,786 USD in 2,282 runs; implementer 1,918 USD in 893 runs; verifier 890 USD in 1,028 runs; writer 480 USD in 428 runs; fixer 148 USD in 216 runs. Lead sessions are 40% of 11,369 USD; the implementer, the only role that writes the change, is 17%.
- F2 Stage runs since 2026-12-10 (B.md): 1,289 runs, 202.7 stage-hours, 2.58 G recorded tokens, 94.2% of them cache reads. In the newest 600 streams, 435 runs made 1,904 test or check calls that took 86.5 hours; 339 of the calls ran a whole suite and took 39.1 hours. 360 tool calls ran longer than five minutes (68.8 hours).
- F3 Checks by host, 2026-12-10 to 12-17 (ont fn sql_waste): pc 1,399 checks in 448,226 s; github 1,401 in 163,076 s; local after pc_busy 31 in 45,785 s; local after pc_lost 20 in 36,536 s; cloud after pc_unreachable 81 in 22,896 s. checks.jsonl holds 1,550 whole-suite checks, 539 of them non-zero, and 489 repeats over 335 repository and head pairs (C2b.md item 1).
- F4 Merges, same window (ont fn sql_merge_flow): 275 landed (169 up_to_date, 106 machine_merge), 17 attempts not landed; installs within 15 minutes 252, over 15 minutes 12, over 30 minutes 11 (58,648 s).
- F5 CI, same window (ont fn sql_ci_flow): pull request seconds on the landed head 61,368, on heads that did not land 40,432, on superseded heads 14,534; job seconds python 83,293, test (unit-run) 80,318, test (run) 66,264, test (check) 63,253, test (tail) 46,131, lint 45,731.
- F6 Stop causes over 741 units (INVENTORY-reprioritize-20261217.md section 3): check_failed 56, no_pull_request 41, repair_refused 19, lead_rejected 12, page_cannot_hold 11, base_check_failed 10, verifier_failed 7, acceptance_failed 7, merge_conflict 6, head_not_seen 4.
- F7 Owed uses: 68 units (ont fn sql_units_owing_use, one row a unit), 22 of them in harness-waste-structure. The inventory's "1500" is not a count of units.
- F8 Live intents 27, open findings 92 (ap status --sql-brief). Merged units of the live intents: 155 on the platform itself, 54 on corpus, drive and credits, 18 on Academy work (7.9% of 227). Five Academy intents have no merged unit.
- F9 Services over 96 hours (A.md): ont-backup ended remote_copy_failed 13 times in a row (2026-12-15T17:00Z to 12-16T05:00Z) with no finding; ap-store-archive pruned 3,568 rows at 2026-12-16T04:10Z and then failed its off-host copy; ap-deliver's cloud member read unreachable in 567 of 581 passes that ended ok; 66 merge passes ran longer than the one-minute period (378 minutes, longest 825 s); every one of 1,139 orchestrator ticks reports status ok, three of them with a failed effect; seven run scopes ended by their runtime limit.
- F10 PostgreSQL gate (ws-postgresql-ontology-migration/RESULTS-wave2g.md): 11 of 21 functions over the limit; causes at engine/crates/ont-pg/src/ddl.rs:146-158 (180 partial expression indexes on one table), store.rs:822-834 (a head read planned on each call) and dialect.rs:1039-1060 (correlated subqueries over TOASTed jsonb).
- F11 Quota at 10:37Z (ap status --quota): Claude five-hour 80% and seven-day 41% left; agy Gemini weekly 24.7% and 3.6% on its two accounts; codex five-hour 56% and weekly 87%. The owner's word of 10:37Z: a Claude or agy window holds about five times a codex window, so percent alone does not rank pools.
- F12 This session's own sweeps: five codex stages took the codex five-hour window from 100% to 50% and the weekly from 94% to 87% in ten minutes; two of the first launches ended state ok with no tool call and a 58-token answer and were run again with a changed prompt.
- F13 Owner decisions that stand: a design session is opened by the owner only, policy.json unchanged for it; standing Leads are Opus, gemini-4-neon-high after it passes the Lead suite; the design Lead never runs as a stage and never reviews its own design; the method goes to content/skills/lead, its references/interview.md and one line of content/AGENTS.md section 2 (specs/content/agents-file.md R9 gate). No departure from them below.
- F14 Compiled waves so far merged three units (oec-first-gate, oec-skill-refit, ega-skill-rule); their bars and trips are ap-review-structure/DESIGN-wave9.md section 2 (W6, W7) and stay in force.

## 1. Use

First users: the general Lead (Opus) and the standing Leads who take the waves of section 4, then every later design session, which follows section 2.2 as its method. The run that proves use: wave A closes with stage test seconds a merged unit at half of F2's or less, and the first Academy wave under this order (epi-wave-1) is merged, installed and used with non-stage tokens a merged unit at 3M or less (W6 B3).

## 2. Decision

### 2.1 The diagnosis: parts built as readers, not wired as deciders

The host has a counterpart for nearly every part of Palantir's production agent system, and each stops at the same point: it reports, and the deciding path goes around it, through a Lead session or a repeated whole check.

| Palantir says | The host has | Where it stops short | What that costs |
| --- | --- | --- | --- |
| A durable step runs once, its result is kept in a ledger and replayed; a waiting agent holds no process (talk, palantir/talks/devcon6/devcon6-03-ZTw66mjYATo.md:79-84, :86-86); a session waits indefinitely for input (docs, palantir/docs/foundry/aip/agent-stack.md:32-36) | ap orchestrate with a ledger, steps and signals | The step API has no production caller; a started Lead reads its wave brief anew (crates/ap/src/orchestrate.rs:1477-1485, crates/ap/src/lead.rs:227-244); ledger and state are written apart (orchestrate.rs:944-974) | F1: the Lead session is the runtime, 40% of all cost |
| Success and failure counts, P95, 30 days of executions and a trace across functions, actions and models (docs, palantir/docs/foundry/aip-observability/overview.md:22-24) | ap watch, ap measure, ap status | A pass ends ok whatever its members did (crates/ap/src/deliver.rs:3877-3882, crates/ap/src/orchestrate.rs:2284-2287, deploy/ap-merge.service:14); six timers are outside the detector table (crates/ap/src/watch/detect.rs:34); no trace id anywhere | F9: a 13-hour backup outage, a dark cloud member and failed merges were seen by nobody |
| A release reaches an entity through a channel, promoted on measured healthy time; a failed plan suppresses and rolls back; a recall stops the roll-out (docs, palantir/docs/apollo/core/release-channels.md:13-32, palantir/docs/apollo/managing-release-channels/configure-promotion-pipeline.md:33-48, palantir/docs/apollo/core/plans-and-constraints.md:81-86, palantir/docs/apollo/recalling-releases/overview.md:13-19) | ap deliver, and deliver_apollo.rs with constraints, probes and recall | The plan is computed by ap deliver plan beside the install path, which does not read it (crates/ap/src/deliver.rs:3993-3999, crates/ap/src/deliver_apollo.rs:477-491); the control host is installed first, 132 times in 96 hours | One bad build of ap stops the pipeline that would repair it; ont-serve restarted 25 times |
| A suite of cases, targets and evaluators, run on a branch before it is published (docs, palantir/docs/foundry/aip-evals/overview.md:24-34, palantir/docs/foundry/aip-evals/run-suite.md:27-34) | evals/, ap evolve, eval_run | The qualification guard checks that an eval_run is cited, not its verdict (ci/check-policy-model-lists.py:95-102); a reject verdict of ap evolve exits 0 (crates/ap/src/evolve.rs:560-569) | A model or skill change can pass with a failing evaluation |
| An effect that fails is retried a set number of times and its history shows each evaluation, effect, time and error (docs, palantir/docs/foundry/automate/retries.md:75-80, palantir/docs/foundry/automate/history.md:19-23); effects run at least once (docs, palantir/docs/foundry/automate/effect-settings.md:55-65) | seven Automate rules | The fallback writes a line to an outbox no consumer reads (orchestrate.rs:2248); a failed use check is terminal without a finding (orchestrate.rs:2987) | F7: 68 uses owed; a use check that can never pass stayed unseen |
| Sessions of the fleet can be found, inspected and cancelled one by one (docs, palantir/docs/foundry/agent-manager/overview.md:22-27) | ap program status, ap orchestrate status | Sessions are never registered at a stage launch (crates/ap/src/run.rs:4280-4283 calls start_run only), so sql_open_sessions is always empty | A hung Lead waited 104 minutes unseen (finding wc-watcher-misses-hung-lead-task-20261216) |

Three bottlenecks follow, in order of cost.

- B1 Evidence of a check is not shared, so the same tree is tested up to eight times: at ready, by the implementer (the frame orders a whole check, crates/ap/src/unit/frames/implementer.md:13), by the unit driver (crates/ap/src/unit/drive.rs:3640-3664), by the verifier, by pull request CI, by the train's CI, by main CI and at install. A check run inside a PC stage leaves no ledger line, so the driver cannot reuse it (crates/ap/src/check/stage.sh:244-266, drive.rs:93-133). F2 and F3 are this.
- B2 A stop does not carry its cause from the place that decides it, and a stopped unit never starts again by itself (drive.rs:1371-1379, crates/ap/src/work.rs:955-974). A chance failure of pull request CI goes straight to the fixer and ends repair_refused (drive.rs:3985-3986, 4414-4434); a second sight of a known flaky test stops the unit although its rerun passed (drive.rs:3836-3843); ap status assigns the scope afterwards from a table (crates/ap/src/status.rs:1311-1330). Each such stop wakes a Lead.
- B3 Because of B1 and B2 the Lead is the scheduler, the retry policy and the health monitor. F1 is the bill. Adding rules for the Lead does not lower it; removing the reasons it is woken does.

Also found, smaller in cost and each with its fix in section 4: routing ranks pools by percent with no capacity and no expiry of a reading (ontology/work.schema.json:16241), which sent this very session to the smallest pool (F11, F12); token counts of a resumed agy run are added twice (crates/ap/src/run.rs:3018, 4077-4089, 4870: 154.17M recorded against 78.27M used); a typed use check is validated for its form only (orchestrate.rs:3159-3207); a run with no tool call is state ok (F12, run.rs:4167-4186); dispatch lets a younger unit pass an older one that waits on an overlap (work.rs:950-1062, 1431-1449) and generated files are exempt from overlap only as shared documents (work.rs:710-712); the merge train holds one lock over all trunks for a whole pass (crates/ap/src/merge.rs:2870-2876).

### 2.2 The method

Kept as decided (F13). Added by this pilot, each with its reason:

- M1 Gather before you read. A design session starts from deterministic reads (store functions, journals of every service, run records) and from read-only sweeps run as stages on the pool with the most room in absolute terms; each sweep answers one question in at most 200 lines with path:line, and the design Lead opens only the ranges it will cite. Reason: this session's five sweeps read about 16 M tokens of code and logs for 90 thousand tokens of output; the same reading in the design session would have cost the design model's window (F12).
- M2 Rank pools by capacity, not percent (F11). Until wave F puts a capacity weight on credit_pool, a Lead multiplies percent by 5 for Claude and agy and by 1 for codex; mechanical sweeps go to gemini-4-hydrogen, judgment sweeps to gemini-4-neon, codex is kept for cross-family review.
- M3 A design hands over invariants and free choices. For each wave: its mode, a brief of unit rows (objective, cause at path:line, check, write set), the invariants an execution Lead may not change, the choices left to it, the bar that closes it and the trip that stops it. Reason: with these named, "a design change returns as a question to design_lead" has an edge a Lead can see.
- M4 Unit pages are written when the wave opens, by the Lead that runs it (compiled waves: by the general Lead), not by the design session. Reason: a page cites lines; lines move with every merge before the wave (F4: 39 merges a day), and a design model writing 1,700-line pages is the costliest writer on the host.
- M5 A question to design_lead never blocks a wave: the asking Lead defers that unit with its default recorded and goes on. With no design session open, the general Lead answers only where the design's text decides; the rest waits for the owner's next session.
- M6 At most three execution waves live: one standing platform wave, one compiled platform wave, one domain wave; a second standing wave needs the owner's word. One domain wave is always live while a domain intent is confirmed. Reason: F8, and the overload of 2026-12-15 (finding wc-parallel-lift-overloaded-both-hosts-20261215).
- M7 A new intent names the line of section 2.3 it joins or the intent it replaces. Reason: 27 live intents, 13 of them about the platform itself.
- M8 Findings are kept by cause, not by sighting: one finding a failing test name or a refusal code, seen again by see_finding_again; a finding whose cause a merged unit removed is closed by that unit (prevented_by). Reason: 34 of 92 open findings are single sightings of two causes; two open findings were already fixed in code.
- M9 Stop the line: a cause seen in three units inside 24 hours blocks the next ready of that repository until its fix is merged (W7 T6 becomes the rule for every wave).

Mode of a wave. compiled when every unit page holds without a question, write sets overlap only in a fixed order, each guarded head has its packet, and each use has a typed check that the installed CLI accepts in a dry run. standing (an Opus Lead) when the wave measures before it builds, when units share guarded files and their order may change, when a stop needs a judgment across units, or when it is the first wave of a new mechanism. A compiled wave that trips becomes standing.

Text for the units (three units; the AGENTS.md line is its own unit under the R9 gate):

- content/skills/lead/SKILL.md, section 2, design mode, three lines added: "Whole-host design (engine, door, cutover, breaking schema, guarded paths, the order of waves) is written in a design session the owner opens; no agent opens one and it runs no stage. Gather first: store functions and journals, then read-only sweeps as stages on the pool with the most absolute room (at most 200 lines each, path:line); open only the ranges you cite." / "Hand over each wave: mode (compiled or standing), unit rows (objective, cause at path:line, check, write set), invariants, free choices, bar, trip, kickoff. Pages are written by the Lead that runs the wave, when it opens." / "An independent reviewer that is not the design model attacks the design before the handover."
- The same file, execution mode, two lines added: "A change to a design invariant is not yours: ask_question to design_lead with your default, defer that unit, go on with the others. A choice the design left open is yours: record_decision (choice_where_silent)." / "With no design session open, the general Lead answers a question to design_lead only where the design's text decides it."
- content/skills/lead/references/interview.md, a new section 7 "The mode of each wave": the paragraph "Mode of a wave" above, M6 and M7.
- content/AGENTS.md section 2, one line: "Whole-host design is done in an owner-opened design session and handed over per wave as compiled or standing (skill lead, section 2); execution returns a design change as a question to design_lead."

### 2.3 The order: four lines, waves in each

| Line | Intent that holds it | Waves in order | Mode |
| --- | --- | --- | --- |
| Pipeline | unit-pipeline-trust (takes in cicd-merge-lifecycle, the rest of harness-waste-structure and of pc-first-placement, and the CI/CD pre-analysis) | 0 data safety, A stage time, C flow, G Lead runtime | 0 small lane; A, C, G standing, one at a time |
| CI/CD | unit-pipeline-trust, wave D | D CI/CD refit | standing, the CI/CD session the owner already runs, if the owner says so (section 6) |
| Truth | ops-health-truth (new), then lifecycle-status-surface, usage-metering, ontology-engineering-capability, release-promotion (new) | B health truth, B2 status page, F quota and measure truth, I evaluation gate, R release promotion | compiled, one at a time |
| Domain | edu-paper-identity, edu-exam-lms-write, edu-studyreport-create, edu-decision-evidence, edu-math-theory-corpus | epi-wave-1 now, then one wave an intent in that order | compiled |

PostgreSQL (wave E, the read-speed page of RESULTS-wave2g.md HANDOVER) is a standing wave of its own and waits until wave A closes, because it would be a second standing wave on the scarcest pool and no domain use waits for the cutover (section 6, Q3). agent-identity-scoping's four drafts wait for wave C (they overlap its files). Owed uses are read in one pass by the general Lead (section 4, U).

### 2.4 The CI/CD direction

- C1 One authority for a whole suite: GitHub CI on the tree, and for a merge the train's CI on the real merge tree. The host stops running whole suites inside stages. ap check on the host keeps the acceptance commands and the tests of the changed crates and files; the driver takes the whole-suite verdict from the pull request's CI, which it opens as a draft early so CI runs beside the verifier. This changes pc-first-placement's "every check runs on the PC" to "every scoped check": a departure, the owner's to accept (section 6, Q5). Reason: F3 (the PC spends 2.75 times GitHub's seconds for the same count of checks, and a fallback check on the control host takes 25 to 30 minutes) and F2.
- C2 Evidence once: every place that checks writes, and reads before it runs, one record keyed by repository, tree and command with its conclusion and failing names; ci/tree-checked.sh:96,119-135 already does this for main. A tree that passed is not run again anywhere (F3: 489 repeats).
- C3 Flakes have one ledger by test name over host and CI (checks.jsonl gains failing names), and a quarantine file in the repository: a test with two chance failures in seven days enters it by a rule's pull request, is retried in process and reported without blocking until its date; more than five quarantined tests in a repository trips M9. The three tests still failing by chance at main (crates/ap/tests/deliver.rs:7104 and the two named in the pre-analysis T2) and the Academy record_backend test are fixed first.
- C4 The train: one lock a trunk, at most one candidate a trunk a pass, a read error is that trunk's outcome (merge.rs:2870-2965). A pull request's superseded heads are cancelled (F5: 14,534 s), the python job is split, the engine build is cached by engine tree.
- C5 lead-review gets a second producer on the PC and a break-glass that records an owner_word instead of a hand edit of the ruleset (36 of 100 Academy pushes were bypasses). Dependabot: one grouped pull request a week, admitted with author family bot for manifest-only diffs, one reviewer, CI green, approval by policy.
- C6 CI covers what the direction ships: a PostgreSQL service job for ont-pg; the PII scan on docs-only pull requests of public repositories.

### 2.5 Rejected

- More rules for Lead sessions, or a model that watches stages on a timer: it treats B3 with itself.
- Moving every check to the PC with more capacity: F3 shows the PC path costs more than CI for the same verdict, and CI is the required check anyway.
- Writing all unit pages now: M4.
- One wave of several intents: W1 of DESIGN-wave9 stands.
- Starting PostgreSQL wave 2h and wave A together as two standing waves: M6 and F11.

## Ontology

| Decision | Data | Logic | Action | Security | Answered by |
| --- | --- | --- | --- | --- | --- |
| Is this wave compiled or standing? | wave (mode in its notes until a property exists) | the mode rule of section 2.2 | open_wave, block_wave | role lead; a design session by the owner's word only | `ont fn sql_wave_brief` |
| Whose fault is this stop, and does it need a Lead? | unit stop detail, scope set where the stop is decided | drive.rs stop sites; diff and page go to a Lead, platform, chance and base resume | stop_unit, ready by the dispatcher | role driver | `ont fn sql_stop_disposition` |
| Did this service pass do all of its work? | a pass outcome with one result a member (schema proposal owed by wave B's Lead, skill ontology-engineering, before its plan) | ok, degraded or failed from the members; two degraded passes open a finding | record by the service; open_finding by watch | roles deliver and watch | gap oht-pass-outcome |
| Which pool has the most room? | credit_pool with a capacity weight; a reading past its reset is no reading | remaining percent times weight | the quota feed | policy.json holds the weights (owner) | `ont fn sql_route_model` |
| Has this tree passed this command? | check_run keyed by repository, tree and command, with conclusion and failing names | reuse before run | record_check_run from stage, driver, CI | role of the caller | `ont fn sql_check_host` |
| Is this unit's use proven? | unit use with a typed use_check | accepted at plan only after a dry run of the installed CLI; a refusal at run opens a finding | record_use | role rule | `ont fn sql_units_owing_use` |

## 3. Invariants, each with its check

- I1 No whole suite runs inside a stage. Check: over a wave's streams, zero tool calls whose command is the whole check (the script of B.md); the frames hold no such order.
- I2 A tree that passed a command is not run again for that command. Check: zero later passes on a repository, head and command already passed in checks.jsonl.
- I3 A stop of scope platform, chance or base wakes no Lead and burns no author turn. Check: ont fn sql_unit_trace of such a unit shows no Lead action between stop and resume; a test for each stop site.
- I4 Nothing is pruned before its off-host copy is verified. Check: a test of scripts/ap-store-archive with a failing copy leaves every row.
- I5 A pass whose member failed does not end ok. Check: a test a service with one failing member; on the host, a seeded unreachable member opens a finding within two passes.
- I6 The design model runs no stage and reviews no design of its own; a design session is opened by the owner. Check: run records hold no stage of that model; the review record of this design names another model.
- I7 At most three execution waves are live and one of them is a domain wave while a domain intent is confirmed. Check: ap program status.
- I8 A wave's bar is read from store functions and run records, never from a Lead's report. Check: the wave result names the function calls.

## 4. Waves in order (unit rows; pages by the Lead that runs the wave)

Wave 0, data safety, today, lane small, the general Lead. (1) scripts/ap-store-archive prunes only after copy_off_host verified (lines 743-746 before 768-771 today). (2) Two failed off-host copies in a row open a finding and the copy's diagnostic is kept without secrets (scripts/backup-store.sh:219,241; crates/ap/src/watch/detect.rs:30,1081). (3) Close what is already fixed: findings oec-design-bytes-60k-blocks-ready-20261215 (crates/ap/src/unit/object.rs:43-46,1677-1682), oec-deliver-missing-accepted-by-20261215 (deliver.rs:1931-1974), wc-f-pc-checks-no-poppler-20261217 and question q-owner-pc-poppler-20261217 (installed, read back 08:56Z), wc-fable-not-in-policy-models-20261214 (replaced by F13).

Wave A, stage time, standing. Bar: stage test seconds a merged unit at half of F2's or less over ten merged units; I1 holds; no verifier Bash call over ten minutes. Trip: W7 T1 to T5. Rows: A1 frames: the implementer and the fixer run the tests of what they changed, the driver owns the whole verdict (unit/frames/implementer.md:13, fixer.md:10). A2 the PC stage check writes the ledger line the driver reads (check/stage.sh:244-266; drive.rs:93-133, 3640-3664). A3 a failed pull request CI is rerun once by failed job and attributed before a fixer is asked (drive.rs:3985-3986, 4447-4459). A4 a second sight of a flaky test whose rerun passed does not stop the unit (drive.rs:3836-3843). A5 placement of a verifier reads the commands its questions name, and the Bash bound is by role (unit/drive.rs:4249-4259; run/pc.rs:327-333, 461-482; run.rs:3346). A6 a stage run with no tool call is not ok for a role that must read (run.rs:4167-4186). A7 a fallback or an account rotation runs inside the call's one deadline (run.rs:4770-4832). Invariants: specs first as [draft] for A1, A3, A4; no change of the review rule. Free: order, test design, the scoped-test selection.

Wave B, health truth, compiled, intent ops-health-truth. Bar: I5 on the host; a seeded failure of each service opens a finding within two passes. Rows: B1 the pass outcome and its view (schema proposal first). B2 deliver's exit and the detector read every member (deliver.rs:3877-3932; watch/detect.rs:232). B3 a merge pass that did not land its candidates is not success to its service (merge.rs:2960; deploy/ap-merge.service:14); rs-merge-audit joins here. B4 the tick reports degraded with its failed effects; the outbox has a reader and an age (orchestrate.rs:2248, 2284-2287). B5 the timer table holds every timer (watch/detect.rs:34); the credit feed marks a pool it could not read (scripts/ap-credit-feed:373). B6 a use_check is dry-run against the installed CLI at plan, and a refusal at run opens a finding (crates/ap/src/wave.rs:738-752; orchestrate.rs:2987, 3159-3207). B7 run records left running are reconciled with their scopes (run.rs:3603, 3820, 4219).

Wave epi-wave-1, domain, compiled, now: the plan evidence/plan-epi-wave-1.json as it stands.

Wave C, flow, standing, after A. Bar: I3; no ready unit waits while a younger overlapping unit starts (a replay of the journal of 2026-12-14); Lead actions a merged unit at half of the baseline read at its open. Rows: C1 the oldest waiter reserves its paths (work.rs:950-1062, 1431-1449). C2 generated files (content/SHA256SUMS, map.json's generated part, the corpus sums) are declared with their generator and regenerated at the base update, not serialized (work.rs:710-712; drive.rs:4888-4973; host/etc/agent-platform/policy.json:66-83). C3 the stop scope is set at the stop site and platform, chance and base stops resume by the dispatcher (drive.rs:1371-1379; work.rs:955-974; status.rs:1311-1330); no_pull_request and head_not_seen retry publication without the author (drive.rs:2532-2545, 3405-3425). C4 the train as C4 of section 2.4. C5 the retry marker is written before a launch (work.rs:930, 996-1026). Then agent-identity-scoping's drafts and upt-again-cap.

Wave D, CI/CD, standing, section 2.4 C1 to C6 in that order; its first unit is the four flaky tests. Bar: pull request seconds on heads that do not land at half of F5's; zero chance failures of the four tests over 200 runs; I2.

Wave B2, the status page (lifecycle-status-surface), compiled, after B: the page renders the pass outcomes, the waves with their bars, owed uses by kind, and acts owed by the owner with their due times (findings oec-drill41-q1, q5, q6).

Wave F, quota and measure truth, compiled, intent usage-metering. Rows: capacity weight and expiry in routing (work.schema.json:16241; crates/ap/src/watch/quota_feed.rs:193-215; crates/ap/src/status/quota.rs:972-1140); the agy resume count (run.rs:3018, 4077-4089, 4870) and the token renewal (run.rs:2382-2395); elapsed time over attempts and PC CPU (run.rs:2476-2512, 3603, 4799-4820); ont fn cost and share, which fail function_failed today; the measure pass's repeated record_check_run; rs-pacing-policy.

Wave E, PostgreSQL read speed, standing, after A: the page of RESULTS-wave2g.md HANDOVER; the cutover stays the owner's act.

Wave G, Lead runtime, standing, after C. Bar: Lead share of cost over seven days under 25% (F1: 40%); non-stage tokens a merged unit at 3M or less. Rows: ledger recovery is authoritative (orchestrate.rs:944-974, 1235-1237); a stage launch registers its session (run.rs:4280-4283; work.schema.json:12168-12282); a Lead turn resumes from its step record instead of reading the brief anew (lead.rs:227-244); a start is counted after the launch succeeded (orchestrate.rs:5544-5549); the tick's budget covers its waits (deploy/ap-orchestrate.service:8; orchestrate.rs:4094-4114).

Wave I, evaluation gate, compiled, intent ontology-engineering-capability: the guard reads the verdict of the cited eval_run (ci/check-policy-model-lists.py:95-102); a reject of ap evolve is a non-zero exit (evolve.rs:560-569); oec-qualified-models; the Lead suite run for gemini-4-neon-high (F13).

Wave R, release promotion, intent release-promotion, design first in a later session: the install path reads the plan it computes; a canary host and healthy time before the control host; installs batched; a build made once and installed as an artifact (section 6, Q-R).

U, owed uses, the general Lead, one pass before wave C: each of the 68 is run if its check is typed and the CLI accepts it, recorded if a named run already shows it, or dropped with none: and the reason; none stays as free text.

## 5. Undo

Every row is a pull request reverted by a pull request. Points after which undo needs more: the pass-outcome schema of B1 (a schema plan back), the capacity weight in policy.json (the owner's file), the frames of A1 (reverting brings whole suites back into stages at once). The intent merges of section 2.3 are undone by re-opening the parked intents: nothing is deleted.

## 6. Open points only the owner can decide (each with the default this design proceeds on)

- Q1 Merge cicd-merge-lifecycle, the rest of harness-waste-structure and of pc-first-placement and the CI/CD pre-analysis into unit-pipeline-trust. Default: yes.
- Q2 One domain wave always live, epi-wave-1 now, then edu-exam-lms-write, edu-studyreport-create, edu-decision-evidence, edu-math-theory-corpus. Default: yes, that order.
- Q3 PostgreSQL wave E waits for wave A to close. Default: yes.
- Q4 The CI/CD session the owner runs takes wave D by a kickoff. Default: yes.
- Q5 GitHub CI is the whole-suite authority and stages run scoped tests only (C1). Default: yes.
- Q6 The owner's acts that no agent can do: rotate the two credentials of findings watch-triage-98b95742b121a128 and watch-triage-ba3a9d26480fe808, and decide the six session records of the watch-transcripts findings. Default: asked as parked acts with command, read-back and undo.
- Q-R Whether a release is built once in CI and installed as an artifact. Default: decided in the design session of wave R.

## 7. Least sure of

- C1's saving assumes pull request CI stays near its p50 of 4 minutes when it becomes the only whole-suite run; the scoped-test selection of A1 may let a regression reach CI later than today. Break this first.
- B1's schema: whether a pass outcome is a new object type or a use of check_run. Left to the proposal.
- F1 is all time and by price list; its share over the last seven days was not read (ont fn cost fails).
- Sweep counts marked not verified in the evidence files stay not verified here: frequencies of single dropped-error sites, and why the installed CLI refused one use check.
- Whether three live waves is the right number for the two hosts; W7 T5 is the guard.
