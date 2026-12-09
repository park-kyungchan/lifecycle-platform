# DESIGN: the lifecycle on the Ontology (intent lifecycle-ontology)

Design Lead: Fable, session 89595094, 2026-12-09. Entry mode: design_first. Tier: High (engine, schema). Revision 5.
Three design attacks by another model family judged revisions 1 to 3 unsound (`<task>/design-review/r1.md`, `r2.md`,
`r3.md`). r1 and r2 proved faults in the parts farthest from the first use; revision 3 narrowed the record to wave 1, and
r3 judged that narrowing proportionate and proved that wave 1's schema did not fit the engine's forms. Revision 4 answers
r3 by the engine instead of by prose: the candidate schema of section 2.3 exists as a file, passes `ont schema check`,
and every action order and read this record claims was run on a scratch store (`<task>/proof/PROOF.md`, synthetic data).
The record decides the architecture and the order for the whole intent, designs wave 1 to building detail, and for each
later wave records the user's direction and the facts its own design record must hold (section 2.6).
The user's words: act-rq-ec1d9bac (kickoff), act-rq-2b190365 and act-rq-2e581b6c (clarify rounds 1 and 2: every default;
round 2 question 2 reframed to Ontology coverage; always on the Palantir corpus), act-rq-e7f7b846 (confirm), act-rq-f14a04b6 (the five decisions on revision 4: round 3 below). Corpus pinned
at lifecycle-corpus 530a5ffb; a citation is `palantir/<path>:a-b`, a docs copy. A statement marked (inferred) is the design
Lead's reasoning outside the corpus.

## 0. Verified facts (read 2026-12-09 between 07:40Z and 08:15Z; lifecycle-platform 2480ee01, academy-platform 5ec048fe)

Counts of live files move while sessions run; each is the value at its read.

Academy stores and schema:

- F1. The default store `/var/lib/ontology-platform/ont/v2` (root, files mode 0600) holds `academy_memory.sqlite`
  (academy_memory@3: 287 heads: observation 200, lesson_note 47, reminder 14, textbook_binding 13, counseling 7, student 6;
  362 `history` rows, 362 `action_log` rows; three `schema_installs` rows, each from a commit, versions 2 and 3 with a plan
  digest), `academy_read.sqlite` (academy_read@3: 0 heads) and `work.sqlite` (work@32). academy@2 is installed nowhere.
  `/var/lib/academy-read/store.sqlite` is a legacy store (411 objects of academy_read versions 1 and 2).
  `/var/lib/academy-read/edu-ops/edu-ops-cache.sqlite` (uid academy-mcp, mode 0600) is the cache of `edu-ops`: its own tables
  (`cache_meta`, `cache_payload_envelope`, 12 `object_*` tables), not a file of the engine's store; it held 160 object rows
  read from the LMS at 07:58Z and 282 at r3's read. All read with `sqlite3` read-only, immutable.
- F2. academy_memory@3 (`ontology/academy-memory.schema.json`): six Ontology-owned types keyed `/native_key`; 12 actions;
  3 native SQL functions; one grant, of the role `academy`. `reminder` = `student` (optional reference: absent for a whole
  class), `text`, `status` (open, closed), `due`, `provenance`, `updated_at`; 7 are open, 2 of them without a student; it
  has no lesson date and no kind. `open_reminder` is a create-or-modify with the criterion `student_missing`.
  `counseling` = `student`, `date`, `purpose`, `form`, `result`, `status`, keyed slug and date: a conversation the teacher
  prepares, holds and closes. `close_lesson_day` only sets `student.memory_as_of` and `updated_at`: no object holds the
  state of a lesson day. The value type `provenance` says where a reading came from.
- F3. The one writer is the CLI `edu-academy-memory` (`crates/edu-academy-memory`; root; verbs `brief`, `show`, `roster`,
  `due`, `note`, `remind`, `counsel`, `day-close` and others; installed by `scripts/deliver-host.sh`). In `edu-lessons` the
  request hook is off (`.claude/settings.local.json` line 12, `AP_REQUEST_SKIP=1`; `specs/ap/request.md` R31): no `request`
  object exists for a word typed in a lesson-day session, and none may, since a `request` stores the words and the teacher
  pastes parents' messages there.
- F4. The intent academy-ops-v4-cli-ontology is confirmed; the store names no Lead and no design for it, but its design
  record is merged in Git (`docs/designs/academy-ops-v4-cli-ontology.md` of academy-platform, commit 9d8dc637) with three
  draft specs (`specs/edu-ops/`) and code. It owns the `edu-ops` CLI, the LMS cache of F1, the schemas academy_read@3 and
  academy@2 (additive) and the parent send behind one approval; it leaves academy_memory at version 3, and its fourth
  wave moves the skills academy-lesson-day and academy-counseling to `edu-ops`.

Engine (`engine/specs/ont/`):

- F5. Criteria: `all`, `any`, `none` over `present`, `exists`, `fresh`, `eq`, `ne`, `in`, `lt`, `le`, `gt`, `ge`, `linked`,
  `actor`, on the heads of the action's own domain (`action.md` R6); a criterion reads `$parameter.property` through a
  reference parameter (R77). Rules have no condition (R81). A created object's native key comes from the one required
  reference to the created type (R34). An absent optional parameter leaves its property unset on create and unchanged on
  modify (R65, R73). Only Ontology-owned types are edited (R8). The role is a claim of the caller (R15, R103); the action
  log row holds the actor (principal, host, client, role) and the submission time, and an apply may name `agent` and
  `session` (`ont action apply --help`).
- F6. Interfaces and references stay inside one schema (`schema-language.md` R31 to R34). A native SQL function reads
  only the views of its own domain (`store-sql.md` R33). r3 reports from `engine/crates` that a struct holds no struct,
  that every member of a struct is required, and that a criterion cannot read a member of a struct parameter; this record
  uses no struct, so it does not depend on that reading.
- F7. `Store::carry` is a library call, with no command: it refuses a domain that has a file, checks type names against
  the other domains, and takes each history row and action row with the scope of the new domain (`store-sql.md` R22 to
  R25). The store opens every `<name>.sqlite` of its directory (R2); `Store::backup_to` copies a domain by `VACUUM INTO`
  (R26).
- F8. `ont --sql-store DIR schema install` takes `--from CHECKOUT --commit SHA --path PATH`; a domain installed from a
  commit refuses a file (`schema-plan.md` R13, R14); `--accepted-by` is recorded, not checked against any object. A read
  with `--sql-store` binds the call's role, and a type no grant of that role reads is `unavailable` (`read-sql.md` R35, R36).
  `ont scenario` runs action steps and SQL function calls in a transaction that is rolled back, on a candidate schema too
  (`scenario.md` R1 to R8).

Platform (`specs/ap/`):

- F9. `ap deliver` serves one repository and one pair (`deliver.md` R12, R15); it installs the engine and
  `ontology/work.schema.json` (R37, R44); a failed migration leaves the schema installed, "fixed forward", and a schema
  install makes no `install` object (R44). A refused call, the configuration step and the push to `pc` or `cloud` write no
  object (R54, R62). `install` objects: 368 `installed`, 1 `failed_restored`.
- F10. `run.state` holds `timeout` 6, `cut` 12, `killed` 22, `failed` 14, `ok` 2,823 (all time). `check_run` (`unit`, `host`,
  `command`, integer `exit_code` and `duration_seconds`, `lock_wait_seconds`, `started_at`, `ended_at`) has never held a
  row; its action `record_check_run` is granted to the roles `lead` and `dispatch`; `checks.jsonl` held 2,581 lines.
  `review` has `model` and no family; 504 reviews had no unit. `eval_run` holds the scores of an evaluation suite (`suite`,
  `target_model`, `effort`, `passed`, `failed`, `stopped`, `score_bps`, `cost_usd_micros`, `at`), not a function's reading.
  `finding_kind` holds `bottleneck` and `drift`.
- F11. `share` (`measure.md` R12, R13) counts, for each run, file reads and writes against store reads and writes; it
  reads Claude Code records and the run records of `agy` and `codex` stages (R3), counts `mcp__ont__*` tools and the `ont`
  and `ap` commands (R7; `crates/ap/src/measure/count.rs` lines 23 to 45). Four things it leaves out: `ont --sql-store DIR
  <verb>` (line 239 skips only `--store`, `--now`, `--client`); a domain CLI that writes through the engine, as
  `edu-academy-memory`; every directory named `-edu-` or `-academy-` unless `AP_MEASURE_INCLUDE_ACADEMY=1` (R3), which the host's hourly pass
  sets (`deploy/ap-measure-sessions.service` line 15); and every
  run whose route is `lesson`, the directory `edu-lessons`, whatever that variable says (R5). Read at 07:19Z for
  2026-12-06 to 12-09 (`ONT_ROLE=lead ont fn share`): sessions read 1.4%, write 18.7%; stages 0.0%, 0.7%; at 08:14Z:
  sessions 1.8%, 20.3%; stages 0.1%, 0.6%.
- F12. `ws-meta-opt-loop/waste-report.py` reads `checks.jsonl`, the run files and `journalctl`, the store 0 times; its
  line 41 counts every reviewer run on `agy` as same-family. `measure.md` line 3: what the work cost is read from the
  store, not from scripts of a task directory.
- F13. The hand edit of the host policy file is a written fast path (`host/README.md` lines 104 to 108).

The decision inventory (`<task>/inventory/INVENTORY.md`, mode 0600, roles only, 24 sessions since 2026-12-06T10:16Z):

- F14. 262 decisions: 175 by the owner or the teacher, 48 by an agent without the owner's word; 199 requests in the
  window at 07:02Z, 12 of kind `decision`. About 19 blanket approvals; under them a key's custody moved, files and findings
  were deleted and a hold was lifted; 4 repository secrets were removed by a Lead with no word of the owner at all.
- F15. The real Academy case of 2026-12-09 (inventory file lines 200 and 202): a parent asked for test preparation in the
  day's lesson; the teacher consulted the vice-principal, who approved and allowed the question bank; the session that
  learned it wrote nothing durable and handed the teacher a note to paste. Line 201, the owner's answers of that day:
  lesson decisions live in academy_memory; the vice-principal's approval is needed only in some cases; school results a
  parent reports are kept indefinitely; the vice-principal's messenger chats are entered by hand.

User decisions (binding). Round 1: (1) system of record in three classes; (2) five domains, the Academy first, the split
of `work` last; (3) typed references plus co-location; (4) an attestation struct, no per-human login now, a blanket
approval covers reversible work only; (5) first use on a real lesson-day case, then an assets case. Round 2: (1) one
`schema_proposal` path, one design authority, an agreement measure; (2) measured improvement work runs on the Ontology and
coverage keeps being extended; (3) markings, retention, one `party` type; (4) `ap deliver` for every schema and host; (5)
brokers make observed proposals a human confirms. Round 3 (act-rq-f14a04b6, on revision 4): (1) this record's direction
accepted: wave 1 in building detail, a flat attestation that records a claim, each later wave its own record; (2) one
Academy domain without a carry: academy_memory stays, the empty academy_read domain is removed; (3) `ap measure` may
count the Academy directories and lesson sessions, numbers only; (4) edu-decision-ontology retired, and the checks of two
criteria reworded (act-rq-64cdb9ce waived for act-rq-a368786f; act-rq-e69643fc waived for act-rq-f556ff30); (5) the
Ontology part of academy-ops-v4-cli-ontology comes under this design, its criteria kept. Standing: principles p01-01, p01-03, p01-04, p01-06, p01-07, p10-01.

Departures, each named:

- D1 (scope of this record). Only wave 1 is designed to building detail. Every other user decision stays binding and
  keeps its criterion and an owner wave (section 2.1); its mechanism is designed in the record of that wave.
- D2 (round 1, 2). "Three Academy stores converge" met F1: one engine domain holds the data. The first use is an additive
  version of academy_memory. Criterion act-rq-0decd5c0 (c), "one academy domain", is met in wave 3 without a carry (round 3, 2).
- D3 (round 1, 4). The attestation is flat properties, not a struct (F6: a criterion must read them), and in a
  lesson-day session no `request` can stand behind a human's word (F3): what wave 1 records is who decided and who
  approved by role, who stands behind each record, and the session and time of the action log (section 2.4). It is a
  traceable record, not a proof.
- D4 (round 2, 2). No `bottleneck` type, no `decide_improvement` action and no new property: a measured improvement is
  the existing `finding` of kind `bottleneck`, closed with the function's name and its readings of two windows (section 2.5).
- D5 (round 2, 4; criterion act-rq-980fc18d). Nothing of delivery is built in wave 1. The Academy schema and CLI install
  by the present path (section 2.3). Delivery of every schema, rollback, the plan listing and the drift alert are wave 3.
- D6 (criterion act-rq-64cdb9ce). Its check "digit runs of 7 or more" refuses real 7-digit keys and dates and passes a
  hyphenated phone number (r1). The user replaced it (round 3, 4): criterion act-rq-a368786f; wave 1 already holds its check.
- D7 (criterion act-rq-e69643fc). Its check "agree with waste-report.py within 5%" cannot hold as written: failed delivery
  steps and refusals are no objects (F9), timeouts are three states (F10), no review has a family and no `check_run`
  exists (F10). An event must be an object before a function counts it. Wave 2 owns review families, `check_run` and
  timeouts; wave 3 owns failed delivery steps. The user replaced the criterion (round 3, 4): act-rq-f556ff30.

## 1. Use

First user: the owner as teacher, in a lesson-day session (skill academy-lesson-day; `edu-academy-memory`). The run that
proves use: the case of F15 and four more real cases recorded through actions on a lesson day; after the lesson a fresh
agent with `ont` reads only (`ONT_ROLE=academy`, F8), and the teacher, answer five questions the teacher really asks,
each by one read, with no manual join. Structural review does not prove usability; a drill on real questions does, with
people and agents apart, and a user who joins by hand shows a relationship the Ontology lacks
(`palantir/docs/foundry/ontology/ontology-design-validation.md:15-19`, `:21-29`, `:92-95`, `:100-118`).

| # | The teacher's question | One `ont search` (run on the scratch store: PROOF.md) |
| --- | --- | --- |
| 1 | Which parent notices do I still owe? | `reminder`: `all` of `eq status open`, `eq kind parent_notice` |
| 2 | What is open from the lesson of a date, class-wide ones included? | `reminder`: `all` of `eq status open`, `eq lesson_date <date>` |
| 3 | What was asked about this student, and what was decided? | `inquiry`: `eq student <the student's id object>` |
| 4 | Which inquiries wait for the vice-principal? | `inquiry`: `eq state pending_approval` |
| 5 | What did I accept and not yet carry out? | `inquiry`: `eq state accepted` |

During a lesson the teacher's read is `edu-academy-memory brief <slug>`: it gains a section of the student's inquiries
that are not done or declined. Later uses, each in its own wave: one Drive backup prune refused without a passed restore
drill; the Lead of a measured improvement reading before and after from `ont fn`.

## 2. Decision

### 2.1 The frame and the order

The Ontology integrates the data, logic, action and security of each decision
(`palantir/docs/foundry/ontology/why-ontology.md:22-31`) as a Language, an Engine and a Toolchain
(`palantir/docs/foundry/architecture-center/ontology-system.md:57-65`); decisions captured in it inform later ones
(`palantir/docs/foundry/app-building/operational-apps.md:46-50`). The inventory found four kinds of fact outside the
store: who decided, which rule had to hold, what is installed where, what a change cost and saved (F12 to F15).

Order (inferred; skill lead, `references/judging.md` section 1, proportion): a mechanism is built when the use it serves
is next, and an instrument after the thing it governs exists.

| Wave | Makes usable | Criteria it moves |
| --- | --- | --- |
| 1 | The first use in academy_memory; `share` counts truly; citations checked | 0decd5c0 (a, b), b5c67a37, 255a5441 |
| 2 | The owner's word for each High or irreversible act (G); review families, `check_run` rows, timeouts (W); levelling with `main` without a Lead's turn (L) | f9bfeab5, a8d30ae0, f556ff30 (three measures) |
| 3 | `schema_proposal` (P); delivery of every schema and failed steps as objects (V); one Academy domain (C); classes declared (S) | 0e5a2f03, 980fc18d, 01f7b647, 0decd5c0 (c), f556ff30 (delivery) |
| 4 | Markings and retention enforced, `party`, the first broker (M) | a368786f, 60c64a07 |
| 5 | `assets` and the backup prune | 90715026 |
| 6 | `platform` and `runtime` out of `work`; the rest of the split | on a separate word of the user |

Each wave after the first starts with its own design record, whose schema claims are first proved on a scratch store as
this one's were, then attacked; and with a fresh Lead session (skill lead, execution mode).

### 2.2 The architecture decisions that hold for every wave

System of record. Objects are created and modified both by datasources and by edits, resolved by a stated strategy;
a deletion is not an edit, and a recreated object does not inherit earlier edits
(`palantir/docs/foundry/object-edits/how-edits-applied.md:86-104`). A writeback webhook runs before the object changes,
so a failed external write changes nothing, though the external write may succeed and the Ontology change fail
(`palantir/docs/foundry/action-types/webhooks.md:15`, `:35-39`). The three classes are (inferred) from those and F5:

| Class | Meaning | Engine construct | Examples |
| --- | --- | --- | --- |
| owner | The store is the original; only actions change it | Ontology-owned type | requests, intents, units, reviews, findings; Academy memory, inquiries |
| mirror | An external system is the original; the store indexes it; a write is an attempt object, the external effect, a settle action, a fresh index | source-owned type (never edited, F5) and an owner-class attempt type | LMS records, Google Contacts, Drive listings, pull requests |
| index | The body stays where it is; the store holds a pointer, a digest, a custodian, a retention | source-owned type of a digest source | Git, session records, MYBOX evidence, backups, installed files |

A derived store is rebuilt, never migrated, and is never a second original: the `edu-ops` cache (F1) is of the mirror
class whatever file holds it. The engine has no writeback before the object changes (differs): the attempt pattern is the
host's form and is kept (one effect shape).

Domains. Object types model real entities, not source systems; domain-driven design outranks the rule of three
(`palantir/docs/foundry/ontology/ontology-best-practices.md:20`, `:39-46`); one object type per source system is the
anti-pattern System Silos (`palantir/docs/foundry/ontology/ontology-anti-patterns.md:21`, `:33`); security boundaries
should follow domain boundaries (`palantir/docs/foundry/ontology/ontology-structural-guidance.md:350-358`). The five
domains of the user's decision stay: academy, work, platform, runtime, assets. That `work` fuses several concerns is
(inferred): the corpus defines the God Object for one object type
(`palantir/docs/foundry/ontology/ontology-anti-patterns.md:199-213`), not for a domain. A domain is added only when a
first use needs it; `work` is split last.

References. An interface describes the shape of object types and lets a workflow act on all that implement it
(`palantir/docs/foundry/interfaces/interface-overview.md:14-18`); on this engine interfaces and references stay inside
one schema (F6). Decision (inferred): entities that share identity or an invariant checked at write live in one domain;
any other relation is a string `ont://<domain>/<object_type>/<native_key>`, checked for form only. A criterion or a native
SQL function cannot follow it (F5, F6): cross-domain criteria are an engine finding (absent), not built around.

### 2.3 Wave 1, track A: the first use (academy-platform, academy_memory@4, additive)

The decision (skill ontology-engineering, step 1): the teacher answers a parent's or a student's ask, with the
vice-principal's approval where the Academy's rule needs it; the case is F15. The candidate is
`<task>/proof/make_v4.py` applied to the schema of 5ec048fe: `ont schema check` answers clean against the three installed
domains, and `ont schema plan` answers non-breaking, every change `added` or `changed`, no head touched.

| Change | What | Why this construct |
| --- | --- | --- |
| New type `inquiry` (owner class; native key slug, date received and a counter, given by the caller as the required reference, F5) | `student` (reference, required), `received_on`, `channel` (phone_message, messenger, call, in_person, other), `asker_role` (parent, student, vice_principal, other), `topic` (lesson_content, schedule, materials, assessment, other), `lesson_date`, `summary` (the teacher's own wording, at most 600 bytes), `state`, `approval_needed`, `decided_role`, `decided_provenance`, `decided_at`, `approved_role`, `approved_provenance`, `approved_channel`, `approved_at`, `outcome`, `resolved_on`, `counseling` (optional reference), `updated_at` | A decision kept as an object can be analysed, audited and fed into later decisions (`palantir/docs/foundry/app-building/operational-apps.md:46-50`); a note cannot (inferred) |
| `reminder` gains three optional properties | `kind` (follow_up, parent_notice, grade_write, discrepancy), `lesson_date`, `inquiry` (reference) | An obligation the teacher owes already is a `reminder` (F2); a second type for a parent notice would split one entity (inferred) |
| New value types | `inquiry_state`, `inquiry_channel`, `inquiry_asker`, `inquiry_topic`, `reminder_kind`, `decider_role` (teacher, vice_principal, owner), `attestation_provenance` (human_confirmed, self_reported, unconfirmed) | The existing `provenance` (F2) says where a reading came from and keeps its name; who stands behind a decision is another thing and gets another name (inferred; the corpus asks for specific names, `palantir/docs/foundry/ontology/ontology-anti-patterns.md:28`) |

States of `inquiry`: `open`, `pending_approval`, `accepted`, `declined`, `done`. Five actions, one for each business
operation, not one for each property (`palantir/docs/foundry/ontology/ontology-anti-patterns.md:26`); every criterion
below is in the candidate and was run (PROOF.md):

| Action | From, to | Refuses (criterion code) |
| --- | --- | --- |
| `log_inquiry` | creates `open` | a student that does not exist (`student_missing`); a counseling named and missing (`counseling_missing`); a key that exists (`revision_conflict`) |
| `request_approval` | `open` to `pending_approval`, sets `approval_needed` | any other state (`inquiry_not_open`) |
| `record_approval` | stays `pending_approval`, sets `approved_*` | any other state (`inquiry_not_pending`); provenance `unconfirmed` (`approver_unconfirmed`) |
| `decide_inquiry` | `open` or `pending_approval` to `accepted` or `declined`, sets `decided_*`, optional `outcome` | any other state (`inquiry_not_decidable`); a decision other than the two (`decision_invalid`); provenance `unconfirmed` (`decider_unconfirmed`); `accepted` while `pending_approval` with no recorded approval (`approval_missing`) |
| `complete_inquiry` | `accepted` to `done`, sets `outcome`, `resolved_on` | any other state (`inquiry_not_accepted`) |

- `open_reminder` takes the three new optional parameters and the criterion `inquiry_missing`; an apply that leaves one
  out keeps the property (F5; run). The 14 existing reminders keep no kind until the teacher re-opens them with one.
- Which asks need the approval is the Academy's rule. Until the user states it (open point 2) the teacher says it for
  each case by applying `request_approval`; the schema holds no table of kinds, and an inquiry decided from `open` is the
  teacher's statement that none was needed.
- `inquiry` and `counseling`: a counseling is a conversation with a date; an inquiry is an ask that needs a decision. A
  counseling can raise an inquiry (the optional reference); neither replaces the other.
- Not in wave 1, each named: an object for the state of a lesson day (F2: none exists; the day file of `edu-lessons` stays
  its record); a type for school results a parent reports (F15: kept indefinitely; it comes with its first real case); the
  send of a parent notice (F4: the other intent's gated action; here only the obligation, a `reminder`); the value
  `broker_observed` (wave 4 adds it with the broker).
- Reads: the five of section 1; `sql_student_brief` gains the integer `open_inquiries` (run); `brief` shows them.
- Access: `edu-academy-memory` (root) stays the one writer: new verbs `inquiry log|approval-request|approve|decide|done`,
  options `--kind`, `--lesson-date`, `--inquiry` of `remind open`, and the inquiries in `brief`. It passes the session id to
  each apply when the runtime gives one (section 2.4). Wave 1 changes no code of `edu-ops`; version 4 is additive, so every read of
  version 3 answers as before. Skills that change: academy-lesson-day, academy-counseling; the other intent's fourth
  wave edits the same two skills (F4), so the Lead orders the two changes and the later one starts from the merged text.
- What is never stored is a property that does not exist: no phone number, no address, no message body; `summary` and
  `outcome` are the teacher's wording. A scan of the new objects for phone-number forms, with and without hyphens, is a
  verb of pull request A2 that prints counts and keys only. Until markings are enforced (wave 4) the new objects sit under the same access as the 287
  that the store holds today (F1), and wave 1 ingests from no new source.
- Install of the schema: the skill's present path. The proposal form is shown to the user; on the typed acceptance,
  `ont schema plan` on the default store, a review by another model family, then from the merged commit `ont backup`,
  `ont schema install --from --commit --path` (F8) and a readback of the version and of the heads, by the Lead, when no
  lesson day is open. Install of the CLI and the skills: `scripts/deliver-host.sh` of academy-platform, as every
  change of `edu-academy-memory` installs today, after the schema: the old CLI works on version 4 (it names no new
  parameter), the new CLI does not work on version 3.

### 2.4 The attestation of wave 1

The action log stores the submitting user of each successful submission
(`palantir/docs/foundry/action-types/action-log.md:11`, `:53`, `:71`); here the submitter is always the agent (F5), so
the human must be a property. Checkpoints record who justified what, and when
(`palantir/docs/foundry/checkpoints/overview.md:11-27`); submission criteria state who may submit under which
conditions (`palantir/docs/foundry/action-types/submission-criteria.md:10-22`).

- The record (inferred; analogue Checkpoints): for the decision, `decided_role`, `decided_provenance`, `decided_at`; for
  the approval, `approved_role`, `approved_provenance`, `approved_channel`, `approved_at`; for the ask, `asker_role`,
  `channel`, `received_on`. No name, no number, no text. The engine's action log adds, for each of the actions, the actor
  and the submission time (F5), and the session when the CLI passes it.
- What each value means: `human_confirmed`: the decider typed it in this session (the teacher's own decision).
  `self_reported`: the teacher reports another person's word (the vice-principal's approval by the messenger).
  `unconfirmed`: the agent has no human's word; `decide_inquiry` and `record_approval` refuse it, so an agent that has
  none can only log the inquiry or request the approval.
- Stated limit: the values are the caller's claim, as the role is (F5). Wave 1 gives a complete and traceable record of
  who is said to have decided and approved, and refuses the orders the rule forbids; it does not prove the human. No audit
  of session records is built: r3 showed that one keyed on "a human line within ten minutes" passes any unrelated line.
  The owner's word as a verified `request`, used once, is wave 2 (G), outside the lesson directory.

### 2.5 Wave 1, track B: coverage that counts truly (lifecycle-platform)

Coverage is the measure `share` (F11; principle p01-06). A measure moves onto the Ontology in two steps, in this order:
the tool that causes an event writes it as an object; then a native SQL function counts the objects (inferred; D7).

- `share` counts three of the four things F11 names without a word of the user: the `--sql-store` form, and the domain
  CLIs a policy list names (`edu-academy-memory`: its reading verbs as store reads, its writing verbs as store writes).
  The Academy directories are read already on the host (F11); the route `lesson` changes `specs/ap/measure.md` R5 to
  admit counts, never text, by the user's decision (round 3, 3): without it the first use would not show in coverage.
  Sessions of Antigravity and Codex outside stages stay uncounted, and the read-out says so. Granting `share` and `cost`
  to every role is a change of the work schema and goes with wave 2's version. The baseline of criterion act-rq-b5c67a37 is read again after the fix; the values of F11 stay
  recorded as "before the count fix".
- A measured improvement (D4): its Lead opens a `finding` of kind `bottleneck`, and closes it with the name of the
  function and its readings of the window before and the window after; the functions take `since` and `until`, so the
  two readings can be taken again by anyone. Nothing is added to the schema for it.
- `ci/check-citations`: every `palantir/<path>:a-b` of `docs/designs/` and `specs/` of lifecycle-platform resolves to
  existing lines of a docs, writing or talk copy at the pinned corpus commit, never an index, a map or raw (criterion
  act-rq-255a5441). Proposal files are added to its paths in wave 3, when `schema_proposal` makes them files; the specs of
  academy-platform are read by the reviewer until that repository gets the same check. The corpus is on
  the VPS only: the check runs in `./check` there and is declared skipped elsewhere by a row of `ci/skips.json`.
- A drill's question set becomes the evaluation suite of the Ontology and is repeated
  (`palantir/docs/foundry/ontology/ontology-design-validation.md:211-220`): the five questions and their expected
  answers are kept with the drill's record, private and outside Git, and asked again after each Academy schema version.

### 2.6 Later waves: the decided direction and the facts each record must hold

Corpus basis, to be re-read by each record: no central design authority is a cause of Department Silos
(`palantir/docs/foundry/ontology/ontology-anti-patterns.md:139-147`); an Ontology manager weighs each change request
against the whole (`palantir/docs/foundry/foundry-adoption/phase-2-roles.md:112-119`); Ontology changes pass a proposal
with reviews, where users with approval rights can approve without being listed as reviewers (Ontology branches,
formerly ontology proposals: `palantir/docs/foundry/ontologies/branching-ontology.md:160-176`); properties can be
visible only under a marking, one condition among several
(`palantir/docs/foundry/object-permissioning/object-security-policies.md:21-40`); settling retention before ingest is
recommended, "ideally before" (`palantir/docs/foundry/security/data-protection-and-governance.md:184-192`); a shared
entity is one type (`palantir/docs/foundry/ontology/ontology-anti-patterns.md:23`); a plan runs only when its constraints
hold (`palantir/docs/apollo/core/how-apollo-works.md:22-28`); Apollo brings each Entity to the latest state that passes
all relevant constraints, and its constraint solving automates the validation a human would do at code review
(`palantir/docs/apollo/core/plans-and-constraints.md:47-50`, `:113-119`); a branch is mergeable only when every resource
merges with the latest `main`, a rebase resolves non-conflicting changes by itself, and a true conflict is picked by hand
(`palantir/docs/foundry/global-branching/core-concepts.md:83-91`).

| | Direction (user decision) | Facts the record must hold (found by r1, r2, r3) |
| --- | --- | --- |
| G | A blanket approval covers reversible work only: each High or irreversible act needs the owner's own word, a verified `request`, used once | A request-keyed object cannot be forced (F5, R34); a string reference and an id do not compare in a criterion; an approval needs a consumed state or it is replayed; outside `work` the engine checks nothing, so an act there is moved behind a `work` action or only audited; lesson-day words have no request (F3); routine owner decisions of `work` count for criterion act-rq-a8d30ae0 too |
| W | The waste measures as functions over objects | `ap unit review` knows the author's run, `ap review` alone does not; stages run `ap check` in a sandbox with no store, so one writer of `check_run` is named (an ingest of `checks.jsonl` under a granted role); `exit_code` and `duration_seconds` are integers while the journal holds null and fractions; no `host` object for the cloud VM; three timeout states (F10) |
| P | One `schema_proposal` path, one design authority, the agreement suite | The pull request, unit, review, `ont schema plan` and `ont scenario` exist: the object only ties them; the engine does not check `--accepted-by` (F8); the gate's own first install needs a stated bootstrap |
| V | `ap deliver` for every schema and host | One repository and one pair today; schema rollback is "fixed forward"; a schema install makes no `install` object; refusals and pushes write none (F9); `installed_artifact` is not re-keyed; `ap watch` opens `drift` findings; a rule may only `notify:local`; the cloud VM is meta-opt-loop's repair |
| C | One Academy domain without a carry (round 3, 2): academy_memory holds the Academy's owner types; the empty academy_read domain is removed | How a domain file with 0 heads and its `schema_installs` rows are removed is not a command of the engine today; the mirror types of academy_read@3 and the attempt types of academy@2 are the other intent's (F4) and their home is decided in that record; kept for a later carry, should the name matter: 362 history and 362 action rows, not 287 heads; `Store::carry` has no command and rewrites no reference inside a field; the scope of each row is rewritten; the copy is `Store::backup_to`, never a rename of a WAL file; a kept copy must not be `<name>.sqlite` in the store's directory (F7); `edu-academy-memory` names the domain in its code; writers stop for a cutover |
| M | Markings, retention, `party`, brokers | Grants name no property; a read of a type a role may not read is refused, never filtered (F8), so a property-level marking is an engine change; a retraction keeps the earlier history rows, so retention that erases is an engine change; no pattern on digit runs (D6); enforcement before any broker ingests; a broker holds a grant for `propose_*` actions only |
| L | Many Leads on one `main` (finding mol-main-contention-relevel; the user's word act-rq-f4121be7: in scope when it can be done now, else backlog): keeping a pull request level with `main` is a constraint the machine holds, not a Lead's turn (inferred from the corpus basis above). Decided here: the direction and the measure are in scope; the build is backlog for wave 2, with W | The finding's own proposal (an accept carried to a new head whose patch is unchanged; one levelling loop; a merge queue only if re-levels stay high) is `ap` and GitHub ruleset work of its opener; merges and re-level commits are Git facts (index class), not objects, while each review and its head are objects: "re-levels for each merged pull request" becomes a function only after the levelling tool writes each re-level as an object (W's rule) |
| S | System-of-record classes declared for every type | A schema-language member; the engine first, then one pull request in each repository |

### 2.7 Ontology: the decisions wave 1 adds

| Decision | Data | Logic | Action | Security |
| --- | --- | --- | --- | --- |
| Answer an inquiry | inquiry, student, counseling | `sql_student_brief`; the approval rule | log, request approval, record approval, decide, complete | grant of the role `academy`; refused when unconfirmed, or accepted while an approval is awaited and not recorded |
| Owe and settle an obligation | reminder (kind, lesson date, inquiry) | the two searches of section 1 | open_reminder, close_reminder | as today |
| Accept a measured improvement | finding (bottleneck) | the measuring function over two windows | open_finding, close_finding with the readings | the role `lead` |

## 3. Invariants and their checks

Each schema check below was run on 2026-12-09 on a scratch store with synthetic students (PROOF.md); pull request A1 turns
the same orders into tests on the real engine, and the Lead replays five real cases by `ont scenario` on the host (F8),
private and outside Git.

| Invariant | Check |
| --- | --- |
| An inquiry that waits for approval is never `accepted` without a recorded approval | run: refused `approval_missing`; after `record_approval`, applied |
| No decision and no approval is recorded as `unconfirmed` | run: `decider_unconfirmed`, `approver_unconfirmed` |
| An inquiry is decided once, completed only when accepted, and approved only while it waits | run: `inquiry_not_decidable` by `decision_invalid` and state; `inquiry_not_accepted`; `inquiry_not_pending`; `inquiry_not_open` |
| A reminder names an inquiry that exists, and keeps its kind when re-opened without one | run: `inquiry_missing`; the reminder stays in question 1's answer |
| The install touches no existing head | `ont schema plan`: non-breaking, heads 0 for every change; at the real install, the heads and their revisions read before and after |
| Each drill question is one read | run: the five searches of section 1; the drill's record: one call for each answer |
| No phone-number form in the new objects | the scan of A2 (`edu-academy-memory scan`): zero hits |
| `share` counts a `--sql-store` call and a listed domain CLI | unit tests of `count.rs` with those lines |
| Every citation resolves at the pinned commit | `ci/check-citations`: zero misses on the VPS |

Crash walk of the effects on a real target. The schema: after `ont backup`, before the install: nothing changed. During
the install: one transaction of the engine; a crash leaves version 3. After the install, before the readback: version 4
with every old head; the readback is repeated. The CLI: `deliver-host.sh` replaces one file; before it the old CLI runs on
version 4 as before; a failed build installs nothing. A lesson day that opens between the two steps works with the old
verbs.

## 4. Pull requests in order

| # | Unit | Repository | Makes usable | Lines |
| --- | --- | --- | --- | --- |
| B1 | lo-design-citations | lifecycle-platform | this design; `ci/check-citations.py`, its skip row and the pinned corpus commit | 300 |
| A1 | lo-inquiry-schema | academy-platform | spec `specs/academy-memory/inquiry.md`, schema academy_memory@4 (the candidate, byte for byte), the orders of section 3 as tests; made ready only after the user's typed acceptance | 450 |
| A2 | lo-inquiry-cli | academy-platform | `edu-academy-memory` verbs `inquiry`, the options of `remind open`, the inquiries in `brief`, the verb `scan` | 500 |
| A3 | lo-inquiry-skills | academy-platform | the skills academy-lesson-day and academy-counseling | 120 |
| B2 | lo-share-truth | lifecycle-platform | `share` counts truly: the `--sql-store` form, listed domain CLIs, the lesson route | 300 |

A and B do not wait on each other. Host steps of the Lead, which no unit can run:

| Step | When | Command and readback | Undo |
| --- | --- | --- | --- |
| H1 | A1 merged, no lesson day open | `git fetch origin`; `ont schema plan` on the default store (non-breaking); `ont backup`; `ont schema install --from <checkout> --commit <merged> --path ontology/academy-memory.schema.json`; `ont describe`: version 4; the heads and revisions read before and after are equal | section 5 |
| H2 | A2 merged, after H1 | `scripts/deliver-host.sh` of academy-platform from the merged commit; its line `deliver-host: installed`, the SHA-256 of the installed file equal to the built release binary's, and `edu-academy-memory inquiry list` answering exit 0 | the script keeps the earlier binary and restores it |
| H3 | A3 merged | `scripts/install-content.sh`; the installed skill text equals the merged one | the earlier content |
| H4 | the first lesson day after H3 | the teacher's session records real inquiries; then five real cases by `ont scenario`, and the drill of section 1 with a fresh agent and with the teacher: answers, time, joins by hand | none needed: reads |

Then wave 2's design record.

## 5. Undo

- Track A: additive. Before any object of the new type exists, undo is the next version without it. After the first real
  inquiry the type stays (its objects are the record); a verb or a skill is reverted alone. A readback that differs at the
  install: the writers stay stopped and the Lead puts back the file `ont backup` wrote in that minute, with no process
  holding the store and the domain's `-wal` and `-shm` files removed; A1's spec writes this procedure and tries it on a
  copy before the install; the cause becomes a finding.
- Track B: additive (a counter, grants, a check); undo is a revert.
- No step of wave 1 needs a migration to undo. The first step that does is the one Academy domain of wave 3.

## 6. Open points only the user can decide

1. The kinds of ask that need the vice-principal's approval; until stated, the teacher says it for each case
   (`request_approval`), which round 3 left as the default.
2. The typed acceptance of the academy_memory@4 change, shown in the proposal form of the skill ontology-engineering:
   pull request A1 is made ready only after it.

Decided in round 3 and no longer open: the one Academy domain (no carry); counting Academy sessions in `ap measure`; the
retirement of edu-decision-ontology; the two criteria checks; the place of academy-ops-v4-cli-ontology.

## 7. Least sure of

1. How `edu-academy-memory` learns the id of the session it runs in, in each runtime; where it cannot, the action log row
   holds the time, the actor and the client only.
2. Whether the teacher, in a lesson, will state `request_approval` before deciding, or decide from `open` out of habit:
   the drill and the first week of use show it; the rule of open point 2 would let the schema hold it.
3. The key of an inquiry (slug, date, counter): the CLI must pick the counter; two sessions on one day could pick the same
   and the second is refused `revision_conflict` (run), which the CLI answers by the next counter.
4. Whether `share`, counted truly, moves at all with one teacher's lesson days, or needs weights.
5. Whether the scope of this record (D1) leaves any user decision without an owner: sections 2.1 and 2.6 are the list.
