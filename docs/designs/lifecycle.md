# The whole: one lifecycle over host, PC and cloud

In force since 2027-01-01, approved by the owner (act-rq-b31ba64b59ec1def577cab11e5922135). This is the only design of the whole. Read it before you design, build or delete anything that reaches beyond one component. Sections 1 and 3 say how it shall be, and much of it is not built yet: what exists today is the column "Where" of section 2, which `ci/test_design_page.py` checks, and what is missing stands in its last column.

## 1. The whole, as it shall be

1. The host is the **brain**. It remembers what people want, what was decided, what was done and what came of it. It can rise again on an empty machine, and that is rehearsed to the end.
2. PCs, rented machines and batch services are **hands**: lines in a list. They borrow an order and bring it back. If one vanishes, the order goes to another. The host calls the hands; no hand calls the host.
3. Each organisation has its own memory and its own decider. One engine and one set of words serve all of them, and no row crosses.
4. Work is a chain: a wish, a question and its answer, a criterion, an order, a change, a judgement, what is live, its use.
5. **The act is the record.** Every link is written by the program in which somebody acts anyway. Nobody fills in a form about a decision.
6. What comes back (a harm, a correction, a use) names its cause and is shown to whoever makes the next decision of that kind. First the past is shown; only what has proved itself runs by itself.
7. What cannot be undone stays with people, on one list that programs enforce. It guards against error, not against malice.
8. Every program is built the same way: one definition says who alone decides each fact and what it looks like. The store, the types of the code, the checks and the screens come from it.
9. A part that no program reads, or that nobody has used seven days after it landed, goes out again.

## 2. The table of facts

Each fact has one decider and one place. A copy elsewhere is made from that place, or goes. "Where" is what exists today: `type.property` of the work store (`ontology/work.schema.json`), a file of this repository (`#` names a member of a JSON file), or `github:pull_requests`. "Not there yet" is approved and not built; the number is the step of section 4.

| Fact | Who alone decides it | Where | Who reads it | Not there yet |
| --- | --- | --- | --- | --- |
| What is wanted | the person, by speaking | `request.words` | the Lead of the program | who spoke (2) |
| An answer in an interview | the one who was asked | `question.answer`, `question.choice`, `question.reason`, `question.options`, `question.seen`, `question.differs` | the design of that program | |
| What is expected of an answer, and until when | the Lead of the program | `decision.question`, `decision.expected`, `decision.due_at` | the Lead, on the day it is due | |
| A lasting wish | the owner | `principle.statement` | every session at its start | a correction rewrites the sentence it corrects, in the same act (3) |
| When a work is done | the decider of the program | `criterion.state` | the Lead; the morning message | |
| Who holds an order, and where | `ap run`, which admits a hand or refuses it | `run.host` | the Lead; the next hand | the program also chooses the hand, which today the caller names, and says why; a silent hand ends the run: today an author's launch on the PC ends when its link has been silent for three minutes, and tells its caller, and nothing gives the order to another hand; the first result that passes counts (4) |
| Which hands exist, what they may do | the owner admits them | `host/etc/agent-platform/policy.json#hosts` | placement, delivery, watch | a list of any length with the kinds machine and batch, where today only `pc` and `cloud` fit; its last contact in the same record (4) |
| Which changes are open | GitHub | `github:pull_requests` | whoever leads the program | shown by `ap status <program>` with why each stands still (3) |
| Whether a change is good | a fresh Opus that did not make it | `review.verdict` | the merge train | |
| Whether a loosened guard may pass | the owner, for each head | `owner_word.status`, `ci/gate-files.json` | `ap review close` | the Lead, in one sentence, for all that is not kept (1) |
| What stays the owner's | the owner | | `ap review close`, the merge train (`ap merge`) | the kept list, one file in each repository (1) |
| What is live | the installer that did it | `install.outcome`, `installed_artifact.sha256` | the Lead | one row for each thing that a repository installs, such as a program, its skills, its schema (3) |
| Which wish a change serves | the Lead, when the change is looked at | `merge.intent` | whoever asks what became of a wish | the request and the criterion (3) |
| Whether it is used, and whether it worked | the one who uses it, by using it | `criterion.evidence` | the Lead | use is written down by hand today; first and last use come from the action log of the program, and name the change (3) |
| Whether a decision did what was expected of it | the Lead of the program, who judges what is due at the start of each working day | `decision.outcome` | the next decision of that kind | the brief shows what is due; until it does, `ont fn sql_decisions_due` with the kind `judge_decision` lists it (2) |
| What harm came of it | who meets it | `finding.evidence` | the next decision of that kind | the cause: a change, a data file, an outside service, a wish misread, or not known (3) |

## 3. What is dear to turn back

- **A. Outcomes name their cause, and the act is the record.** Rejected: a richer decision form filled in by hand. Wrong if, after four weeks, fewer than half of the mends name a cause that a reader confirms.
- **B. One memory for each organisation, one engine, one set of words** (palantir/docs/foundry/ontologies/ontologies-overview.md:24-47). Inside one organisation, records about pupils stay in a store apart from the record of work, because every agent reads the record of work. That departs from Palantir, on purpose.
- **C. The brain calls the hands.** Palantir's environments call their hub; here that would open a way into the brain. Copied is the record of an environment (palantir/docs/apollo/core/environments.md:13-21), not the direction of the call. Wrong if a hand that is wanted cannot be reached from the host.
- **D. A contract begins in TypeScript** (palantir/docs/foundry/superrepo/core-concepts.md:31-39). The JSON that the engine installs is built from it and stays the boundary, so the choice can be turned; the types for TypeScript, Rust and Python are generated from that JSON. Today the platform writes the JSON by hand and generates Rust alone; step 2 brings the rest. The words of a choice are: seen, options, choice, reason, expected, check_on, outcome. Which program keeps which, and where, is the table below; a word that a program does not keep is named there, not left out. `ontology/work.schema.json` is not rewritten: only what is new is defined this way, the rest when it is touched. Wrong if a change of the schema costs a second builder more files than 13, the median of the schema changes of December 2026.

### The seven words in the five programs

Host's column is the schema of version 66. The others are designs of 2027-01-01, not built; the Lead of each program mends its column when it builds.

| Word | host: `question` | academy: `lesson_decision`, version 8 | studio: `decision` | learning: entry `exam` (the page chooses, no person) | phone: the broker's record of an approval |
| --- | --- | --- | --- | --- | --- |
| seen | `seen` (who proposed, what speaks against it, the way until now), `given` | `seen` | the version of the plan and the warnings on the screen | `kind`, `seed`, `trade` | the digest of receiver and text |
| options | `options` | `options` | what the program offered, with what it computed for each | not kept: follows from what he has met | not kept: always approve or reject |
| choice | `choice`, `pressed` | `choice` | the press | the kind that came | approve or reject |
| reason | `reason`, his own words | `reason`, `reason_code`, or nothing | one of six buttons, or "not said" | `rule`, why the page brought it | not kept: the key of his request, where there is one |
| expected | `decision.expected`, by `decision.question`; of an item that is a criterion: its `statement` and `check` | `expected`, may be absent | computed from the choice | not kept: one sentence for all rows | not kept |
| check_on | `decision.due_at`; a criterion has no day | `check_on`; else the next lesson or test | computed: the last minute at which it shows | not kept: follows from what he has met | not kept |
| outcome | `decision.outcome`, `outcome_note`, `outcome_at`; of a criterion `state`, `evidence`, `checked_at` | computed; stored only when the teacher corrects it | computed: as expected, otherwise, not known | `place`, `why`, `ok` | the result of the effect |

- Expected and outcome are on trial. On 2027-01-29 the count decides over the decisions of the work store that name a `question`: when there are fewer than five, or when fewer than half of those due by that day have an `outcome`, the half of these words with expected and outcome goes out again. What is asked for, shown and written ends then; a property that the store has stays, unused, because its removal would break the schema. Decisions without a question do not count: they show the old habit, not these fields.
- The page is on trial too. The next question for the owner about host that has real choices goes out as a page of the interview, and a stranger reads its row the same day. When no item in the store names a page in `question.given` by 2027-01-29, what version 66 added to the page goes out again: `plain.html`, the additions to `answers.js`, and `interview page` without a design. A page of a design of its own was there before, and stays.
- The academy has no `differs`, `assumed` and `again_of`, and that is meant: when words and offer do not fit, it asks again at once, and no default of ours stands when the teacher is silent.
- Studio's reason is a button, and that is meant: it is pressed during work. How often it is "not said" is read each week; above half after four weeks the buttons are wrong.

## 4. The road

Each step is felt by somebody and in use before the next one of its Lead begins; 2 and 4 run side by side.

1. **The kept list, then the freedom.** What stays the owner's is listed; the Lead admits the rest.
2. **The interview, whole, as the pattern:** from one definition the types, the page, the stored choice, the criterion, the change and its use.
3. **What comes back:** wish, use and cause on every change; repeated harm closes only with a test, a rule or a refusal with its reason.
4. **The brain can die, a hand may vanish:** one recovery to the last step; a lost order moves on; each hand is one record.
5. **The programs take the pattern,** one after the other, once a second builder has used it.

Not built: a new type for a decision or a piece of work, an orchestrator, a program that starts next steps by itself, a trust score, identities for agents, data branches, a log of everything.

## 5. What has ended

These were designs of the whole. None is in force, and no text may send an agent to them: `lc-ontology-v2`, `design-lifecycle-vnext-r2`, the eight area papers of decision `lcv-d15`, `round1-structure`, `palantir-road`, and the branch `core` of the repository studio.

## 6. Changing this page

A fact that moves, or a step that lands, changes its row in the same pull request. Another decider, or another choice in section 3, needs the owner's word. The reasons and the evidence lie in the task directory `host/try/one-ontology-20270101/`; where it and this page differ, this page holds.

## Ontology

none: this page adds no object, link or action; each step of section 4 brings its own table
