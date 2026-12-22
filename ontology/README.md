# ontology
`work.schema.json` declares the `work` domain for the `ont` command of the
engine, `engine/` of this repository (until the engine moved in, the
`ontology-platform` repository; the sections of older versions below name its
pins as they were): object types built from files of this host's
daily work, plus Ontology-owned program state. Files remain authoritative for
source-owned types; actions alone write the Ontology-owned types.

Declared in version 1: `task` (STATE.md files), `packet` (TASK*.md at directory
depth 1 to 3), `report` (REPORT*.md at the same depths), `installed_artifact`
(four paths under `/usr/local/bin` are declared; only those that exist become
objects) and `instruction_file` (shared instructions under `/root/.agents` and
their sources under `content/`). An absent file has no object. Version 1 has no
action or function. Packets and reports are keyed by their path below the work root.

Links: `packet_task` and `report_task` (the first directory below the work root
equals the task key), `report_packet` (`REPORT-<id>.md` points to
`TASK-<id>.md` in the same directory) and the reference `source_copy` (an
installed instruction file points to its source under `content/`).
A reference has two special states. "No value": the rule could not build a key
(a `REPORT.md` has no packet id; a source file has no source copy). "Dangling":
the key is stored but no such object exists (the packet has another name, the
directory has no STATE.md, the skill source is in another repository).
`report.packet` is exact, with no fallback in version 1.

## Who may change it
Only a pull request to this repository, reviewed and merged like any source.
Nothing here is installed by merging; installation is a separate, authorized step.

## Check
`ont schema check ontology/work.schema.json` must exit 0, `"clean":true`.

`python3 -I -B ci/check-schema-design.py` (a step of `./check`) holds the schema against five design anti-patterns:
a property without a description, a string-typed property that holds the key of an object of another type, an object
type nothing references, an action type that edits exactly one property of one object, and a type, property or
action named `data`, `info`, `item`, `thing`, `misc`, `stuff`, `object` or `record` (whole or as last word). The rule
of each class is in the script's header. `ci/schema-design-debt.json` lists every offender of the schema by name
(`<object_type>.<property>` for a property, the type's or action's own name otherwise); an offender that is neither
in that list nor in one of at most five waivers (each with a reason, an owner and an `until` no later than 30 days
after HEAD's committer date) fails the check, and a name that stops being an offender must leave the list. The script
reads only the head, so a new offender added to the debt list passes: that the list only shrinks is held by the
review of the debt file's diff, not by the script.

## Try a change before it ships
`ontology/try ontology/work.schema.json`, run on the host from the worktree that holds the change, restores the newest hot
dump into a scratch database `rehearse_ontology_try`, asks the copy every SQL function, every view and the newest
submissions of each action type under the installed schema, installs the candidate there and asks again. It prints one
table of the installed schema against the candidate: the changes and the heads they touch, the rows, verdicts and edits
that differ, the times, and each error by its code. It prints no stored value, opens no live store, and drops the copy
at the end and after a failure. It takes two to five minutes. Its last line says `incomplete` when the time limit left
submissions out: run it again with a higher `--limit`. A pull request that changes `ontology/work.schema.json` carries the
table in its body (`specs/ap/ci.md` R16), complete and without an error. A row that differs is what the change is for, or a fault.

`ontology/rehearsal.sh /path/to/ont` installs the file as it is in a new directory store and holds its behaviour cases:
the criteria that refuse, the edits, the answers of functions. A new version adds its cases there and rebuilds no earlier
version; the sections below that speak of an earlier schema rebuilt by the rehearsal describe how it once worked.

## Directories the sources must never read
Each `markdown_fields` source carries an `exclude` list. A pattern prunes a
directory only when it matches the directory itself, so it is written per depth:
- `ws-daniel-prayer-login`, `problem-edit/context`, `problem-edit/runs`,
  `ws-replan/preparation/slices`: private or custody content.
- any directory named `wt`, `node_modules`, `.git`, or whose name starts with
  `target`, at depth 1, 2 and 3; any directory or file whose name contains
  `private`, `custody`, `student`, `oracle`, `secret` or `credential`, at every depth.
- any directory whose name begins with `edu-` (the Academy's entries, read only by the Academy's own task) at
  depth 1, 2 and 3: `/home/palantirkc/work/edu-*`, `/home/palantirkc/work/*/edu-*` and
  `/home/palantirkc/work/*/*/edu-*`, in the lists of `task_states`, `packets` and `reports` (version 16).
The list exists because a glob under `work/` would otherwise read those paths.
Before changing a glob or the list, enumerate matched names (no content) and
show none lies under an excluded path.

## Version 2: program state
Version 1 remains pinned in Git at
`f2d1b030bd1a0a66928ef57d9365027526e664da:ontology/work.schema.json`,
sha256 `4573ab180f63889029ae98c892c996e810f9d8140cf26726ee6d5fffbfc10605`.
Version 2 retains the original types, sources and links in meaning and adds
property descriptions. It adds five Ontology-owned types, keyed by action id:

| Type | Records | Actions |
| --- | --- | --- |
| `thread` (v5) | Task/key, consumer, consumer_kind (`domain_route`/`harness`/`none`), first_use; prior values in history | `open_thread`, `amend_thread` (requires reason) |
| `plan` (v6) | One per thread; immutable first_lines/limit_lines, current_lines, amended_by_family, scope_reviewed, optional reviewed_lines, reviewer_family, review_report | `open_plan`, `amend_plan`, `record_scope_review` |
| `hold` | Blocked effect, lifting condition/reason, `set_at` | `set_hold`, `lift_hold` |
| `decision` | Current choice per task/topic, predecessor, `decided_at` | `record_decision`, `supersede_decision` |
| `kpi` | Definition, target and latest recorded value/evidence | `define_kpi`, `set_kpi_target` |
| `measurement` | Immutable value, `observed_at`, evidence, `recorded_at` | `record_measurement` (also updates `kpi`) |
| `worker_run` | Runtime, assignment, thread, plan, layer, progress, result, start/close time | `start_worker_run`, `note_worker_run`, `close_worker_run` |

Task references are authoritative; there is no copied task-directory property.
Reverse links from a task are `holds`, `decisions`, `kpis`, `worker_runs`;
from a KPI, `measurements`; from an earlier decision, `successors`.
`supersede_decision` takes only the old decision reference and the new text,
`decided_by`, optional reason and undo; user attribution also requires nonempty quoted `user_words` and `user_form:decision`. A question refuses `user_question_is_not_a_decision`. Rules read `$decision.task` and
`$decision.topic` from the original snapshot even after marking it superseded;
the successor stores `supersedes` as that old decision reference. Two rules in
one action are atomic, including measurement creation and updating the KPI.

`agent` reads every type and may apply every action, including permission to
read properties through references. Actors on this host share the OS account;
client, agent and session attribution is self-reported, not authentication.
Rule and criterion reference reads require fresh, readable objects; missing or
unreadable references refuse, and stale source values refuse `rule_value_stale`.
Validate before apply and pass its basis as expected revisions to detect changes.

### Version 6 dispatch parameters
`open_thread(task,key,consumer,consumer_kind,first_use)` creates one task/key;
`amend_thread(thread,consumer,consumer_kind,first_use,reason)` preserves its history.
`open_plan(thread,first_lines,limit_lines,current_lines,amended_by_family)` sets
opening estimates once; Lead supplies limit_lines as 1.5 times first_lines.
`amend_plan(plan,current_lines,amended_by_family)` clears scope_reviewed but preserves reviewed_lines.
`record_scope_review(plan,reviewed_lines,reviewer_family,review_report)` records the
size justified by scope/design review; reviewed_lines below current_lines refuses
`reviewed_lines_below_current`; under version 6 equal reviewer/latest-writer families refuse `scope_review_same_family`; version 7 removes that comparison.
Families are self-declared caller values, not authenticated identities.
`start_worker_run` additionally requires thread, plan and layer (`engine`/`domain`/`harness`).
The thread must belong to the task (`thread_of_other_task`); the plan must
belong to the thread (`plan_of_other_thread`); missing plan input
uses native `invalid_parameter`; unknown plan refuses `plan_missing` before
`plan_of_other_thread` (the other plan criteria also fail).
Engine work without consumer_kind domain_route refuses `engine_without_domain_consumer`.
Consumer kind none or empty first_use refuses `missing_first_use`; whitespace-only
text is not tested, and parameter definitions have no minimum-length field.
current_lines must be at most limit_lines or present reviewed_lines, or tier must
be review; otherwise `plan_over_limit`. The legacy scope_reviewed flag is not read.
A version 5 over-limit plan without reviewed_lines needs a size-bearing review.
An amendment within reviewed_lines needs no new review. Stored numbers are read
through the required plan reference; ordered present guards the optional integer. No arithmetic,
review-content inspection or view is added by these criteria.
`record_decision` and `supersede_decision` accept optional user_words:1000 and
user_form (`decision`/`question`); user attribution requires both and nonempty user_words, otherwise
`user_decision_evidence_required`. Lead decisions may quote questions in reason.

### Times and optional values
`set_at`, `decided_at`, `started_at`, `closed_at` and `recorded_at` are UTC
application-time strings generated by `$now`, never supplied as parameters.
`record_measurement` alone takes `observed_at`: when the observation happened,
which may differ from when it was recorded. Supply normalized UTC ISO 8601,
for example `2026-11-11T00:00:00Z`. Time properties are strings, capped at 40
bytes. Caller-supplied `observed_at` uses `utc_observed_time`: fixed-width UTC
with month 01..12, each month's maximum day (February allows 29), hour 00..23
and minute/second 00..59. Leap-year validation is intentionally not required;
February 29 in a non-leap year is still admitted. The trusted `$now` destinations
keep the canonical-shape `utc_time` pattern, as required by the rule language.
Measurement
recording refuses `older_measurement` if any recorded observation time is later
than the input. Equal times are accepted for corrections; among equal times the
last applied value is current. Thus the board never moves to an older observation.
The rehearsal prints `validate` answers proving string time ordering.

`record_measurement` has two independent submission guards:
- `older_measurement` rejects an observation older than any recorded measurement,
  preventing a late stale value from moving the board backward.
- `future_observation` requires `{"le":["$observed_at","$now"]}`: give when the
  value was observed, no later than the trusted application time. It prevents
  future-dated immutable history from blocking later real observations.

The input's calendar-plausible fixed-width UTC form makes the comparison
chronological. In comparisons with `$now`, a bare word is a literal; use the
`$observed_at` parameter reference. A missing `$` matching a parameter name
refuses schema checking. Validation checks its own clock and does not promise
acceptance at a later apply; apply checks its clock inside the transaction.
Equality with application time is accepted. The rehearsal refuses both one hour
ahead and year 9999 without changing store, log or board bytes, then applies the
boundary time and a later real observation to show the board still advances.
Retry with the same `request_id`, client, agent and parameters returns
`already_applied` and preserves the original application time and object edits.

Decision reason/undo, hold lifting reason, an initial KPI target, worker session
and worker report are optional. `lift_hold.reason` supplies `hold.lift_reason`.
Omission/null skips optional assignments, preserving existing values on modify.
`set_kpi_target.target`, `note_worker_run.note` and `close_worker_run.result` are
required. A note writes `last_note`, separate from final `result`, and may also
attach a report; close preserves that progress note and requires its own final
outcome. The version 2 optional assignments need no presence guard; review criteria in
version 7 guard optional inputs with `present`. Ordinary scalar values cannot be cleared with null; this would require
a scalar-clear rule.

An action takes the full object Id returned by `search`; a view's task argument
takes only the native key. The four task-creating actions refuse absent or
retracted tasks as `unknown_task`; search for a live task before applying them.

### Worker file references and rendered cells
Worker assignments and reports use references `packet` and `report` to the
version 1 file object types; no path is copied into the worker. Use the Id from
`search`. Before a file is indexed, build the Id with its file type, the domain
namespace and the file path **relative to `/home/palantirkc/work/`**, for example:

```json
{"object_type":"packet","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"ontology-operational-base/TASK-O13.md"}
```

For a report, use `"object_type":"report"` and a report key such as
`ontology-operational-base/REPORT-O13.md`. A file reference may remain unresolved when its key or namespace is wrong;
`get` on the full Id shows whether the file object exists. Running
`ont index --source packets --source reports` can resolve a correct key for an
admitted file, but cannot fix an incorrect key or make an object for a file that
still does not exist or is excluded. A dangling
reference is still a value, not a missing property. Reference cells render the
native key alone whether or not the target is indexed: for example
`ontology-operational-base/TASK-O13.md` and
`ontology-operational-base/TASK-O13-unindexed.md`. They are readable locators
relative to the work root, not full Id JSON or document titles.

### Missing cells and retry identity
`(missing)` means a property was never set: the KPI Current/Observed/Evidence
cells before its first measurement, Target when no target was supplied,
live-worker Session or Note before one is supplied, or closed-worker Report
when no report was attached. These are intentional optional states, not errors.
Required active hold, decision and final result cells do not normally show it.

Keep the same `request_id`, client and agent when retrying an uncertain apply.
A new request id (or a different client, including CLI versus MCP) identifies a
new action and writes a second measurement. Equal time and value leave the
board unchanged while history grows. Reusing the same id with changed content
refuses `request_id_reused`. The rehearsal checks both cases, plus escaping a
pipe as `\|` and a line break as a space inside a rendered cell.

Descriptions on properties and parameters explain expected content, topic
uniqueness, time formats and evidence paths; each stays within 300 UTF-8 bytes.
The rehearsal measures native `describe` output and MCP `ont_describe` and
`ont_action_list` text sizes, asserting the MCP 262,144-byte response limit.

### Install and rehearse
Use an `ont` build with reference view arguments, reference property rule values,
`$now`, optional-value skipping and descriptions (ontology-platform PR #33), plus criterion `$now` (PR #34).
The file install route is only for disposable stores. The rehearsal requires
Bash, Python 3 and Git and takes one binary path:

```sh
ontology/rehearsal.sh /path/to/ont
```

It creates a store under `mktemp -d` (set `TMPDIR` to the authorized scratch
root), checks the frozen v1 pin, installs v1, indexes the task, packet and report fixture files
(below), installs v2, creates and lifts a v2 hold, then installs v4 and verifies the task
and v2 hold revisions are unchanged. It exercises the version 2 action/time,
retry, reference, escaping and optional-cell cases; prints six rendered blocks
(one memory-index block and five program-state blocks); and invokes the
exhaustive memory-index walk with two records. Its private stores are removed
on exit. Output sizes and time-comparison answers go to stderr. A walk failure
fails the rehearsal. Native calls must use the authorized disposable wrapper.

The index sources of `ontology/work.schema.json` name the work directory of the host, and the rehearsal reads
no file there. The directory `ontology/fixtures/work/` holds one-line files (`# <an invented title>`) at the
paths the rehearsal reads or asserts, relative to the work root: two `STATE.md`, one `TASK-O13.md` and one
`REPORT-O13.md`; no other file may lie there, because the rehearsal asserts other keys absent. The rehearsal
copies them to `work/` under its own temporary root (taken through `realpath`, as the engine refuses a root
reached through a symbolic link) before the first index, and installs every schema file of its first two stores
(each pinned version read from Git, after the assertion of its digest, and the repository's file) as a copy in
which every string that begins with `/home/palantirkc/work/` in two groups begins with that root instead: the
paths of `sources` (`glob`, `exclude`) and the arguments of the `transform` of a `primary_key` or of a property
of an object type (`replace_prefix`, `segment_after`), which form the keys of packets and reports. Descriptions
and the paths of other directories are not touched, and a parameter that only holds a path as text stays as it
is. For each copy the rehearsal asserts that replacing the root back gives the original file, but for the
`paths` of `installed_binaries` where the install rows need them moved (below), and that the count of strings
changed equals the count under the root in the copy; it prints `redirect_copy=` with the two counts of each
copy (127 source paths and 5 transform arguments in every version so far), and after the last install of those
two stores `rehearsal_sources=<n> redirected, 0 under the host's work directory`, `<n>` being the strings of both
groups over all copies. A string of either group left under the host's work directory fails the rehearsal. This
proves that the objects indexed from the fixtures have the keys they have on the host, and that the calls of the
engine name no path of the host's work directory (`strace` of the run shows none beyond the repository
checkout). The store of `ontology/memory-index-walk.py` installs the repository's file unchanged and indexes
nothing: it is outside the redirect and the trace. The rehearsal does not index the `instructions` source; the paths of
`installed_binaries` are moved to files of its own directory by the same copy. The schema file itself keeps the
host's paths in its sources.

Host installation is a separate authorized operation after review and merge:
fetch this repository, then use `ont --store <authorized-store> schema install
--from <checkout> --commit <merged-40-hex> --path ontology/work.schema.json`.
The temporary-store check establishes neither deployment nor native CLI loading.

### Generated views and remaining limits
Every program-state view takes `task` as the task's native key, for example
`workspace-strategy-reassessment-20261109`, and filters directly on the `task`
reference with `{"eq":["task","$task"]}`. Render through stdin:

```sh
set -o pipefail
printf '%s\n' '{"op":"render","view":"kpi_board","args":{"task":"workspace-strategy-reassessment-20261109"}}' | ont --store "$scratch/store.sqlite" render
```

The response's `markdown` field is the generated block. `kpi_board` shows
Observed from `observed_at`, orders by name; `active_holds` filters active and
orders by effect; `current_decisions` filters current and orders by topic;
`live_workers` filters running, orders by started_at and adds Note from
`last_note`; `closed_workers` filters closed and orders by closed_at descending
so the newest runs remain within the default row limit. Packet and Report
columns display references; closed-worker Result displays the final result.
To update an existing block, use `render --write <file> --section kpi_board
--arg task=<native-key> --preimage-dir <existing-directory>` with an explicit
store; `render --check <file>` checks drift.

Reference view arguments support equality only; safe argument characters remain
ASCII letters, digits and `._:/-`. An unrepresentable native key refuses
`reference_argument_unrepresentable`. Each view defaults to 200 rows with an
omitted-row count and a 10,000-head engine bound. Rendering is not one snapshot
across pages: finish writers first for a coherent block. Typed numeric/date
arguments, conversions and property comparison would enable KPI progress or
observation-age filtering, elapsed worker time and closed-date windows. A
hold's `until` is intentionally prose; expiry comparisons need a separate typed
expiry field. `current_decisions` needs no numeric/date comparison.

## Version 3: memory retrieval index
Version 2 remains pinned at
`2b9417c8bc96b0cbeb4ab7913aa44cb49ad8d604:ontology/work.schema.json`,
sha256 `27de5fd02c20299897720ab34543e04e6db685438c3dd7409691cb8ddae11f24`.
Every existing definition is byte-equal; grants gain only additive entries.
Version 3 adds a cross-task `memory_record` keyed by the stable record id.
Its only properties are `document_id`, `status`, optional `supersedes` and
`body_hash` (64 lowercase hex SHA-256). Git owns all title/kind/subject/body
and provenance. No real record
is populated yet. The writer supplies document_id equal to the record key and
only selects originals from `main`; these are writer contracts.
`scope_keys` remains empty in namespace `vps://palantirkc` / `root`, with no task
reference. `agent` has the same read/action grants as other Lead-written types.

### Transitions (amendments A1 and A2)
`superseded` is final: never reuse that record id. A wanted-again text needs a
new original file/id. No action clears a predecessor reference. The links are
`memory_predecessor` and reverse `memory_successors`.

| Action | Parameters | Admitted transition / refusals |
| --- | --- | --- |
| `mark_memory_record_pending` | `record`, `document_id`, `body_hash`, optional `supersedes` | Creates a record or returns pending/ready to pending with a new hash; refuses superseded as `memory_record_already_superseded` and self-supersession as `memory_successor_is_self`. Omitted predecessor preserves its value. |
| `mark_memory_record_ready` | `record` | Pending to ready; refuses missing/nonpending (`memory_record_not_pending`), a ready predecessor (`memory_predecessor_ready`) or a pending/ready successor (`memory_record_has_successor`). |
| `mark_memory_record_superseded` | `record`, `successor` | Pending/ready to superseded; refuses missing/final record (`memory_record_already_superseded`), missing/nonready successor (`memory_successor_not_ready`) or missing/unequal successor predecessor (`memory_successor_not_linked`). |
| `withdraw_memory_record` | `record` | Pending/ready to superseded without requiring a successor; refuses missing/final record (`memory_record_already_superseded`); preserves every reference. |

Required engine: `ontology-platform` commit
`a1195da6ac03219cfb05a109829cc6347df7a429` or a compatible descendant.
The criteria use ordered `all`: target-existence guards precede head reads,
and `present` guards optional parameter/property comparisons. The pending self
guard is `none(all(present($supersedes),eq($record,$supersedes)))`; it refuses
a new id naming itself. The successor backlink comparison follows
`present($successor.supersedes)` behind its target-existence guard, so a missing
backlink is an evaluated false criterion. `any` and `none` evaluate every operand;
each comparison needing a guard stays inside its own ordered `all`.

`current_memory_records` takes no arguments and selects pending/ready records,
showing Record id (`$key`), Document id, Body hash and Status in one read.
A truncated answer means **current memory unavailable**. The native default
is 200 rows with a 10,000-head bound; paging/complete reads belong to P1b.
A successor withdrawn before its predecessor becomes superseded no longer
blocks that still-current predecessor. An already superseded id stays final.
The store guarantees exclusion only for an adjacent predecessor/successor pair:
both cannot be ready. It gives no exclusion guarantee across a longer chain.
Allowed example: pending A; pending B superseding A; pending C superseding B;
ready C; withdraw B; ready A. A and C are both current. Withdrawal ends B only;
A and C are judged by their own adjacent pairs, even though retained links join
the three records.

Both replacement sequences are admitted:

1. Ready predecessor: create the pending successor, withdraw the predecessor,
   then mark the successor ready. Between withdrawal and readiness neither is
   ready; the successor remains pending and therefore remains in the view.
2. Pending predecessor: create the pending successor, mark the successor ready,
   then mark the predecessor superseded naming the successor.

The writer must avoid a second pending/ready successor for one predecessor
(A1). It must replace only a ready predecessor and never create a successor of
a pending predecessor (A2). These are writer duties, not store admission rules;
the store permits forks and the second replacement sequence above.

### Exhaustive native-store walk
Run only through an approved disposable wrapper, with a scratch root:

```sh
python3 -I -B ontology/memory-index-walk.py /path/to/wrapper /path/to/scratch
python3 -I -B ontology/memory-index-walk.py /path/to/wrapper /path/to/scratch --records 2
python3 -I -B ontology/memory-index-walk.py /path/to/wrapper /path/to/scratch --records 3 --depth 4
```

The breadth-first walk explores every action/record/predecessor/successor choice,
including omitted/self predecessors and absent targets. Each action runs on a
copy of its source store; each new abstract state retains its shortest history.
States contain every record's status and predecessor. Document ids equal keys;
one fixed valid hash represents all hashes because no criterion reads them.
The script checks that abstraction premise against the schema. Bounds are
2,000 states, 100,000 native calls and 1,150 seconds, with 20-second call timeouts.
A bound stops with its own message. If three records exceed 20 minutes, report a
complete two-record walk and a stated-depth three-record walk instead.

- I1: superseded in a source state remains superseded in every outgoing state.
- I2: a record and its predecessor are never both ready.
- I3: a pending/ready record never names itself as predecessor.
- I4: every pending record can reach ready or superseded; reverse graph search
  checks this, with actual withdrawal witnesses at a bounded-depth frontier.
- I5: the view equals exactly all pending/ready records, including id/hash/status.

A failure prints the shortest action sequence and exits nonzero; I4 runs after
graph closure, so an earlier violation leaves I4 unverified. Artifacts include
states, native requests/answers, transitions and a summary with applied/refused
counts, bounds, elapsed time and exit. No operational store is selected by default.
An edge counts as refused only with exit 2, status `refused`, code
`submission_criteria`, and exactly the failed-code set the independent oracle
expects. Evaluation/parameter/rule errors and every unexpected code fail with
the shortest path. The summary includes refusal totals per expected code (one
edge may fail several criteria), unexpected-code count and completed depth.
At closure, the walk self-test follows native graph edges for both replacement
sequences and, with three records, the allowed withdrawn-middle example above.

## Version 4: derive grants
Version 3 remains pinned at
`e01ac49b6b62a0511d5bf7979cc3e1d8a1fcaa28:ontology/work.schema.json`,
sha256 `acd5b124d11f2cfb1b82161774b70e060318fd3607f9fb24ef122e12d249e96d`.
Every existing definition is byte-equal. Apart from the version number, the
only change is the one `agent` grant's additive `derive` list:
`hold`, `decision`, `kpi`, `measurement`, `worker_run`. These are the types
read by the five program-state views, plus `measurement`. Read and action
grants are unchanged; `memory_record` has no derive grant.

With an engine supporting count aggregation (ontology-platform PR #41), the
rehearsal runs this request against its disposable store:

```sh
set -o pipefail
printf '%s\n' '{"object_type":"worker_run","group_by":["status"],"metrics":["count"]}' | ont --store "$scratch/store.sqlite" aggregate
```

The observed result shape is below (inside the CLI's `status: ok`, `result`
envelope). `oldest_observed_at` is the rehearsal fixture's timestamp:

```json
{"basis":{"oldest_observed_at":1794362461,"partial":0,"qualified":true,"scanned":4,"stale":0,"stale_sources":[],"unresolved_excluded":0},"groups":[{"count":2,"key":{"status":"running"}},{"count":2,"key":{"status":"closed"}}],"kind":"aggregation"}
```

The rehearsal asserts both exact enum groups and separately checks that
`{"object_type":"memory_record","metrics":["count"]}` refuses with
`derive_forbidden`. This source change grants no live-store installation;
installation remains a separate authorized operation.

## Version 7: reviews and write sets
`review` is the sole record of a model's verdict on an exact head: task, kind
(`packet`, `integrated`, `design`, `integration`), optional repository/pull_request,
head and optional base (40-hex commit or 64-hex design digest), optional worker
runs, model, effort, prompt path/digest, optional report path/digest, verdict,
account, session, status and application times. Keys come from `$action_id`.
`file_path` checks an absolute printable ASCII path without spaces, 2 to 400 bytes;
callers keep paths below `/home/palantirkc/work/` and supply their
SHA-256 digests (`sha256_hex`). `memory_body_hash` remains unchanged.
`start_review` refuses `unknown_task` and `duplicate_running_review` for an
existing running review of the same task, head and kind. `close_review` refuses
`review_not_running`, and `report_required` unless both report and digest are
supplied or verdict is `abandoned`. `reviews(task)` renders newest starts first.
`agent` may read/derive reviews and apply both actions.

`worker_run.write_set` and the optional `start_worker_run.write_set` parameter
are ordered arrays of repository-relative patterns: relative paths without
empty, `.` or `..` components or backslashes, optionally ending in `/**`, with
no other `*`, `?` or `[` wildcard. `write_pattern` checks each member against
`^[A-Za-z0-9._][A-Za-z0-9._/+@-]{0,296}(/\*\*)?$`; the schema has no
member-count bound.
Members use ASCII letters, digits and `._/+@-`, begin with a letter, digit, `.`
or `_`, and may have a final `/**`. The tracked-path character check finds 0
incompatible paths in `agent-platform`; the Lead measured 0 in `ontology-platform`
and 27 non-ASCII tracked paths in one directory of `education-platform`, which
packets name by the directory and `/**`.
`ap unit` checks a unit's changed paths against the write set of its page, not
against stored records (see [One unit](../crates/ap/README.md#one-unit)).

`record_scope_review` retains every existing family field and parameter but
no longer compares families. Its optional `review` reference must be closed
(`review_not_closed` otherwise) and is stored in `plan.review`. All version 6
properties remain declared; existing objects need no migration. The rehearsal
runs the old family refusals on version 6 before installing version 7, then
checks review transitions, write-set dispatch and existing-object compatibility.

`review.running_in` is set by `start_review`, cleared by `close_review`, followed
only by the duplicate criterion, and never set by a caller.
`worker_run.running_in` is set by `start_worker_run`, cleared by `close_worker_run`,
followed only by the duplicate criterion, and never set by a caller.
An applied `close_worker_run` or `close_review` answers two edits of the same object.
`status` remains the running/closed statement used by views and other criteria.
For a new type, a uniqueness criterion must link through a reference that is
set only while the object is open and cleared by its closing action (LENS F43).
Version 6 and earlier version 7 objects without `running_in` can still be noted
and closed, but do not block a new start with the same name/head/kind; no migration
is performed. The duplicate criteria basis contains only running objects, including after a later schema install; the engine still reads every closed object as a reverse-link candidate because a cleared `running_in` is `missing`, which its candidate index treats as unknown, until engine item G3.

## Version 8: install attempts and revoked reviews
Version 7 remains pinned at
`ccb15142dbe19f2e04ad1c5d445048336db60d08:ontology/work.schema.json`,
sha256 `6f6d2acc4a45ccc7e2f25268d458f9b6fabc5ab10fb85231d0fa81eaf68373f4`.
Every definition of version 7 reads the same except two additions to `review`
and one new view: `review_status` gains `revoked`, `review` gains the optional
`revoked_at` (`utc_time`) and `revoke_reason` (at most 100 bytes), and the view
`installs` is added. No existing view changes.

`install` is the record of one install attempt on one `installed_artifact`:
started before an installer runs, closed after a read of the target, so that a
dead run is found and "once" is decided by the store. It is Ontology-owned, keyed
by `$action_id`, titled by `commit`. Its properties: `target` (the
`installed_artifact`), `kind` (`forward`, `rollback`), `repository`
(`owner/name`), `commit` (installed, or rolled back to), `attempt` (1 for the
first on this target and commit), `from` (what a read of the target showed
before), optional `from_sha256` (the digest of the target file before: the name
of the copy the installer keeps is made of it, and a dead run leaves no other
handle), `by` (a timer's invocation or a Lead's session), optional `head` (the
accepted head whose merge is `commit`), `review` (its accepting review),
`reviews` (every accepting review of the installed range), `past` (commits a
Lead stepped over, 40 hex each joined by one space, at most 2,049 bytes),
`reason`, `rolls_back` (for kind `rollback`: the attempt whose install it
undoes); then `status` (`running`, `closed`), `started_at`, `running_in`, and
after the close `outcome` (`installed`, `not_started`, `failed_restored`,
`failed`), `to` (what the read after the installers showed),
`rollback_binary` (the copy of the file the installer kept) and
`rollback_content` (the tarball of the content it kept), both `file_path`,
`code` and `closed_at`. Links: `install_target` (reverse `installs`),
`install_running_target` (reverse `running_installs`), `install_review`
(reverse `review_installs`), `install_reviews` (reverse `range_installs`),
`install_rolls_back` (reverse `rolled_back_by`).

| Action | Parameters | Refusals, in this order |
| --- | --- | --- |
| `start_install` | `target`, `kind`, `repository`, `commit`, `attempt`, `from`, `by`; optional `head`, `review`, `reviews`, `past`, `reason`, `from_sha256`, `rolls_back` | `unknown_target` (no such installed file); `install_running` (an `install` of this target is running); `review_not_accepting` unless `kind` is `rollback` or `review` and `head` are given, the review exists and is closed, of kind `packet`, with verdict `accept`, of `repository` and of exactly `head`; `unknown_rolled_back` (`rolls_back` names no `install`) |
| `close_install` | `install`, `outcome`, `to`; optional `rollback_binary`, `rollback_content`, `code` | `install_not_running` |
| `revoke_review` | `review`, `reason` (at most 100 bytes) | `review_not_closed`: a running review, and one already revoked |

`start_install` creates the object with every parameter, `status: running`,
`started_at: $now` and `running_in: $target`; `close_install` sets the five
values, `status: closed`, `closed_at: $now` and clears `running_in`, and answers
two edits of the same object. `running_in` follows the rule of version 7 for a
new type: set by the start, cleared by the close, followed only by the duplicate
criterion. A second running attempt of one target is refused; another target is
admitted; a closed attempt cannot be closed again; the same request id with the
same parameters answers `already_applied` and creates no second object.
`reviews`, `past` and `rolls_back` are the caller's words: no criterion reads
the elements of `reviews` or `past`, and `rolls_back` is only checked to exist;
the store holds the rule for `review` alone. A search has no order, so the newest
attempt of a target is found by reading its attempts and ordering them by
`started_at` (one attempt runs per target at a time). The view `installs` takes
no argument and shows one row per attempt, newest `started_at` first, with the
columns Started, Kind, Commit, Attempt, Status, Outcome, To and By.

`revoke_review` sets `status: revoked`, `revoked_at: $now` and
`revoke_reason`; `verdict`, report and `closed_at` stay. A revoke of a review
that is still `running` applies nothing (`ap review revoke` posts the failure as
before); that review can still be closed. Every reader of a closed review reads
`status` `closed`, so none finds a revoked one: `record_scope_review` refuses
it with `review_not_closed`, `start_install` with `review_not_accepting`, and
the come-back of `ap unit` does not reuse it (see [One review](../crates/ap/README.md#one-review)).
`agent` reads and derives `install` and applies the three actions. The caller of
`start_install` and `close_install` is `ap deliver`, with the client and agent
`ap-deliver` (see [Delivery](../crates/ap/README.md#delivery)).

Version 8 remains pinned at
`64fb1f59c6ff426807886d5a10397f5be3e496fa:ontology/work.schema.json`,
sha256 `8b4b4236d9e5cff8ce3286211682cc977f4cdf1fdbfb36b42aefa08021e04d23`.
The rehearsal runs the rows of version 7 on the pinned version 7 file, starts a
review and closes two reviews with `accept` there, installs the pinned version 8
file, closes the running review and revokes one closed review; it then installs
version 9 (below) and later names the other review as the `review` of a
forward attempt. `installed_artifact` is owned by a source of four
paths under `/usr/local/bin` that need not exist where the rehearsal runs, so the
install rows run on the copy of this file that also moves those paths (two
files of the rehearsal's own directory), the one copy of "Install and rehearse"; the rehearsal
asserts that every other member is equal to the file's, whose version it keeps (above the installed 9). It prints the basis of the search of
`ap unit` made before this change, for the review closed under version 7
(`v8_upgrade_search_basis=`): on this engine a filter on an optional property
(`repository`, `verdict`, `report_sha256`) answers `qualified: false` as soon as
one scanned review lacks that property (a running or an abandoned review,
whatever its schema version), while `unresolved_excluded` stays 0, so the basis
does not name the object that made it unqualified. The read a caller can rely on
is the row `v8-upgrade-closed-review-qualified`: a search by properties that
every review has (`kind`, `head`, `status`, and a task) is qualified, and
`verdict`, `repository` and the report's digest are compared on the objects of
the answer. `ap unit` and `ap deliver` read an accepting review only this way,
through one function (`accepting` in `crates/ap/src/review.rs`).

## Version 9: the objective, the backlog item, the order of a task and the triage of the user's rows
Version 8 remains pinned at
`64fb1f59c6ff426807886d5a10397f5be3e496fa:ontology/work.schema.json`,
sha256 `8b4b4236d9e5cff8ce3286211682cc977f4cdf1fdbfb36b42aefa08021e04d23`.
Version 9 only adds. Every object type, action type, link type, view, value type
and grant of version 8 reads the same; `decision` gains five optional
properties, the grants gain the three new types and the fourteen new actions, and
the version number changes. The rehearsal installs version 9 over the store that
the rows of version 8 leave, compares 19 named objects (listed under "Install over
version 8" below) and every view before and after, and then applies `record_decision` and refuses a duplicate
of a review started under version 8 (`duplicate_running_review`).

A "current row of the user with words" below is a `decision` of the named task
with `status` `current`, `decided_by` `user` and a nonempty `user_words`. Every
"later than" compares two stored times of one-second resolution: a row recorded
in the same second as the stated or confirmed time is not later (the
rehearsal moves its own clock by one second before each such row). All the types
are Ontology-owned and written only by the actions; they are keyed by the action
id, except `board`, keyed by its task's key.

### `objective`: the state the user wants
Properties: `task`, `name` (at most 60 bytes), `statement` (600), optional `check`
(400, a command whose exit 0 shows the objective holds), `rank` (integer),
`status` (`stated`, `confirmed`, `retired`), `source` (a `decision`), `stated_at`,
`confirmed_by` (a `decision`) and `confirmed_at`, `retire_reason` and
`retired_at`, and the last check: `last_exit`, `last_line` (200),
`last_checked_at`. Links: `objective_task` (reverse `objectives`),
`objective_source` (`sourced_objectives`), `objective_confirmed_by`
(`confirmed_objectives`).

| Action | Parameters | Refusals |
| --- | --- | --- |
| `state_objective` | `task`, `name`, `statement`, `rank`, `source`; optional `check` | `unknown_task`; `source_not_user_words` (the source is not a current row of the user with words of this task); `name_used` (any objective of the task ever had the name, a retired one too) |
| `restate_objective` | `objective`, `statement`, `source` | `objective_not_live` (retired); `source_not_user_words`; `confirmed_needs_later_row` (the objective is `confirmed` and the source was not decided later than `confirmed_at`) |
| `confirm_objective` | `objective`, `row` | `objective_not_stated`; `row_not_user_words`; `row_is_source_or_earlier` (the row is the source, or not decided later than `stated_at`) |
| `amend_objective` | `objective`, `decision`; optional `rank`, `check` | `objective_not_live`; `row_not_current` (not a current decision of the task); `nothing_to_amend` (neither `rank` nor `check`) |
| `retire_objective` | `objective`, `reason`; optional `row` | `objective_not_live` (retired already); `confirmed_needs_later_row` (a confirmed objective needs a row of the user with words decided later than `confirmed_at`) |
| `record_check` | `objective`, `exit`, `line` | `objective_not_live`; `objective_without_check` (the objective has no `check`: a result is recorded only where a check command stands) |

`restate_objective` modifies the same object: `statement`, `source`, `stated_at`
`$now`, `status` `stated`, and `confirmed_by` cleared. `confirm_objective` sets
`confirmed`, `confirmed_by` and `confirmed_at`. A time cannot be cleared, so
`confirmed_at` stays after a restate; it means something only while `status` is
`confirmed`, and the criterion of `restate_objective` and `retire_objective`
reads it only for a confirmed objective: an objective that was never confirmed,
or was restated since, is restated with any current row of the user.
`amend_objective` changes `rank` or `check` and nothing else, and does not change
the status. Reading an earlier statement back: `ont get` on the objective prints
`objects[0].observations[]`, one entry per edit, each with its full `fields`; the
statements, with consecutive repeats removed, are the sentences in the order they
were stated (`ont` has no command that prints the action log). The rehearsal reads
them back this way.

### `item`: one piece of work that was asked for
Properties: `task`, `key` (60 bytes), `title` (200), `statement` (400), `objective`,
`origin` (a `decision`), `first_use` (300), `state` (`queued`, `in_work`, `done`,
`dropped`), optional `repository` (200) and `branch` (100), `review`, `evidence`
(600), `release_reason` (400), `drop_reason` (600), and the times `added_at`,
`started_at`, `closed_at`, `dropped_at`. Links: `item_task` (reverse `items`),
`item_objective` (`objective_items`), `item_origin` (`originated_items`),
`item_review` (`closed_items`: the items a review closed).

| Action | Parameters | Refusals |
| --- | --- | --- |
| `add_item` | `task`, `key`, `title`, `statement`, `objective`, `origin`, `first_use`, all required | `unknown_task`; `origin_not_current` (not a current decision of the task); `objective_not_live` (of another task, or retired); `key_used` (any item of the task ever had the key, a dropped one too) |
| `amend_item` | `item`; optional `title`, `statement`, `first_use`, `objective` | `item_closed` (done or dropped); `objective_not_live` (a given objective is of another task or retired) |
| `start_item` | `item`; optional `repository`, `branch` | `item_not_queued`; `item_not_ordered` (the board of the item's task does not name the item); `repository_and_branch` (only one of the two is given, or the item holds a repository and the call gives none) |
| `release_item` | `item`, `reason` | `item_not_in_work` |
| `close_item` | `item`; optional `review`, `evidence` | `item_not_in_work`; `review_or_evidence`; `review_closes_another_item` |
| `drop_item` | `item`, `reason` | `item_done_or_dropped` |

`add_item` sets `state` `queued`. `start_item` sets `in_work`, `started_at` and,
when given, `repository` and `branch`; `release_item` returns to `queued` with
`release_reason`; `close_item` sets `done`, `closed_at` and its `review` or
`evidence`; `drop_item` sets `dropped`, `drop_reason` and `dropped_at`. No action
reopens a done or dropped item: each action refuses every state it does not
start from, and a defect of a done item is a new item. A property that was set
cannot be cleared, so a repository stays on an item after `release_item`; that is
why `start_item` refuses a start without a repository on an item that holds one:
an item that ever had a repository closes only with a review. A new start may
name another repository and branch.

`close_item` takes one of two forms. An item with a repository needs a `review`
that is `closed`, has verdict `accept`, and is of the item's task and the item's
repository, and no `evidence`. An item without a repository needs `evidence` and
no `review`. Any other combination answers `review_or_evidence` (a running,
abandoned, revoked, other-repository or other-task review, a review with
evidence, and neither, are rows of the rehearsal). A review that another item
already names answers `review_closes_another_item`. That is all the store binds
of a review: its task, its repository, `closed` with the verdict `accept`, and
named by no other item. That the review is the one of the item's own pull request
is held by the caller (`ap unit` passes the accepting review of the pull request
it merged); the `review` has no property that names the item in this version.

### `board`: the order of a task's work
Properties: `task`, `order` (an array of references to `item`, kept in the order
given: the rehearsal reads back a list of five, a replacement and an empty list),
`reason` (600) and `set_at`. A board is
keyed by its task's key, which the caller writes in the `board` parameter; there
is at most one per task. Links: `board_task` (reverse `boards`), `board_order`
(reverse `ordering_boards`: the boards that name an item), and, from `decision`, `decision_triage_item`
(`triaged_rows`) and `decision_triage_objective` (`intent_rows`).

| Action | Parameters | Refusals |
| --- | --- | --- |
| `set_order` | `board`, `task`, `order`, `reason` | `unknown_task`; `board_of_another_task` (the board is of another task, or the task has a board and the call names a second one) |

`set_order` creates the board at its first use and replaces the whole list,
`reason` and `set_at` afterwards. It takes no row and the board holds no
reference to one: a property cannot be cleared, so a later order given without a
row would keep naming the earlier row. When a row of the user caused the order,
the `reason` names the topic of that row.

### Triage of the user's rows
`decision` gains the optional properties `triage` (`item`, `intent`,
`not_adopted`, `none`), `triage_item`, `triage_objective`, `triage_reason` and
`triaged_at`. `triage_decision(decision, triage; item, objective, reason)` sets
them once on a row. Any current row decided by the user is triaged, with or
without `user_words`: rows recorded under versions 2 to 4 have none and are still
current (the rehearsal records one under version 2 and triages it after version 9).

| Refusal | When |
| --- | --- |
| `not_a_user_row` | the decision is not current, or not decided by the user |
| `already_triaged` | the row has a `triage` |
| `item_required` | `triage` is `item` and `item` is missing or of another task than the row |
| `objective_required` | `triage` is `intent` and `objective` is missing or of another task than the row |
| `reason_required` | `triage` is `not_adopted` or `none` and `reason` is missing |
| `reference_not_for_triage` | `item` is given with a word other than `item`, or `objective` with a word other than `intent`: a reference is stored only under the word that chose it |

A row of version 8 or earlier has no `triage`; nothing triages it by itself.

### What the store does not check
- The elements of `order`. The engine cannot test each element of an array
  parameter in a criterion, so a done or dropped item, an item of another task, a
  dangling reference and one item named twice are stored, and so is an empty list
  (the rehearsal stores an item of another task, a dangling element and an empty
  list; the engine stores `[A, A, C]` as given). The check lives in `start_item`: it refuses an item that no board of the
  item's own task names (`item_not_ordered`), including an item that only another
  task's board names; a reader that prints the order shows the elements that fail.
- That a row is about the thing it is cited for. A row is checked for its task,
  its status, its author and its words, and by its time where a rule says so; the
  store does not read what it says. The same holds for the `evidence` text of an
  item and for the `check` command and the `line` of an objective.
- That the key of a board equals its task's key: that is the caller's convention;
  only the task, through `board_of_another_task`, is checked.

### Install over version 8 and the rehearsal
`ont schema install` of version 9 over a store at version 8 changes no object:
the rehearsal asserts it by reading 19 objects written under version 8 and
earlier (a task, a packet and a report, one hold, three decisions: a Lead row, its
successor and a row of the user without words recorded under version 2, one KPI,
one worker run, one thread, one plan, and eight reviews: closed, running and
revoked) and the views before and after; measurements, the other holds, workers,
threads and plans and every install record are not in that list, and it
checks that `ont_describe` and `ont_action_list` stay within the MCP limit of
262,144 bytes. Version 9 has no new view or function. Delivery refuses with
`schema_differs` while the store's version differs from the repository's, so the
host's store is installed once, by the authorized step above, and delivery
installs again after it. An installed version cannot be taken back by a revert;
the way back is a later version.

An empty string is no value. Every string parameter of the fourteen actions,
except `line` of `record_check` (a check may print nothing), has the value type
`nonempty_text` (a string of at least one character of any kind: spaces, line
breaks and bytes outside ASCII included), so `""` is refused with
`invalid_parameter` before any rule runs. No refusal code was added for it, and no
rule reads an empty value: an objective never holds an empty `check`, so
`record_check` records only where a check command stands; `close_item` never
closes on an empty `evidence`; `triage_decision` never takes an empty `reason`;
`start_item` never stores an empty `repository` or `branch`.

The rows of version 9 run after the rows of version 8, each refusal before the
action it guards, with the answer's code asserted (a row of several failed
criteria asserts the whole set). They are in `ontology/rehearsal.sh` under the
comment "Version 9".

## Version 10: requests, intents, criteria
Version 9 remains pinned at
`8379ae651929853d6fb2df79559ece4a98c5f551:ontology/work.schema.json`,
sha256 `faba52d93401384cdc6146a7f505c61dafc4a87662deb284dfc689f19a58d298`.
Version 10 only adds: every value type, source, object type, link type, action type and view of version 9
reads the same, byte for byte in canonical JSON, and the one grant gains the three new types (read and
derive) and the seventeen new actions. The new types are the user's side of the life cycle of work:

1. Every message of the user that orders, decides, prefers, corrects, stops, answers or delegates is a
   `request`, recorded in the user's own words (`record_request`). It starts `unrouted`.
2. A request is routed to the `intent` it is part of (`draft_intent` routes the request that started the
   intent, `route_request` any other), or set aside as part of no intent (`set_request_aside`).
3. An intent is drafted, gains its success criteria (`add_criterion`), and is confirmed by the user's own
   word routed to it (`confirm_intent`), or by the Lead under a delegation of the user
   (`confirm_intent_delegated`). The Lead may proceed on a draft before that (`assume_intent`).
4. Each `criterion` is checked (`check_criterion`) or waived by the user (`waive_criterion`); the intent
   closes `met` when none is `open` or `fail` (`close_intent`), or is retired (`retire_intent`).

All three types are Ontology-owned and written only by these actions. `request` and `criterion` are keyed by
the action id; `intent` is keyed by the native key of the parameter `intent` of `draft_intent` (the engine's
`/native_key` form, as `board` is), has no `title` and is shown by that key. A time below is a stored UTC
time of one-second resolution; "later" is strictly later: a request said in the same second as the
intent's last amendment does not confirm it (the rehearsal moves its clock by one second).

### `request`: one message of the user
| Property | Type | Meaning |
| --- | --- | --- |
| `words` | string, 24,000 bytes | the user's own text, in the user's language; no action changes it |
| `words_verified` | boolean | true when a program read the words from a session record; set once, and unverified words become verified only by a `supersede_request` that carries the verified ones |
| `truncated`, `record` (400) | boolean, string; optional | the words were cut; the session record they were read from |
| `reading` | string, 1,000 | what the agent took the message to mean, in English |
| `kind` | `order`, `decision`, `preference`, `correction`, `stop`, `answer`, `delegation` | a `delegation` hands the confirmation of named intents to the Lead for a time the user does not step in |
| `topic` | string, 120 | a label, not unique (view `requests_by_topic`) |
| `said_at`, `recorded_at` | UTC time | when the user said it (never after the recording); when it was recorded (`$now`) |
| `session` (120), `runtime` (40) | string, optional | where it was said |
| `status` | `current`, `superseded` | superseded by a correction or, for a delegation, by `end_delegation` |
| `supersedes` | `request`, optional | the request this one corrects |
| `route` | `unrouted`, `intent`, `aside` | |
| `intent` | `intent`, optional | the intent while `route` is `intent`; cleared by `set_request_aside` |
| `route_reason` | string, 600, optional | valid only while `route` is `aside`: a scalar cannot be cleared, so the reason of an earlier aside stays as history |
| `routed_at` | UTC time, optional | the last route or aside |
| `legacy_decision` | `decision`, optional | the row of version 9 this request was carried from |

| Action | Parameters | Effect | Refusals |
| --- | --- | --- | --- |
| `record_request` | `words`, `words_verified`, `reading`, `kind`, `topic`, `said_at`; optional `truncated`, `record`, `session`, `runtime`, `legacy_decision` | a `current`, `unrouted` request | `words_empty`; `said_in_the_future` (`said_at` after now: a local time written with `Z`); `legacy_not_a_user_row` (a `legacy_decision` is given and is not a decision decided by the user); `legacy_already_carried` (a request already carries that decision) |
| `supersede_request` | `request` and the parameters of `record_request` but `legacy_decision` | the old request `superseded`; a new `current`, `unrouted` one with `supersedes` | `request_not_current`; `words_empty`; `said_in_the_future`; `request_confirms_an_intent` (the request is the `confirmed_by` of an intent: amend that intent first, which clears the confirmation) |
| `route_request` | `request`, `intent` | `route` `intent`, the reference, `routed_at` | `request_not_current`; `unknown_intent`; `intent_closed` (`met` or `retired`); `request_confirms_an_intent` |
| `set_request_aside` | `request`, `reason` | `route` `aside`, `route_reason`, `routed_at`; the reference `intent` cleared | `request_not_current`; `reason_empty`; `request_confirms_an_intent` |
| `end_delegation` | `request`, `stopped_by` | the delegation `superseded`; the intents it confirmed keep it as their history | `not_a_delegation` (not a current request of kind `delegation`); `by_not_the_users_word` (`stopped_by` is not a current `order`, `decision`, `correction` or `stop`); `by_not_later` (`stopped_by` was not said later than the delegation) |

The second parameter of `end_delegation` is `stopped_by`, not `by`: a rule that modifies an object, sets or
clears a reference changes the first parameter, in name order, that refers to the rule's type, and both
parameters refer to `request`. The rehearsal asserts that the action changed the delegation and nothing
else.

### `intent`: one objective of the user
| Property | Type | Meaning |
| --- | --- | --- |
| `outcome` | string, 1,200 | what is true when it is met, as sentences that can be checked |
| `why` (800), `not_included` (800), `constraints` (800) | string, optional | the need; what is not wanted; the limits the work keeps |
| `first_user` | string, 600 | who or what uses the result first, and the real run that shows it |
| `questions` | array of `{question, default, answer}`, optional | open questions; `question` and `default` are nonempty, `answer` is empty until answered: each question has a default by its type |
| `origin` | `request` | the request that started it |
| `status` | `draft`, `assumed`, `confirmed`, `met`, `retired` | |
| `amended_at` | UTC time | the time of `draft_intent` or of the last `amend_intent` |
| `confirmed_by`, `confirmed_at`, `confirmed_delegated` | `request`, UTC time, boolean; optional | the confirming request (a delegation when `confirmed_delegated`); `confirmed_at` is valid only while `status` is `confirmed` or `met` |
| `assumed_reason` | string, 600, optional | valid only while `status` is `assumed` |
| `lead_session` (120), `lead_named_by` | string, `request`; optional | the session that leads it and the user's word that named it |
| `directory` (300), `notes` (4,000) | string, optional | the task directory; the Lead's free text for the next Lead |
| `closed_at`, `closed_reason` (600) | optional | the close as `met` or `retired` |

| Action | Parameters | Effect | Refusals |
| --- | --- | --- | --- |
| `draft_intent` | `intent`, `outcome`, `first_user`, `origin`; optional `why`, `not_included`, `constraints`, `questions`, `directory` | a `draft` with `amended_at`; the origin's `route` `intent`, its `intent` and `routed_at` | `origin_not_current`; `origin_confirms_an_intent`; `outcome_empty`; `first_user_empty`; a key used before: `revision_conflict` from the engine |
| `amend_intent` | `intent`; optional `outcome`, `first_user`, `why`, `not_included`, `constraints`, `questions`, `directory` | given members replace their values; `status` `draft`, `amended_at`, `confirmed_delegated` false, `confirmed_by` cleared | `intent_closed`; `outcome_empty` and `first_user_empty` (given and empty) |
| `note_intent` | `intent`, `notes` | `notes` only | `intent_closed` |
| `name_lead` | `intent`, `session`, `by` | `lead_session`, `lead_named_by` | `intent_closed`; `by_not_the_users_word` (not a current `order`, `decision` or `delegation`); `by_not_routed_here` (`by` is not routed to this intent) |
| `assume_intent` | `intent`, `reason` | `draft` becomes `assumed` with `assumed_reason` | `intent_not_draft`; `not_the_lead` (the actor's role is not `lead`); `reason_empty` |
| `confirm_intent` | `intent`, `by` | `draft` or `assumed` becomes `confirmed`: `confirmed_by`, `confirmed_at`, `confirmed_delegated` false | `intent_not_open`; `by_not_the_users_word` (not a current `order`, `decision` or `answer`); `by_not_routed_here`; `by_older_than_amendment` (`by` was not said later than `amended_at`); `no_criterion` (no criterion of the intent is in a state other than `waived`) |
| `confirm_intent_delegated` | `intent`, `delegation`, `reason` | `draft` or `assumed` becomes `confirmed` by the delegation, `confirmed_delegated` true; the reason stays in the action log | `intent_not_open`; `not_the_lead`; `not_a_delegation`; `reason_empty`; `no_criterion` |
| `close_intent` | `intent`, `reason` | `confirmed` becomes `met`, `closed_at`, `closed_reason` | `intent_not_confirmed`; `criterion_not_passed` (a criterion is `open` or `fail`) |
| `retire_intent` | `intent`, `reason` | any status but `met` and `retired` becomes `retired` | `intent_closed`; `reason_empty` |

A delegation may confirm several intents, so it need not be routed to each. Once it confirmed one, it can no
longer be routed, set aside or superseded (`request_confirms_an_intent`): route it or set it aside before its
first use. `end_delegation` is how the user ends it.

### `criterion`: one success criterion of an intent
| Property | Type | Meaning |
| --- | --- | --- |
| `intent` | `intent` | |
| `statement` | string, 600 | checkable true or false |
| `check` | string, 800 | the command, test, eval with its threshold, or the real run to observe |
| `baseline` | string, 300, optional | for a number: its value before, with source and time |
| `state` | `open`, `pass`, `fail`, `waived` | |
| `evidence` (1,000), `checked_at` | optional | the output of the last check, or the reason of the waiver |
| `waived_by` | `request`, optional | the user's word that waived it |
| `added_at` | UTC time | |

| Action | Parameters | Effect | Refusals |
| --- | --- | --- | --- |
| `add_criterion` | `intent`, `statement`, `check`; optional `baseline` | an `open` criterion | `intent_closed`; `statement_empty`; `check_empty` |
| `check_criterion` | `criterion`, `state`, `evidence` | `state` (`pass` or `fail`), `evidence`, `checked_at` | `state_not_a_result` (`open` or `waived`); `evidence_empty`; `criterion_waived` |
| `waive_criterion` | `criterion`, `by`, `reason` | `waived`, `waived_by`, the reason as `evidence` | `by_not_the_users_word` (not a current `decision`, `order` or `answer`); `by_not_routed_here` (not routed to the criterion's intent); `reason_empty` |

### Links, grants and views
Links, each named forward and reverse: `request_intent` / `intent_requests`, `intent_origin` /
`request_started_intents`, `criterion_intent` / `intent_criteria`, `request_supersedes` /
`request_successors`, `request_legacy_decision` / `decision_carried_requests`, `intent_confirmed_by` /
`request_confirmed_intents`, `intent_lead_named_by` / `request_named_leads`, `criterion_waived_by` /
`request_waived_criteria`. The refusals `request_confirms_an_intent`, `origin_confirms_an_intent`,
`legacy_already_carried`, `no_criterion` and `criterion_not_passed` read them in reverse.

Views: `requests_unrouted` (current requests not routed yet, oldest first), `requests_by_topic` (argument
`topic`: its current requests, newest first, with their route), `intents_open` (`draft`, `assumed` or
`confirmed`, by key), `criteria_of_intent` (argument `intent`, the intent's key).

### What the store does not check
- At most five questions per intent: an array has no length bound in the schema language. `ap` holds it.
- The form of an intent's key (lower-case letters, digits and `-`, at most 60 bytes): the engine checks
  only that a native key is 1 to 512 bytes. `ap` holds it.
- That a request's words are the user's: the engine does not know who calls. `words_verified` says whether
  a program read them from a session record.

### The migration
`ontology/migrate <store> <before> <after>` is the script delivery runs after it installed a new version.
It runs `$ONT_BIN` (default `ont`) with `--store`, every `action apply` with `--client migrate` and without
`ONT_AGENT` and `ONT_ROLE`, so that the action id of a request id is the same whoever runs it.

The step of version 10 carries every current decision of the user with nonempty `user_words` into a
request: it searches decisions by `status` `current` and `decided_by` `user`, following `continuation` and
requiring `basis.qualified`, reads each row with `get` (a search answer carries no property), and stops
with a non-zero exit, having applied nothing, unless the rows it read equal the `aggregate` count of the same
filter. For each row with words: `record_request` (`words` the user's words, `words_verified` false,
`reading` the decision's `text`, `kind` `decision`, its `topic`, `said_at` its `decided_at`,
`legacy_decision` the row; request id `migrate-10-<key of the row>`), then `set_request_aside` with the
reason `carried from version 9`, followed by `, triage <word>` when the row was triaged (request id
`migrate-10-aside-<key>`). The carried requests are current, found by topic, and not in
`requests_unrouted`: the triage of version 9 pointed at objectives and items, which have no counterpart here.
A record that answers `already_applied` is still followed by its aside, so a run that was interrupted
between the two completes it. A row is already done when both answered `already_applied`, when the
record ended `legacy_already_carried`, or (since version 11) when the record answered `already_applied` and
the aside was refused `request_id_reused`: the row was triaged with the old verb after an earlier run carried
it and set it aside, so the reason differs under the same request id. The script changes no decision, prints one line
`{"carried": n, "already": m}` and exits 0 only when every row ended applied or already done.

The contract every later version keeps: the script stays in the tree; it names the highest version it knows
and holds one step per version (a version without work is an empty step); for a pair it runs the steps of
every version above `before` up to `after`; on a pair it does not know (`after` above the highest version, or
`before` not below `after`) it changes nothing, prints `{"status":"unknown_pair"}` and exits 2; and it
carries no row twice: a second run with the same arguments changes nothing but for rows the old actions
added in between. The file is committed executable (mode `100755`): delivery skips one that is not.

### Install over version 9 and the rehearsal
The rehearsal now installs version 9 from Git by its commit and digest, and then the repository's file
(as the copy of "Install and rehearse", which also moves the paths of `installed_binaries`) over it; every object and view asserted
under version 9 reads the same, and `ont_describe` and `ont_action_list` stay within the MCP limit of
262,144 bytes. On a second store it starts at version 2 with a row of the user without words, installs the
pinned versions up to 9, records two rows of the user with words (one triaged) and a Lead row, installs the
repository's file, and runs `ontology/migrate`: 9 10 twice (2 carried, then 2 already), again after a record
applied by hand without its aside (1 carried, 2 already), three unknown pairs (exit 2, the store unchanged),
and the pair the repository's file names. Then every action of this section is applied and every refusal
above is asserted, each before the action it guards. The rows that need the role of the actor
(`assume_intent`, `confirm_intent_delegated`, `end_delegation`, and the read back with `ont log`) run with the
engine of `engine/`, which knows the role and has the verb `log`. Since version 11 the second store
installs version 10 from Git instead of the repository's file (section "Version 11"), runs the migration
again after a carried row was triaged with the old verb (0 carried, 3 already), and names the pairs it uses
by number.

## Version 11: units, runs, findings
Version 10 remains pinned at
`e8e0286d81a5020aed14d9232156cc8c1de0a5e4:ontology/work.schema.json`,
sha256 `d10e4f5dec9aadcf3dbc9d4be63655196743c09e17adf4e3b3041d3d847af388`.
Version 11 only adds to versions 9 and 10. Every value type, source, object type, link type, action type and
view reads the same in canonical JSON, except: `review_kind` gains `page` and `plan`; `request_route` gains
`unit` and `finding`; `review`, `hold` and `request` gain optional properties; `close_review` and
`close_intent` gain one criterion each; `route_request` and `set_request_aside` also clear the new references
`unit` and `finding`; the one grant gains the three new types (read and derive) and the new actions.

The new types are the agents' side of the life cycle of work:

1. A `unit` is one piece of work that ends alone (for code: one pull request). Its page is its properties.
   It is added `draft` in a lane: `small` (one request of the user, one repository, class `plain`) or
   `objective` (part of an open intent). It becomes `ready`, then `running` under the order the criteria
   hold (reviews of the plan and of the page, dependencies merged, no active hold), is `accepted` on a head a
   review accepted, and ends `merged` (with a repository) or `done` (without one), or `dropped`.
2. A `run` is one stage of one agent: who ran, on what model, how long, how many tokens.
3. A `finding` is something that should change the system: it is opened, seen again, planned into a unit or
   an intent, dismissed or closed.
4. A review of a page (kind `page`), of a plan (kind `plan`) and of a unit's head (kind `packet`) is the
   `review` of version 7; a hold on a unit or an intent is the `hold` of version 2.

All three new types are Ontology-owned and written only by these actions. `unit` and `finding` are keyed by
the native key of a required reference parameter (`unit` of `add_unit`, `finding` of `open_finding`), as
`intent` is; they have no `title` and are shown by that key. `run` is keyed by the action id, with the title
`role`. A time is a stored UTC time of one-second resolution; "later" is strictly later. A scalar cannot be
cleared, so a property said to be "valid only while" a state keeps its last value as history after it.

### `unit`: one piece of work that ends alone
The page, set by `add_unit` and changed only by `amend_unit`:

| Property | Type | Meaning |
| --- | --- | --- |
| `lane` | `small`, `objective` | never changes |
| `class` | `plain`, `contract`, `effect` | `contract` and `effect` need a page review before `ready` and the Lead's approval of the head before the end |
| `intent` | `intent`, optional | required in the lane `objective`; never changes |
| `origin` | `request`, optional | required in the lane `small`; never changes |
| `objective` | string, 2,000 | the state after the merge, as sentences that can be checked |
| `interface` (20,000), `invariants` (3,000), `not_built` (1,500), `notes` (3,000), `verifier_questions` (4,000), `report` (1,000) | string, optional | what the Lead fixes; what must stay true; what is not built; notes for the worker; the verifier's questions; what the worker's report holds |
| `acceptance` | array of `{check, kind}`, optional | `check` nonempty; `kind` `fails_on_base` or `invariant` |
| `write_set`, `read_first`, `specs` | array of string, optional | paths the unit may change; files read first; design sources |
| `repository` (200), `branch` (200) | string, optional | `owner/name`; a unit without one is a document, a measurement or an effect on the host |
| `implementer`, `verifier` | `{runtime, model, effort}`, optional | the tiers |
| `estimate_lines` | integer, optional | |
| `depends_on` | array of `unit`, optional | units that must be `merged` or `done` before this one starts |

The state, set only by the actions below:

| Property | Type | Meaning |
| --- | --- | --- |
| `state` | `draft`, `ready`, `running`, `accepted`, `stopped`, `merged`, `done`, `dropped` | |
| `added_at`, `amended_at` | UTC time | `amended_at` is the time of `add_unit` or of the last `amend_unit`: a review counts only when it STARTED later |
| `ready_at`, `started_at`, `ended_at` | UTC time, optional | `ended_at`: the stop, the merge, the close or the drop |
| `pull_request` | integer, optional | |
| `head`, `approved_head`, `merged_commit` | commit or digest, optional | `head` is a commit, or for a unit without a repository the SHA-256 of its evidence; `approved_head` is valid only while it equals `head` |
| `rounds` | integer | 0 from `add_unit`; the caller of `record_head` passes the new number |
| `writers` | array of string | the sessions that wrote to the unit's branch, empty from `add_unit` on; none of them closes a review of the unit |
| `stop_cause` (100), `stop_detail` (1,000) | string, optional | valid only while `state` is `stopped` |
| `waits_on` | string, 300, optional | the constraint a ready unit waits on, as the dispatch pass last saw it |
| `evidence` | string, 1,500, optional | what shows a unit without a pull request is done |
| `delivered_lines` | integer, optional | |
| `drop_reason` | string, 600, optional | |

The parameter `intent` of `ready_unit`, `start_unit`, `resume_unit`, `reopen_unit`, `merge_unit` and
`close_unit` is the unit's own intent, given again because a criterion reads an intent's status and its
reviews and holds only from a parameter. In the lane `objective` it is required (`intent_parameter_required`)
and must be the unit's (`intent_differs`); in the lane `small` it is left out. "Held" means an `active` hold
names the unit, or names the given intent.

| Action | Parameters | Effect | Refusals |
| --- | --- | --- | --- |
| `add_unit` | `unit`, `lane`, `class`, `objective`; optional every other page property | a `draft` unit, `rounds` 0, `writers` empty, `added_at` and `amended_at` | lane `objective`: `intent_required`; `intent_not_open_for_units` (the intent is not `confirmed` or `assumed`). Lane `small`: `origin_required`; `origin_not_current`; `small_must_be_plain`; `small_needs_one_repository_and_a_write_set` (no or an empty `repository`, no or an empty `write_set`); `request_has_a_live_unit` (another unit of this origin is not `merged`, `done` or `dropped`). Both: `objective_empty`; `depends_on_itself`; a key used before: `revision_conflict` from the engine |
| `amend_unit` | `unit`; optional every page property but `lane`, `intent` and `origin` | given members replace their values; `state` `draft`, `amended_at` | `unit_not_amendable` (not `draft`, `ready` or `stopped`); `objective_empty` (given and empty); `small_must_be_plain` (lane `small` and another class given); `depends_on_itself`; a member `lane`, `intent` or `origin`: `invalid_parameter` from the engine |
| `ready_unit` | `unit`; optional `intent` | `draft` becomes `ready`, `ready_at` | `unit_not_draft`; `write_set_missing` (absent or empty); `acceptance_missing` (absent or empty); `tiers_missing` (no `implementer` or no `verifier`); `dependency_dropped`; `intent_not_open_for_units`; `intent_differs`; `intent_parameter_required`; `page_digest_differs`; `page_not_reviewed` (version 40: class `contract` or `effect` and no `repository`: no review of kind `page` of the unit is `closed` with verdict `accept` whose `head` is the stored `page_digest`); `deferred`. Version 40 removed `plan_not_reviewed` |
| `start_unit` | `unit`; optional `intent` | `ready` becomes `running`, `started_at` | `unit_not_ready`; `intent_differs`; `intent_parameter_required`; `intent_not_open_for_units`; `dependency_not_merged` (a unit of `depends_on` is not `merged` or `done`); `held`; `intent_not_confirmed` (class `contract` or `effect` and the intent is not `confirmed`) |
| `record_head` | `unit`, `head`, `writers`; optional `pull_request`, `rounds`, `delivered_lines` | sets them; `writers` is the whole new list | `unit_not_running` (not `running` or `stopped`) |
| `stop_unit` | `unit`, `cause`; optional `detail` | `running` becomes `stopped`: `stop_cause`, `stop_detail`, `ended_at` | `unit_not_running`; `cause_empty` |
| `resume_unit` | `unit`; optional `intent` | `stopped` becomes `running` on the same page (an amendment goes through `ready_unit` and `start_unit`) | `unit_not_stopped`; `intent_differs`; `intent_parameter_required`; `held`; `intent_not_confirmed` |
| `accept_unit` | `unit`, `head` | `running` becomes `accepted` | `unit_not_running`; `head_differs` (not the unit's `head`); `head_not_reviewed` (no review of kind `packet` of the unit and of that head is `closed` with verdict `accept` and STARTED later than `amended_at`) |
| `approve_unit` | `unit`, `head`, `reason` | `approved_head`; the reason stays in the action log | `unit_not_accepted`; `not_the_lead` (the actor's role is not `lead`); `head_differs`; `reason_empty` |
| `merge_unit` | `unit`, `head`, `merged_commit`; optional `intent` | `accepted` becomes `merged`: `merged_commit`, `ended_at` | `unit_not_accepted`; `head_differs`; `head_not_reviewed`; `intent_differs`; `intent_parameter_required`; `held`; `not_approved` (class `contract` or `effect`, and `approved_head` is absent or not `head`); `no_repository` (it ends by `close_unit`) |
| `close_unit` | `unit`, `evidence`; optional `intent` | a unit without a repository: `accepted` becomes `done`: `evidence`, `ended_at` | `unit_has_a_repository`; `unit_not_accepted`; `evidence_empty`; `head_not_reviewed` (read from the unit's own `head`, so a revoked review stops it); `intent_differs`; `intent_parameter_required`; `held`; `not_approved` |
| `drop_unit` | `unit`, `reason` | any state but `merged`, `done` and `dropped` becomes `dropped`: `drop_reason`, `ended_at` | `unit_ended`; `reason_empty` |
| `note_unit_wait` | `unit`, `waits_on` | `waits_on` | `unit_not_ready` |
| `reopen_unit` | `unit`, `cause`; optional `intent` | `accepted` becomes `running`; the cause stays in the action log | `unit_not_accepted`; `cause_empty`; `intent_differs`; `intent_parameter_required`; `held`; `intent_not_confirmed` |

`reopen_unit` is the way back when `main` moved under an accepted head, the merge on the hosting service
failed, the Lead rejected the diff or the accepting review was revoked. The come-back is `record_head` of the
new head, `carry_review` or a verifier's round, `accept_unit`, and for the classes `contract` and `effect` a new
`approve_unit`. A unit that is `accepted` under an active hold stays so until the hold is lifted or the unit is
dropped: `reopen_unit` is held too.

Held by `ap` and not by this schema, each by the command named:
- every unit of `depends_on` exists (`ap unit add`, `ap unit amend`): a reference to a unit that does not exist
  is no candidate of `linked`, so the engine would let such a unit start;
- `record_head` is given every writer (`ap unit run`);
- the `evidence` given to `close_unit` is the text whose SHA-256 is the unit's `head` (`ap unit run`);
- `merge_unit` and `close_unit` are validated (`ont action validate`) before the merge on the hosting service
  or the effect, so that a hold stops the merge itself and not only its record (`ap unit run`): applied after
  it, a refusal leaves the unit `accepted` until its cause is gone;
- each `fails_on_base` check fails on the base (`ap unit run`);
- the write set and the protected paths against the diff (`ap unit run`);
- the required check on the hosting service (`ap unit run`);
- no overlap of write sets between running units (`ap unit run`);
- the host's limits (`ap unit run`);
- the patch of a unit is unchanged between the two heads of a `carry_review` (`ap unit run`);
- a `lane` `small` unit keeps a nonempty `repository` after an amendment (`ap unit amend`; the store holds the
  write set again at `ready_unit`).

### Reviews of units, pages and plans
`review` gains the optional properties `unit` (`unit`), `intent` (`intent`), `round` (integer) and
`carried_from` (`review`). Its property `task` stays required and is given by the caller: which task a command
gives is that command's rule, not this schema's. `head` stays required too: for the kind `page` it is the
SHA-256 of the rendered page, for the kind `plan` the SHA-256 of the plan as the command renders it. Delivery
(`accepted` in `crates/ap/src/deliver.rs`) reads a review by `kind`, `head` and `status`, then `verdict`,
`repository`, `report`, `report_sha256` and `closed_at`: a review made by the new actions has each of them.

| Action | Parameters | Effect | Refusals |
| --- | --- | --- | --- |
| `close_review` (changed) | as before | as before | as before, and `review_names_a_unit` (the review has a `unit`: close it with `close_unit_review`) |
| `start_unit_review` | the parameters of `start_review`; optional `unit`, `intent`, `round` | as `start_review`, with the three members | `unknown_task`; `duplicate_running_review`; `subject_required` (kind `page` without `unit`, kind `plan` without `intent`); `unknown_unit`; `unknown_intent` |
| `close_unit_review` | the parameters of `close_review`; optional `unit` | as `close_review` | `review_not_running`; `report_required`; `unit_differs` (the review names a unit and the parameter is absent or another); `session_required` (a review of a unit names the closing session); `writer_cannot_review` (the session is one of the unit's `writers`) |
| `carry_review` | `review`, `unit`, `head` | a `closed` review of kind `packet` of the new `head`, verdict `accept`, `started_at` and `closed_at` now, `carried_from` the given one, and its `task`, `model`, `effort`, `prompt`, `prompt_sha256`, `repository`, `unit`, `report`, `report_sha256` | `review_not_accepting` (not `closed`, verdict `accept`, kind `packet`); `review_incomplete` (no `repository`, `unit`, `report` or `report_sha256`); `review_older_than_amendment` (it did not start later than the unit's `amended_at`); `unit_differs`; `head_unchanged` |

A review closed before this version, and one made by `start_review` and `close_review` after it, is read as
before. The other members of a carried review (`pull_request`, `base`, `runs`, `account`, `session`) are read
through `carried_from`: a rule cannot copy a member its source lacks.

### `run`: one stage of one agent
| Property | Type | Meaning |
| --- | --- | --- |
| `unit`, `intent` | `unit`, `intent`; optional | what the run worked on |
| `role` (40), `runtime` (40), `model` (80) | string | |
| `effort` (20), `account` (200), `session` (200) | string, optional | |
| `status` | `running`, `closed` | |
| `state` (40), `served_by` (80) | string, optional | the end state the run record names; the model that served, when it differs |
| `started_at`, `ended_at` | UTC time; `ended_at` optional | |
| `input_tokens`, `cache_read_tokens`, `cache_write_tokens`, `output_tokens` | integer, optional | the four counts of a run record, kept apart because the price table prices them apart |
| `limit` | string, 300, optional | the limit reading as the run record holds it |
| `record`, `stream` | file path, optional | the run record; the raw stream |
| `running_in` | `unit`, optional | set while `running`, cleared at the close, as `review.running_in` is |

| Action | Parameters | Effect | Refusals |
| --- | --- | --- | --- |
| `start_run` | `role`, `runtime`, `model`; optional `unit`, `intent`, `effort`, `account`, `session`, `record`, `stream` | a `running` run, `started_at`, `running_in` the unit | `unknown_unit`; `unknown_intent` |
| `close_run` | `run`, `state`; optional `session`, `served_by`, the four token counts, `limit`, `record`, `stream` | `closed`, `ended_at`; `running_in` cleared | `run_not_running` |

### `finding`: something that should change the system
| Property | Type | Meaning |
| --- | --- | --- |
| `kind` | `incident`, `lesson`, `drift`, `security`, `note` | |
| `detector` (60), `summary` (600) | string | what found it; what it is |
| `evidence` | string, 2,000, optional | the last evidence |
| `severity` | `info`, `act`, `urgent` | |
| `state` | `open`, `planned`, `dismissed`, `closed` | |
| `first_seen_at`, `last_seen_at` | UTC time | |
| `unit`, `intent` | `unit`, `intent`; optional | what it was planned into |
| `reason` (600), `ended_at` | optional | of a dismissal or a close |

| Action | Parameters | Effect | Refusals |
| --- | --- | --- | --- |
| `open_finding` | `finding`, `kind`, `detector`, `summary`, `severity`; optional `evidence` | an `open` finding, both times now | a key used before: `revision_conflict` from the engine, after which the caller applies `see_finding_again` or `reopen_finding` (the command forms the key from the detector and a signature) |
| `see_finding_again` | `finding`; optional `evidence`, `severity` | `last_seen_at` | `finding_not_live` (not `open` or `planned`) |
| `reopen_finding` | `finding`, `evidence` | `dismissed` or `closed` becomes `open` | `finding_live` |
| `plan_finding_as_unit` | `finding`, `unit` | `planned`, `unit`; `intent` cleared | `finding_not_open`; `unknown_unit` |
| `plan_finding_as_intent` | `finding`, `intent` | `planned`, `intent`; `unit` cleared | `finding_not_open`; `unknown_intent` |
| `dismiss_finding`, `close_finding` | `finding`, `reason` | `dismissed` or `closed`, `reason`, `ended_at` | `finding_not_live`; `reason_empty` |

### Holds on a unit or an intent, and version 10's actions
`hold` gains the optional properties `unit` (`unit`), `intent` (`intent`) and `scope` (string, 200).
`set_hold` and `lift_hold` do not change. `set_hold_on` takes the parameters of `set_hold` (its `task` is given
by the caller) and optionally `unit`, `intent`, `scope`; it is refused as `set_hold` is (`unknown_task`,
`duplicate_active_hold`), and `unknown_unit`, `unknown_intent`.

`request` gains the optional references `unit` and `finding`; `route_request` and `set_request_aside` also
clear them.

| Action | Parameters | Effect | Refusals |
| --- | --- | --- | --- |
| `close_intent` (changed) | as before | as before | as before, and `unit_not_ended` (a unit of the intent is not `merged`, `done` or `dropped`) |
| `route_request_to_unit` | `request`, `unit` | `route` `unit`, `unit`, `routed_at`; `intent` and `finding` cleared | `request_not_current`; `request_confirms_an_intent`; `unknown_unit` |
| `route_request_to_finding` | `request`, `finding` | `route` `finding`, `finding`, `routed_at`; `intent` and `unit` cleared | `request_not_current`; `request_confirms_an_intent`; `unknown_finding` |

### Links, grants and views
Links, each named forward and reverse: `unit_intent` / `intent_units`, `unit_origin` / `request_units`,
`unit_depends_on` / `unit_dependents` (`many_to_many`: it is backed by an array), `review_unit` /
`unit_reviews`, `review_intent` / `intent_reviews`, `review_carried_from` / `review_carries`, `run_unit` /
`unit_runs`, `run_intent` / `intent_runs`, `run_running_in` / `unit_running_runs`, `finding_unit` /
`unit_findings`, `finding_intent` / `intent_findings`, `hold_unit` / `unit_holds`, `hold_intent` /
`intent_holds`, `request_unit` / `unit_requests`, `request_finding` / `finding_requests`.

Views: `units_of_intent` (argument `intent`, the intent's key), `units_live` (`ready`, `running`, `accepted` or
`stopped`), `runs_running`, `findings_open` (`open` or `planned`, newest `last_seen_at` first), `holds_on_work`
(active holds that name a unit or an intent), `reviews_of_unit` and `runs_of_unit` (argument `unit`, the unit's
key). A search of reviews by `unit` is not qualified on this engine (a filter on an optional property), so
the commands read a unit's reviews and runs through these two views.

### Size
Every new type, property, parameter and action carries a description, every criterion a message.
The engine bounds each description of a property or a parameter to 300 bytes; the MCP answers are bounded to
262,144 bytes, and the rehearsal asserts both `ont_describe` and `ont_action_list` stay at or under it on both
stores. Measured on this file at the engine of `ontology/ENGINE-PIN`: `ont_describe` 214,024 bytes (48,120
left), `ont_action_list` 140,647 bytes. These sizes were measured on the repository's file, with the paths of the host. The
rehearsal installs the redirected copy, whose `ont_describe` text is longer by the difference between the
length of its temporary root and that of the host's work directory, once for each of the 132 redirected strings
(with the default `/tmp`: 214,420 bytes on the second store, 396 more). The bytes that the rows `v9-mcp-sizes` and
`v10-mcp-sizes` and the line `v11_mcp_bytes=` print are those of the copy, and the bound of 262,144 bytes is
asserted on it. The texts that versions 10 and 11 add (the descriptions and messages
of their new types, properties, parameters, actions and criteria) are 564 texts of 38,285 bytes, a mean of 68
bytes; the bound this version keeps is a mean of at most 160. A later version that adds as much again does not
fit: it shortens texts or splits the domain.

### The migration and the rehearsal
`ontology/migrate` knows version 11; its step is empty. The step of version 10 also counts a row as already
done when its record answered `already_applied` and its aside was refused `request_id_reused`: the row was
triaged with the old verb after its carry, so the reason of a second aside differs under the same request id.

The second store of the rehearsal installs version 10 from Git by its commit and digest (above) and runs
the walk of version 10 on it; then it installs version 11 (since version 12 from Git by its commit and
digest, section "Version 12"): every object read under version 10 reads the same, `ontology/migrate` runs
10 11 (exit 0, the store unchanged) and 9 11 (the carry of version 10: every row already done), and
`confirm_intent`, `close_intent` and `route_request` act on objects made under version 10. Then the walk of version 11 applies every action of this section and asserts
the refusals above, each before the action it guards, and shows that a review made by the new actions (and
one made by `carry_review`) is found by the search delivery uses. `approve_unit` runs with the role `lead`;
with an engine without the verb `log` in `ont --help` (which does not know the role), `approve_unit` and every
later step on that unit are skipped, with one line on standard error that names them.

## Version 12: the page digest
Version 11 remains pinned at
`eb4963d5fa0ff697a9f6743df38a03bbd20b233d:ontology/work.schema.json`,
sha256 `62062852a76a173dc7a51625b1ccfdd806432d086a7350b9b3d2a12b6aeb1d34`.
Version 12 changes one action. Every value type, source, object type, link type, view and every other action
reads the same in canonical JSON as at version 11; `head_not_reviewed` of `accept_unit`, `merge_unit` and
`close_unit`, and `review_older_than_amendment` of `carry_review` (reviews of kind `packet`), are unchanged.

`ready_unit` takes one new optional parameter `page_digest` (value type `sha256_hex`: 64 lowercase hexadecimal
characters, another string is `invalid_parameter`). Its criterion `page_not_reviewed` holds for a unit of class
`contract` or `effect` only when a review of kind `page` linked by `unit_reviews` is `closed` with verdict
`accept` and its `head` equals `$page_digest`, whenever that review started: the clause that compared the
review's `started_at` with the unit's `amended_at` is removed from this criterion only. The `where` checks
`{"present": "$page_digest"}` before the comparison, so such a unit without `page_digest` is refused
`page_not_reviewed` (without the guard the engine answers `criterion_not_evaluable` for a unit that has an
accepted review and no `page_digest`). A unit of class `plain` needs no `page_digest`.

The digest is the one `ap unit page <key> --digest` prints (`specs/ap/unit.md` R34): the SHA-256 of the page
part as built for the reviewer without its line `Depends on: ...`. Neither the dependencies, the tiers
(`implementer`, `verifier`) nor `estimate_lines` enter it, so an amendment of only these after an accept keeps
the accept; an amendment of any other page property makes another digest and needs a new look. `ap unit ready`
gives `page_digest` for every unit, in any state and of any class, so that a unit that is not a draft is
refused `unit_not_draft` first (`page_not_reviewed` beside it when the digest has no accepted review).

### What the store does not check
- That `page_digest` is the digest of the unit as stored: the engine does not render a page. `ap` computes it
  from the same read it applies `expected` with; a caller that applies `ready_unit` by hand with another
  digest is answered by what reviews exist of that digest.
- A page review accepted before delivery for a unit with dependencies has the old digest (computed with the
  `Depends on:` line) and no longer counts: such a page is looked at again after delivery. A page review of a
  unit without dependencies keeps its digest.

### The migration and the rehearsal
`ontology/migrate` knows version 12; its step is empty (no data migration). `ap deliver` installs this file by
its existing schema step, and runs that step before it installs `ap`: between the two installs the old `ap`
sends `ready_unit` without `page_digest`, and a `contract` or `effect` unit is refused `page_not_reviewed` (it
fails safe). An `ap` rolled back below this change cannot make such a unit ready while the store is at version
12; a plain unit is not affected.

The second store of the rehearsal installs version 11 from Git by its commit and digest (above) instead of the
repository's file, and runs the walk of version 11 on it. Then it adds, still under version 11, a unit of class
`contract` with a dependency and a page review accepted after its last amendment, and installs the repository's
file over the objects made under version 11: every object read under version 11 (tasks, decisions, requests,
intents, criteria, units, reviews, runs, findings, holds) and ten views read the same; the schema differs from
version 11 only in `ready_unit` and the version; `ont_describe` and `ont_action_list` stay within 262,144 bytes
(the line `v12_mcp_bytes=`); `ontology/migrate` runs 11 12 (exit 0, the store unchanged), 9 12 (every row
already done) and 12 13 (exit 2), and the pairs refused on the version 10 part are (9, 13), (10, 10) and
(10, 9). The walk of version 12, each refusal before the action it guards: `ready_unit` without `page_digest`
on that unit, which has an accepted page review, refused `page_not_reviewed`; with a `page_digest` no accepted
review of the unit has, refused `page_not_reviewed`; with a digest in capitals, `invalid_parameter`; then
`amend_unit` changing only `depends_on`, `estimate_lines` and `implementer` (later than the review's start),
and `ready_unit` with the same `page_digest`, applied; again, `unit_not_draft`, and with another digest
`unit_not_draft` and `page_not_reviewed`; `start_unit` of it. On a unit of class `effect` made under version
12, a running page review and one closed `repair` of the digest given do not count, an accepting one does; a
plain unit becomes ready without `page_digest`.

Version 12 stays pinned as stated at the head of section "Version 13"; the migration and the rehearsal as they stand now are described in section "Version 13", "The migration and the rehearsal".

## Version 13: principles
Version 12 remains pinned at
`60b52b1ccc99f50ac04fba7f3c472d5dc16261f9:ontology/work.schema.json`,
sha256 `2310273cccfceae52d352ba112340ef695b5f959a48b89b6b2453173c7cf4ee1`.
Version 13 only adds to version 12. Every value type, source, object type, link type, action type and view reads
the same in canonical JSON, except that `intent` gains one optional property, `principles`; the one grant gains
the type `principle` (in `read` and in `derive`, as the other types of the domain) and the four new actions.

A `principle` is a want of the user that outlives one intent: a pillar, or a want under a pillar. It is
Ontology-owned and written only by the actions below. It is keyed by the native key of the required reference
parameter `principle` of `record_principle` (lower-case letters, digits and `-`, at most 60 bytes), as `intent` is
keyed by the `intent` of `draft_intent`; it has no `title` and is shown by that key. A used key is refused by the
engine (`revision_conflict`).

| Property | Type | Meaning |
| --- | --- | --- |
| `order_key` | string, 1 to 40 bytes | the place in the hierarchy: two-digit segments joined by `.`, such as `01` for a pillar and `01.02` for a want under it |
| `statement` | string, 1,000 | the want |
| `parent` | `principle`, optional | the pillar or want it is under; none for a pillar |
| `requests` | array of `request` | the requests that state it, at least one |
| `status` | `current`, `retired` (value type `principle_status`) | |
| `recorded_at`, `amended_at` | UTC time | `amended_at` is the time of `record_principle` or of the last `amend_principle` |
| `retired_at`, `retired_reason` (600) | UTC time, string, optional | set by `retire_principle` |

`intent.principles` (array of `principle`, optional) names the principles an intent obeys.

### Links
| Link | From | To | Cardinality | Reverse |
| --- | --- | --- | --- | --- |
| `principle_parent` | `principle.parent` | `principle` | `many_to_one` | `principle_children` |
| `principle_requests` | `principle.requests` | `request` | `many_to_many` | `request_principles` |
| `intent_principles` | `intent.principles` | `principle` | `many_to_many` | `principle_intents` |

`ont around` walks them: from a principle by `principle_requests` to the requests that state it, from an intent by
`intent_principles` to the principles set on it.

### Actions
| Action | Parameters | Effect | Refusals |
| --- | --- | --- | --- |
| `record_principle` | `principle`, `order_key`, `statement`, `requests`; optional `parent` | a `current` principle, `recorded_at` and `amended_at` the time of the action | `statement_empty`; `order_key_empty`; `parent_not_current` (a `parent` given that is absent or retired); `requests_empty`; a key used before: `revision_conflict` from the engine |
| `amend_principle` | `principle`; optional `order_key`, `statement`, `requests`, `parent` | the members given replace their values; `amended_at` | `principle_not_current` (absent or retired); `statement_empty` and `requests_empty` (given and empty); `parent_not_current` |
| `retire_principle` | `principle`, `reason` (600) | `status` `retired`, `retired_at`, `retired_reason` | `principle_not_current` |
| `set_intent_principles` | `intent`, `principles` | the intent's `principles`, given whole; replaces the list | `intent_not_open` (absent, or `met` or `retired`) |

`requests_empty` is a criterion `{"ne": ["$requests", []]}`, which the engine at the pin evaluates on an array
parameter, so it has its rehearsal rows. `order_key_empty` of `amend_principle` is not a criterion: an `order_key`
given and empty is not refused (see below).

### The view
`principles` (no arguments) lists the principles with `status` `current`, in `order_key` ascending order, at most
1,000 rows, with the columns `Order` (`order_key`), `Key`, `Parent`, `Statement` and `Requests`. A pillar has no
parent, so its `Parent` cell is the engine's text for an absent reference, `(missing)`. The engine renders flat
tables: there is no tree and no recursion, and `order_key` gives the order, so a Lead reads the hierarchy off the
keys.

### The grant
The grant of the domain reads `principle` and derives it as the other types are, and lists the four actions.

### What the store does not check
- That `order_key` has the form of two-digit segments joined by `.`: the engine orders it as a string and does not
  check the form: `10` sorts before `9`, so a caller writes two digits. `amend_principle` has no criterion on an
  `order_key` given as the empty string (it refuses an empty `statement` and an empty `requests` given;
  `record_principle` refuses an empty `order_key`).
- That a principle's `order_key` begins with its parent's, and that the parents do not form a cycle: an amendment
  can name a principle under itself or under one of its descendants.
- That a parent stays current: retiring a principle leaves its children current, under a retired parent.
- That a request listed in `requests` is current, or that its words say what the statement says: only that the
  listed objects are references.
- A `parent` cannot be cleared by an amendment (an ordinary scalar or a reference has no clear by value).
- That a principle named by `set_intent_principles` exists, is current, or is listed once: it stores a principle
  that does not exist, a retired principle and an empty list, as given (its only refusal is `intent_not_open`).
- That an intent drops a principle when it is retired: the intent keeps it in `principles`, `ont around` still
  reaches it by `intent_principles`, and the view `principles` no longer shows its row.

### The migration and the rehearsal
`ontology/migrate` knows version 13; its step is empty (no data migration), so a store at version 12 carries on
with `ontology/migrate` 12 13 changing nothing. The line `HIGHEST = 13` names it; `13 14` and `9 14` are pairs it
does not know (exit 2). `12 13`, which `ontology/migrate` refused (exit 2) while its highest version was 12, is
now a known pair; the pairs refused on the version 10 part of the rehearsal are (9, 14), (10, 10) and (10, 9)
(they were (9, 13), (10, 10) and (10, 9) at version 12).

The second store of the rehearsal installs version 12 from Git by its commit and digest (above) instead of the
repository's file, and runs the walk of version 12 on it. Then it installs the repository's file over the objects
made under version 12: every object read under version 12 (tasks, decisions, requests, intents, criteria, units,
reviews, runs, findings, holds) and ten views read the same; the schema differs from version 12 only by the new
type, links, actions, view, value type and grant, and the property `intent.principles`; `ont_describe` and
`ont_action_list` stay within 262,144 bytes (the line `v13_mcp_bytes=`); `ontology/migrate` runs 12 13 and 11 13
(exit 0, the store unchanged), 9 13 (every row already done) and 13 14 (exit 2). The walk of version 13, each
refusal before the action it guards: two requests are recorded; `record_principle` is refused `statement_empty`,
`order_key_empty`, `requests_empty` and `parent_not_current` (an absent parent, and the principle's own key), a
pillar and a want under it are recorded, and a used key is refused `revision_conflict`; the view `principles`
renders the two rows in `order_key` order with the pillar's key in the child's `Parent` cell and `(missing)` in
the pillar's; `ont around` from the child by `principle_requests` reaches its request, from the request by
`request_principles`, from the child by `principle_parent` and from the pillar by `principle_children` reach their
ends; `set_intent_principles` is refused `intent_not_open` for an absent intent and a met one, and applied on an
open one, from which `ont around` by `intent_principles` reaches the principles set on it, and from a principle by
`principle_intents` reaches the intent; `amend_principle` is refused `principle_not_current`, `statement_empty`,
`requests_empty` and `parent_not_current`, and applied with all members and with one; `retire_principle` is
applied, then refused `principle_not_current` as an amendment and a second retirement are, and a retired
principle as a `parent` is refused `parent_not_current`; the view then holds the pillar only. The last line of
standard output of the rehearsal's walk of version 13 is `v13 principles: ok`.

Version 13 stays pinned as stated at the head of section "Version 14: routes"; the migration and the rehearsal as they stand now are described in section "Version 14: routes", "The migration and the rehearsal".

## Version 14: routes
Version 13 remains pinned at
`4338bf4b9369c55dd0180f91ca39f430fac178d6:ontology/work.schema.json`,
sha256 `fdbb0f838035b28c41b81cc08ddacd6ea2e69480156dbe58fafa9409792b825c`.
Version 14 only adds to version 13. Every value type, link type, action type, view and source of version 13 reads
the same in canonical JSON; two object types and their two sources, the function `route` and the two types in the
grant's `read` are added.

The routes answer where a fact lives, so a reader asks once instead of reading files. `ap route index`
(`specs/ap/route.md`) writes the records, on the timer `ap-route.timer` every ten minutes (`deploy/README.md`,
"Routes"); `ont fn route` answers from the current objects.

### `section`: one heading of a Markdown file
One object per heading of each `*.md` file at `origin/main` of agent-platform (the engine's `engine/` included) and
agent-vps-operations, and of the installed shared instructions under `/root/.agents`, with the text above a file's
first heading (or a whole file without a heading) as one more. The Academy's repositories are not indexed. Keyed by
the hex SHA-256 of the repository (or `instructions`), the path, the heading path and the ordinal among equal heading
paths of the file, so a key stays when lines move; titled by `heading`.

| Property | Type | Meaning |
| --- | --- | --- |
| `repository` | string, optional | `owner/name`; none for the instructions |
| `path` | string | the path in the repository, or the absolute path of an installed instruction file |
| `heading` | string | the heading path, parent headings joined by ` > `; the file's name for the text above the first heading |
| `first_line`, `last_line` | integer | the heading line, and the line before the next heading of the same or a higher level |
| `commit` | string, optional | the last commit at `origin/main` that changed the file; none for the instructions |
| `digest` | string | SHA-256 of the file's bytes when it was indexed |
| `text` | string, 4,000 | the words of the section's lines, each run of white space one space |

### `component`: one component of a repository's map
One object per component of each repository's `map.json` at `origin/main`, keyed by the hex SHA-256 of the
repository, `map.json` and the name; titled by `name`. Properties `repository`, `name`, `purpose`, `paths`, `entry`,
`spec`, `tests` (each an array of strings) and `commit`, the last commit that changed `map.json`.

### Sources, the grant and the function
The sources `sections` and `components` are of kind `records` (`specs/ont/index.md` R14 to R29 of the engine):
every line of `/var/lib/agent-platform/route/*.sections.jsonl` and `*.components.jsonl` is one record, its time the
member `observed_at` (the producer's run time), its type the member `type`; `complete_listing` is set, so a section
whose file or heading is gone is retracted, and `fresh_for_s` is 3600. Each source is owned by its one type. The
grant of the domain reads `section` and `component`; they are source-owned, so it derives neither.

The function `route` (`specs/ont/fn.md` R1 of the engine) has the parameters `words` (string, required) and `limit`
(integer, optional), the program `/usr/local/bin/ap`, `timeout_ms` 2000 and `answer_bytes` 65536. Its answer is
`specs/ap/route.md` R15 to R21.

### What the store does not check
- That a record's lines and text are those of the file at the commit it names: the engine reads the records as the
  producer wrote them. A repository whose fetch fails keeps its earlier records, which turn stale after an hour.
- That `limit` is from 1 to 20: the parameter is an integer; the program refuses another value (`function_failed`
  to the caller).
- That `repository` and `commit` are absent exactly for the instructions, and that a component's arrays hold paths.
- That the program at `/usr/local/bin/ap` answers the function: an `ap` older than this change refuses an empty
  argument list, and the call is `function_failed`.

### The migration and the rehearsal
`ontology/migrate` knows version 14; its step is empty (no data migration), so a store at version 13 carries on with
`ontology/migrate` 13 14 changing nothing. The line `HIGHEST = 14` names it; `14 15` and `9 15` are pairs it does not
know (exit 2). The pairs refused on the version 10 part of the rehearsal are (9, 15), (10, 10) and (10, 9). The
engine at `ontology/ENGINE-PIN` must know functions and the kind `records` before this schema is installed: an older
engine refuses it.

The second store of the rehearsal installs version 13 from Git by its commit and digest (above) instead of the
repository's file, and runs the walk of version 13 on it. Then it installs the repository's file over the objects
made under version 13, with the globs of the two sources rewritten to a directory of the rehearsal's own root:
every object read under version 13 (tasks, decisions, requests, intents, criteria, units, reviews, runs, findings,
holds, principles) and ten views read the same; the schema differs from version 13 only by the two types, the two
sources, the function and the grant's `read`; `ont describe` lists the function `route` with its two parameters and
without its program; `ont_describe` and `ont_action_list` stay within 262,144 bytes (the line `v14_mcp_bytes=`);
`ontology/migrate` runs 13 14, 12 14 (exit 0, the store unchanged), 9 14 (every row already done) and 14 15 (exit 2).
The walk of version 14: an index of the two sources while their directory is absent fails both with
`glob_root_missing`; two sections (one of a repository, one of the instructions without `repository` and `commit`)
and a component are written and indexed (`initial`), read back by `ont search` with every property, indexed again
unchanged, and a changed text is an `update`; a line of the other type fails the source `record_type_mismatch`, a
text over 4,000 bytes `value_constraint_violation`, and neither changes a head; a file removed retracts its section,
and an empty directory retracts every section and component. The last line of standard output of the rehearsal is
`v14 routes: ok`.

Version 14 stays pinned as stated at the head of section "Version 15: the horizon"; the migration and the rehearsal as they stand now are described in section "Version 15: the horizon", "The migration and the rehearsal".

## Version 15: the horizon
Version 14 remains pinned at
`d0d469fc8b9cfa390c82b27acffbedd26388d342:ontology/work.schema.json`,
sha256 `b0af778a40e7bdb87219ea91c41720e5866ddcd0d7f5910f106d2698edae36b7`.
Version 15 only adds to version 14: the function `horizon`. Every other member of the schema reads the same in
canonical JSON.

The horizon answers which draft units of an intent may have their pages written now, so that the dispatch pass starts
their writers (`specs/ap/work.md` R23 to R25, `specs/ap/unit-write.md`) and a Lead asks once instead of reading each
unit's dependencies.

### The function
The function `horizon` (`specs/ont/fn.md` R1 of the engine) has the parameter `intent` (string, required: the
intent's key), the program `/usr/local/bin/ap`, `timeout_ms` 30000 and `answer_bytes` 65536. Its answer is
`specs/ap/work.md` R23: `{"intent", "units": [{"unit", "class", "page"}]}`, the draft units of the intent whose every
dependency is `merged` or `done`, `ready`, `running`, `accepted` or `stopped`, or a draft with a review of kind `page`
closed `accept` at its page digest.

### What the store does not check
- That the program at `/usr/local/bin/ap` answers the function: an `ap` older than this change refuses an empty
  argument list, and the call is `function_failed`.
- That the answer is current when it is read: it is computed from the objects at the call.

### The migration and the rehearsal
`ontology/migrate` knows version 15; its step is empty (no data migration), so a store at version 14 carries on with
`ontology/migrate` 14 15 changing nothing. The line `HIGHEST = 15` names it; `15 16` and `9 16` are pairs it does not
know (exit 2). The pairs refused on the version 10 part of the rehearsal are (9, 16), (10, 10) and (10, 9).

The second store of the rehearsal installs version 14 from Git by its commit and digest (above) instead of the
repository's file, with the globs of the two sources rewritten to a directory of the rehearsal's own root, and runs
the walk of version 14 on it. Then it installs the repository's file over the objects made under version 14, the
globs rewritten the same way: every object read under version 14 (tasks, decisions, requests, intents, criteria,
units, reviews, runs, findings, holds, principles, sections, components) and the ten views of version 14 read the
same; the schema differs from version 14 only by `version` and the function; `ont describe` lists the function
`horizon` with its one parameter and without its program, beside `route`; `ontology/migrate` runs 14 15 (exit 0, the
store unchanged) and 15 16 (exit 2). The last line of standard output of the rehearsal is `v15 horizon: ok`.

Version 15 stays pinned as stated at the head of section "Version 16: clauses, the wave and the stored page digest"; the migration and the rehearsal as they stand now are described in section "Version 16: clauses, the wave and the stored page digest", "The migration and the rehearsal".

## Version 16: clauses, the wave and the stored page digest
Version 15 remains pinned at
`8663375dde9d0557fbde136730766ef1f1d02210:ontology/work.schema.json`,
sha256 `4fc42799c7cbd47c9e53bd2c3b1e6e2389d915e8aa79f2b501034f3793a1574a`.
Version 16 changes what points 1 to 6 below name; every other value type, link type, view, source, object type and
action of version 15 reads the same in canonical JSON.

A clause is one numbered sentence of a specification, so that an implementer and a page reviewer ask what binds a
change once, with the tests that cite it and the units that name it. `ap clause index` (`specs/ap/clause.md`) writes
the records on the timer `ap-clause.timer`; `ont fn clause` answers. A unit stores the digest of its page as `ap`
computed it, so that `ready_unit` compares a page review's `head` with what the store holds and not with a caller's
parameter.

1. The object type `clause`, owned by the new source `clauses`, without a `title`, keyed by `<owner>/<name>:<path>#R<n>`
   (`park-kyungchan/lifecycle-platform:specs/ap/unit.md#R11`). Its properties, each from the record's member of its name and
   each required: `repository`, `path`, `rule` (`R<n>`) and `commit` (strings), `line` and `tests_total` (integers),
   `digest` (`sha256_hex`), `text` (string, at most 4,000 bytes) and `tests` (array of strings, each `<path>:<line>`).
   The source `clauses` is of kind `records`: every line of `/var/lib/agent-platform/clause/*.clauses.jsonl`, its time
   the member `observed_at`, its type the member `type`, `complete_listing` set, `fresh_for_s` 3600. The grant's `read`
   gains `clause`; it is source-owned, so the grant does not derive it.
2. The function `clause`: the parameter `key` (string, required), the program `/usr/local/bin/ap`, `timeout_ms` 10000
   and `answer_bytes` 65536. Its answer is `specs/ap/clause.md` R7 to R9.
3. `unit` gains three optional properties: `clauses` (an array of references to `clause`), `wave` (integer) and
   `page_digest` (`sha256_hex`), and the link type `unit_clauses` (`unit` by `clauses` to `clause`, many to many, its
   reverse `clause_units`). The property `unit.write_set` and the parameter `write_set` of `add_unit` and `amend_unit`
   are arrays of the value type `write_pattern` (an entry such as `a/*` is `invalid_parameter`).
4. `add_unit` gains the optional parameters `clauses`, `wave` and `page_digest`; `amend_unit` gains `clauses` and `wave`
   (optional) and `page_digest` (required: an amendment without it is the engine's `invalid_parameter`). Each rule sets
   the three properties from them; a parameter not given leaves its property as it is.
5. `ready_unit`. `page_not_reviewed` holds for a unit of class `contract` or `effect` only when `$unit.page_digest` is
   present (a `present` guard before the comparison) and a review of kind `page` linked by `unit_reviews` is `closed`
   with verdict `accept` and has `$unit.page_digest` as its `head`. The parameter `page_digest` stays optional; the new
   criterion `page_digest_differs`, directly before `page_not_reviewed`, refuses when the parameter and
   `$unit.page_digest` are both present and not equal. The `where` of `plan_not_reviewed` gains
   `{"gt": ["started_at", "$unit.added_at"]}`: a plan review counts for a unit only when it started after the unit was
   added.
6. The sources `task_states`, `packets` and `reports`: each `exclude` gains `/home/palantirkc/work/edu-*`,
   `/home/palantirkc/work/*/edu-*` and `/home/palantirkc/work/*/*/edu-*` (section "Directories the sources must never
   read").

The engine's codes the walk below reads: `amend_unit` without `page_digest` is `invalid_parameter` (field
`/parameters/page_digest`); `add_unit` with the `write_set` entry `a/*` is `invalid_parameter` (field
`/parameters/write_set`); an action whose rule writes a stored unit whose `write_set` holds such an entry
(`ready_unit`, `drop_unit` and `stop_unit` among them) is `invalid_parameter` (field `/parameters`, property
`write_set`); `amend_unit` of a `running` unit is `unit_not_amendable`.

### What the store does not check
- That a `page_digest` given to `add_unit` or `amend_unit` is the digest of the page: the engine renders no page; `ap`
  computes it (`specs/ap/unit.md` R42).
- That a unit of class `contract` or `effect` has a stored digest: one without (added by another caller than `ap`, or
  stored before version 16) is not made ready until an amendment stores one. After delivery a `draft` unit of those
  classes with an accepted page review needs one `ap unit amend` (of `estimate_lines` to its own value, for one).
- That a stored `write_set` is of the form: a unit stored before version 16 whose `write_set` holds a text that is no
  `write_pattern` reads as before and is changed by no action. A `draft`, `ready` or `stopped` one is changed again once
  `amend_unit` gives it a `write_set` of the form; a `running` or `accepted` one never (`unit_not_amendable`), so before
  delivery the Lead reads that no `running` or `accepted` unit holds such an entry.
- That `wave` is from 1 to 99: it is any integer (`ap` bounds it, `specs/ap/unit.md` R41).
- That a clause a unit names exists: a reference to a key without a current clause is stored, and `ont around` from a
  clause reaches only the units that name it.
- That a record's lines, text and tests are those of the file at the commit it names: the engine reads the records as
  `ap clause index` wrote them. A repository whose fetch fails keeps its earlier records, which turn stale after an
  hour.

### The migration and the rehearsal
`ontology/migrate` knows version 16; its step is empty (no data migration): it gives no stored unit a digest, a wave or
clauses and rewrites no stored `write_set`. The line `HIGHEST = 16` names it; `16 17` and `9 17` are pairs it does not
know (exit 2). The pairs refused on the version 10 part of the rehearsal are (9, 17), (10, 10) and (10, 9). Between the
installs of the schema and of `ap`, an `ap` of the version before is refused by `amend_unit` (no `page_digest`) and adds
units without a stored digest, which `ready_unit` then refuses `page_not_reviewed` when they are of class `contract` or
`effect`: both fail safe.

The second store of the rehearsal installs version 15 from Git by its commit and digest (above) instead of the
repository's file, with the globs of `sections` and `components` rewritten to a directory of the rehearsal's own root,
and runs the walk of version 15 on it. Still under version 15 it adds two units of class `contract`, each with an
accepted page review, and a `draft` and a `running` unit whose `write_set` is `["a/*"]`. Then it installs the
repository's file over the objects made under version 15, the glob of `clauses` rewritten to that root too: every
object read under version 15 and the ten views read the same; the schema differs from version 15 only by points 1 to 6
(each is taken off a copy and the rest compared); `ont describe` lists the function `clause` with its one parameter,
beside `horizon` and `route`; `ont_describe` and `ont_action_list` stay within 262,144 bytes (the line
`v16_mcp_bytes=`); `ontology/migrate` runs 15 16 (exit 0, the store unchanged) and 16 17 (exit 2). The walk of version
16, each refusal before the action it guards:

- (a) on the first `contract` unit, after a plan review of its intent that started after the unit was added:
  `ready_unit` with the reviewed digest, `page_not_reviewed` (no stored digest); `amend_unit` of `estimate_lines`
  without `page_digest`, `invalid_parameter`; with it, applied; `ready_unit` with another digest,
  `page_digest_differs`; with the stored one, applied.
- (b) on the second: `amend_unit` of the objective with a new digest, then `ready_unit` with the old digest
  (`page_digest_differs` and `page_not_reviewed`) and with the new one (`page_not_reviewed`).
- (c) a `plain` unit added without `page_digest` becomes ready.
- (d) on an intent of its own: a unit added after the intent's only accepted plan review, `plan_not_reviewed`, and
  ready once a later plan review is closed `accept`; a unit added before the first review is ready without a new one.
- (e) `add_unit` with the `write_set` entry `a/*`, `invalid_parameter`; with `a/**` and `a/b.rs`, applied; the `draft`
  and the `running` unit of version 15 read the same; `drop_unit` of the draft and `stop_unit` of the running one are
  each `invalid_parameter`; `amend_unit` with a `write_set` of the form applies to the draft and is refused
  `unit_not_amendable` for the running one.
- (f) an index of `clauses` while its directory is absent fails `glob_root_missing`; two clause lines are indexed
  (`initial`) and read back by `ont search` and by `ont get` under the key of point 1 with every property; a changed
  text is an `update`; a unit added with `clauses` naming one of them and a key without a clause is stored, and
  `ont around` from the clause by `clause_units` reaches it; a removed file retracts its clause.
- (g) `wave` set by `add_unit` and changed by `amend_unit` reads back.

The last line of standard output of the rehearsal is `v16 clauses: ok`.

Version 16 stays pinned as stated at the head of section "Version 17: hosts, accounts, samples and checks"; the migration and the rehearsal as they stand now are described in section "Version 17: hosts, accounts, samples and checks", "The migration and the rehearsal".

## Version 17: hosts, accounts, samples and checks
Version 16 remains pinned at
`89d2a9f20141f91cfcf8437714e337996b51aa75:ontology/work.schema.json`,
sha256 `b96965329a1732168c1451b43240776af9fbaf24978913ad7e82eee03dd96b56`.
Version 17 changes what points 8 and 9 below name (`run`, `install`, `start_run`, `start_install` and the grant) and adds
what points 1 to 7 and 9 name; every other value type, source, object type, link type, action, view and function of
version 16 reads the same in canonical JSON.

The hosts the work runs on and the accounts it runs under become objects, so that a Lead, and later the dispatch pass,
asks once what can start now and where. `ap resource` (`specs/ap/resource.md`), on the timer `ap-resource.timer` every
five minutes, observes each host, writes one sample line per host and pass, writes the checks log of `ap check` as
records and observes each account's newest usage-limit reading; `ont fn capacity` and `ont fn gate` answer from the
objects. A host is a tailnet node and names its machine: the two nodes of the PC (the one the checks reach, and the
user's own, which a Lead declares) are two hosts of one machine, whose CPUs and memory `capacity` counts once.

1. `host`, owned by the Ontology, keyed by the native key of the parameter `host` (`primary_key` `/native_key`), titled
   by `node`. Its keys: `local` (the host of the store and of `ap`), each key of the policy's `hosts` (`pc`), and any
   key a Lead declares.

   | Property | Type | Meaning |
   | --- | --- | --- |
   | `node` | string, 200 | the tailnet node's name |
   | `machine` | string, 100 | the computer the node belongs to; two hosts of one machine share its CPUs and memory |
   | `declared_at` | `utc_time` | the time of the last `declare_host` |
   | `answers` | boolean, optional | whether the host answered the last observation |
   | `free` | boolean, optional | whether the host had room for one more unit or check at the last observation |
   | `observed_at` | `utc_time`, optional | the time of the last `observe_host` |
   | `seen_at` | `utc_time`, optional | the last time the host answered |
   | `cpus` | integer, optional | its CPU count as last read |
   | `load_x100` | integer, optional | its one-minute load times 100, rounded (the engine has no fractional number) |
   | `available_mb` | integer, optional | its available memory in MB, rounded down |
2. `declare_host`: `host` (reference, required: its native key is the key), `node` and `machine` (`nonempty_text`,
   required, at most 200 and 100 bytes). One rule `create_or_modify_object` of `host` sets `node`, `machine` and
   `declared_at` (`$now`): a second declare changes them and keeps the readings.
3. `observe_host`: `host` (reference, required), `answers` and `free` (boolean, required), and optional `seen_at`
   (`utc_time`), `cpus`, `load_x100` and `available_mb` (integer). Criteria: `unknown_host` (the host exists);
   `seen_at_in_future` (a `seen_at` that is present and later than `$now`). One rule `modify_object` of `host` sets the
   six and `observed_at` (`$now`); a parameter not given leaves its property as it is, so a host that does not answer
   keeps its last readings and `seen_at`.
4. `account`, owned by the Ontology, keyed by the native key of the parameter `account`, with no required property. Its
   key is the last path component of an account directory (the `account` of a `run`), or the name the user gives an
   allowance no run reports.

   | Property | Type | Meaning |
   | --- | --- | --- |
   | `runtime` | string, 40, optional | the runtime of the account, such as `claude` |
   | `limit` | string, 300, optional | the usage-limit reading of the newest run that reports one, as the run holds it |
   | `limit_at` | `utc_time`, optional | that run's `ended_at` |
   | `limit_run` | reference to `run`, optional | that run |
   | `observed_at` | `utc_time`, optional | the time of the last `observe_account` |
   | `allowance` | string, 300, optional | the allowance the user states, in the user's words |
   | `allowance_at` | `utc_time`, optional | the time of the last `state_allowance` |
   | `allowance_by` | reference to `request`, optional | the user's request that states it |
5. `observe_account`: `account` (reference, required) and optional `runtime` (string, 40), `limit` (`nonempty_text`,
   300), `limit_at` (`utc_time`) and `limit_run` (reference to `run`); one rule `create_or_modify_object` of `account`
   sets them and `observed_at` (`$now`). `state_allowance`: `account` (reference), `allowance` (`nonempty_text`, 300)
   and `by` (reference to `request`), all required; the criterion `by_not_the_users_word` with the three conditions
   `waive_criterion` has under that code (the request exists, is `current` and is of kind `decision`, `order` or
   `answer`); one rule `create_or_modify_object` of `account` sets `allowance`, `allowance_by` and `allowance_at`
   (`$now`). `state_allowance` is the Lead's, after the user's word; `ap resource` applies the other three.
6. `host_sample`, owned by the new source `host_samples`: kind `records`, glob
   `/var/lib/agent-platform/resource/*.samples.jsonl`, `time_member` `observed_at`, `type_member` `type`,
   `complete_listing` set, `fresh_for_s` 1728000 (twenty days, above the 14 days a file is kept). Keyed by the record's
   `key`, `<host>@<seconds>`. Each property is the record's member of its name: `host` (reference to `host`), `at`
   (`utc_time`, the pass's time), `answers` and `free` (boolean), all required; the optional integers `cpus`,
   `load_x100`, `available_mb` and, for `local` only, `slots` (the dispatch pass's slots), `units_running` and
   `units_ready` (the units in those states) and `cpu_waits` (the `ready` units that wait on the CPU).
7. `check`, owned by the new source `checks`: kind `records`, glob `/var/lib/agent-platform/resource/*.checks.jsonl`,
   the same two members and listing, `fresh_for_s` 5184000 (sixty days, above its 30). Keyed by the record's `key`, the
   first 32 hexadecimal digits of the SHA-256 of the line of the checks log. Required, each the member of its name:
   `host` (reference to `host`: `pc` or `local`), `repository`, `head`, `dir` and `command` (strings; `command` the
   words joined by a space, at most 1,000 bytes), `end` (`utc_time`), `exit` and `milliseconds` (integers: the
   command's exit status and the call's duration); optional: `reason` (string, 40, why the call ran here) and `start`
   (`utc_time`).
8. `run` gains the optional properties `host` (reference to `host`, where the stage ran) and `uses` (reference to
   `account`, the account it used), and `start_run` the optional parameters of those names, which its rule sets;
   `install` gains the optional `host` (where the file was installed), and `start_install` the optional parameter
   `host`. No criterion reads them. The link types, each `many_to_one`, forward then reverse: `run_host`, `host_runs`;
   `run_account` (by `uses`), `account_runs`; `install_host`, `host_installs`; `host_sample_host`, `host_samples`;
   `check_host`, `host_checks`; `account_limit_run`, `run_account_limits`; `account_allowance_by`,
   `request_allowances`.
9. The functions `capacity` (no parameter, `timeout_ms` 10000) and `gate` (`since`, `utc_time`, required; `intent`,
   string, optional; `timeout_ms` 600000, the engine's most: the read of the indicators took 47 seconds on 2026-11-21
   and grows), each with the program `/usr/local/bin/ap` and `answer_bytes` 65536. Their answers are
   `specs/ap/resource.md` R12 to R16. The grant's `read` gains `host`, `account`, `host_sample` and `check`, its
   `derive` `host` and `account`, its `actions` the four new actions. Nothing else of the schema changes.

Each new type, action and function has one description of at most 200 bytes; no property or parameter of version 17
has one, so that `ont_describe` and `ont_action_list` stay within 262,144 bytes. The engine's codes the walk below
reads: `declare_host` with an empty `node` is `invalid_parameter`; `observe_host` of a host the store does not have is
`unknown_host`, and with a `seen_at` after now `seen_at_in_future`; `state_allowance` by a request of kind `preference`
is `by_not_the_users_word`; an index of the two sources while their directory is absent fails each with
`glob_root_missing`.

### What the store does not check
- A reference to a host or an account may dangle: `start_run`, `start_install` and a record of `host_samples` or
  `checks` may name a host the store does not have, and `observe_account`'s `limit_run` a run it does not have; the
  reference is stored as it is, and `ont around` from the host reaches the records once it exists.
- Two account directories with one last path component are one account: the key is that component.
- That a sample's readings are the host's, that `free` follows from them, or that a check record is a line of the log:
  the engine reads the records as `ap resource` wrote them.
- That `limit` is JSON: it is the run's text; `capacity` reads it as JSON where it is.
- That `machine` names one computer: two hosts are one machine because a Lead declared them so.
- That the program at `/usr/local/bin/ap` answers the functions: an `ap` older than this change refuses an empty
  argument list with these names, and the call is `function_failed`.

### The migration and the rehearsal
`ontology/migrate` knows version 17; its step is empty (no data migration): no stored run or install gains a host and no
account is made. The line `HIGHEST = 17` names it; `17 18` and `9 18` are pairs it does not know (exit 2). The pairs
refused on the version 10 part of the rehearsal are (9, 18), (10, 10) and (10, 9). An `ap` of the version before sends
`start_run` and `start_install` without the new parameters, which apply as on version 16.

The first store of the rehearsal, which runs on the repository's file, starts and closes an install with `host`. The
second store installs version 16 from Git by its commit and digest (above) instead of the repository's file, with the
globs of `sections`, `components` and `clauses` rewritten to a directory of the rehearsal's own root, and runs the walk
of version 16 on it. Then it installs the repository's file over the objects made under version 16, the globs of
`host_samples` and `checks` rewritten to that root too: every object read under version 16 and the ten views read the
same; the schema differs from version 16 only by points 1 to 9 (each is taken off a copy and the rest compared);
`ont describe` lists the functions `capacity` (no parameter) and `gate` (`since`, `intent`) beside `clause`, `horizon`
and `route`; `ont_describe` and `ont_action_list` stay within 262,144 bytes (the line `v17_mcp_bytes=`);
`ontology/migrate` runs 16 17 (exit 0, the store unchanged) and 17 18 (exit 2). The walk of version 17, each refusal
before the action it guards: `observe_host` of an undeclared host, `unknown_host`; `declare_host` of `pc`; one with an
empty `node`, `invalid_parameter`; `observe_host` with a `seen_at` after now, `seen_at_in_future`; an observation with
readings, then one with `answers` false and no reading, which keeps the readings and `seen_at`; a second `declare_host`
that changes `machine` and keeps the readings, and a second host of that machine; `observe_account` that makes an
account, and a second and a third that change its `limit`; `start_run` with and without `host` and `uses`;
`state_allowance` by a request of kind `preference`, `by_not_the_users_word`, and by a decision, which makes an account
no run names; an index of the two sources while their directory is absent (`glob_root_missing`); a sample line and a
check line indexed (`initial`), read by `ont get` with every property, reached by `ont around` from their host by
`host_samples` and `host_checks`, and retracted with their files. The last line of standard output of the rehearsal is
`v17 resources: ok`.

## Version 18: the credit's ledger
Version 17 remains pinned at
`9683153aeb4f8ba0e855a78a94a2338d94587680:ontology/work.schema.json`,
sha256 `e944d88e686926eb4f1295e89ab6836d5280f004b43d12e154ea1eba0981510d`.
Version 18 changes what point 1 below names (`run`, `start_run` and `close_run`) and adds the function of point 2; every
other value type, source, object type, link type, action, view and function of version 17 reads the same in canonical
JSON.

The Claude API credit has one ledger, the store's runs: a Message Batch that `ap api batch` (`specs/ap/api.md`) submits
is a `run` of role `batch` on the credit's account, reserved at its worst case before the submit and settled by the
results' `usage` after it, so one function sums every spend and no second ledger exists.

1. `run` gains the optional properties `job` (string, at most 40 bytes: the job of the policy's member `api` the batch
   ran for), `reserved_usd_micros` and `settled_usd_micros` (integers, whole micro-USD: the worst case reserved before
   the submit, and the settlement of the results). `start_run` gains the optional parameters `job` and
   `reserved_usd_micros`, and `close_run` the optional parameter `settled_usd_micros`, which their rules set as the
   run's properties of those names; a parameter not given leaves its property as it is. No criterion reads them, and
   none of the six carries a description.
2. The function `api_spend`: the parameter `month` (string, required, `YYYY-MM`), the program `/usr/local/bin/ap`,
   `answer_bytes` 65536, `timeout_ms` 30000, one description of at most 200 bytes. Its answer is `specs/ap/api.md` R17.
   Nothing else of the schema changes.

The rule of the spend (`specs/ap/api.md` R9), which the admission of `ap api batch` and `api_spend` share: the spend of
a period is the runs whose `role` is `batch` and whose `started_at` falls in it; a run counts its `settled_usd_micros`
when it is `closed` and has one, else its `reserved_usd_micros` (a running run, and a closed one without a settlement:
an uncertain submit, a poll that timed out, a close that failed). The read is one search of `run` by `role` and
`started_at`, two required properties, so a running run leaves its page qualified. The periods are the UTC calendar
month and the UTC day.

### What the store does not check
- An amount may be negative: the engine stores the integer it is given.
- A settlement may pass its reservation: the results' `usage` is what the batch cost, whatever the worst case was.
- `job` need name no job of the policy: the policy is the verb's, not the store's.
- `uses` may dangle: no `account` object of the credit need exist (version 17's rule).

### The migration and the rehearsal
`ontology/migrate` knows version 18; its step is empty (no data migration): no stored run gains a job or an amount. The
line `HIGHEST = 18` names it; `18 19` and `9 19` are pairs it does not know (exit 2). The pairs refused on the version
10 part of the rehearsal are (9, 19), (10, 10) and (10, 9). An `ap` of the version before sends `start_run` and
`close_run` without the new parameters, which apply as on version 17; `ap run` sends them so in this version too.

The second store of the rehearsal now installs version 17 from Git by its commit and digest (above) instead of the
repository's file, and runs the walk of version 17 on it. Then it installs the repository's file over the objects made
under version 17: every object read under version 17 and the ten views read the same; the schema differs from version
17 only by points 1 and 2 (each is taken off a copy and the rest compared); `ont describe` lists `api_spend` with
`month` beside `capacity`, `clause`, `gate`, `horizon` and `route`; `ont_describe` and `ont_action_list` stay within
262,144 bytes (the line `v18_mcp_bytes=`); `ontology/migrate` runs 17 18 (exit 0, the store unchanged) and 18 19 (exit
2). The walk of version 18: `start_run` with `job` and `reserved_usd_micros`, then `close_run` with
`settled_usd_micros`, read back by `ont get`; a close without a settlement, which keeps the reservation alone; a
negative reservation and a settlement above it, and a job no policy names, stored as given; a `start_run` and a
`close_run` without the new parameters, which read as on version 17. The last line of standard output of the rehearsal
is `v18 credit: ok`.

## Version 19: sessions as runs, KPIs of an intent, measures
Version 18 remains pinned at
`682ec9d9d3c6c3917860990b10b6a595f92b9c6b:ontology/work.schema.json`,
sha256 `233aab1431aea0385c5333fdd01d20eb966c4c941fa462c85dbc506e7771f5e0`.
Version 19 changes what points 1, 5 and 6 below name (`run`, `kpi` and the grant) and adds what points 2 to 6 name; every
other value type, source, object type, link type, action, view and function of version 18 reads the same in canonical
JSON.

What the work cost is read from the store: every Claude Code session of this platform's agents and stages on this host
is a `run` with its list-price spend by UTC day and its refusals. `ap measure sessions` (`specs/ap/measure.md`) measures
the run `ap run` made for a stage and records a session no `ap run` started (a Lead's, its subagents', a page writer's)
from the session records and the stage records; `ont fn cost` answers from these runs and the merged units. A KPI may
belong to an intent, whose KPIs unit m-kpi measures with `flow` and `share`.

1. `run` gains the optional properties `days` (an array of `{"day", "messages", "usd_micros", "refusals", "file_reads",
   "file_writes", "store_reads", "store_writes"}`, `day` a string and the others integers: for each UTC day
   `YYYY-MM-DD` of the run's messages, their count, their cost at list price in millionths of a USD, and that day's
   refusals and reads and writes of `specs/ap/measure.md` R7), `refusals` (integer: the sum of the days') and
   `measured_at` (`utc_time`). No criterion of an earlier action reads them.
2. `record_session` makes one closed run of a session no `ap run` started. Required: `session` (`nonempty_text`, 200),
   `role` (40), `runtime` (40), `model` (80), each `nonempty_text`, `started_at` and `ended_at` (`utc_time`); optional:
   `account` (string, 200), `record` (`file_path`), `intent` (reference to `intent`), `host` (reference to `host`),
   `uses` (reference to `account`), `input_tokens`, `cache_read_tokens`, `cache_write_tokens`, `output_tokens`
   (integers). Criteria: `ended_before_started` (`started_at` later than `ended_at`); `ended_in_future` (`ended_at` later
   than `$now`). One rule `create_object` of `run` with them, `status` `closed`, `state` `session` and `measured_at`
   `$now`.
3. `extend_session`: `run` (reference, required), `ended_at` (`utc_time`, required), optional `model` (`nonempty_text`,
   80) and the four token counts. Criteria: `not_a_session_run` (the run does not exist, or its `state` is absent or not
   `session`), `ended_in_future`, `ended_before_started` (earlier than the run's `started_at`). One rule `modify_object`
   of `run` sets `ended_at` and the parameters given; one not given leaves its property as it is.
4. `measure_run`: `run` (reference), `days` (the type of point 1) and `refusals` (integer), all required. Criterion
   `unknown_run`. One rule `modify_object` of `run` that sets them and `measured_at` (`$now`) and nothing else, so the
   role, status, times and token counts `start_run` and `close_run` wrote stay.
5. `kpi` gains the optional `intent` (reference to `intent`), with the link `kpi_intent` (forward), `intent_kpis`
   (reverse), `many_to_one`. `set_kpi_intent`: `kpi` and `intent` (references, required); criteria `unknown_kpi`,
   `unknown_intent`, `duplicate_kpi_in_intent` (a KPI of that intent other than the KPI itself has its `name`; the
   criterion reads it as a KPI of the intent with that name and another `task`, since `define_kpi` keeps a name unique
   within a task, so setting a KPI to its own intent again is no refusal); one rule `modify_object` of `kpi`.
6. The functions, each `program` `/usr/local/bin/ap`, `answer_bytes` 65536, `timeout_ms` 600000 (the engine's most: `cost`
   reads the indicators of the merged units, as `gate` does): `cost` (`since`, `until`: string, required; `by`,
   `intent`: string, optional), `flow` (`intent`, `since`, `until`: string, required), `share` (`since`, `until`: string,
   required; `intent`: string, optional). Their answers are `specs/ap/measure.md` R9 to R11 (`flow` and `share` refused
   `function_not_built` until unit m-kpi). The grant's `actions` gain the four actions. Nothing else of the schema
   changes.

Each new action and function has one description of at most 200 bytes; no new property or parameter has one, so that
`ont_describe` and `ont_action_list` stay within 262,144 bytes. The engine's codes the walk below reads: `record_session`
with `ended_at` before `started_at` is `ended_before_started`, with `ended_at` after now `ended_in_future`;
`extend_session` of a run of `start_run` is `not_a_session_run` (with `ended_before_started` when its `ended_at` is
before that run's start), with an `ended_at` after now `ended_in_future`; `measure_run` of a run the store does not have
is `unknown_run`; `set_kpi_intent` of a KPI and an intent the store does not have is `unknown_kpi` and `unknown_intent`,
and of a second KPI of one name in an intent `duplicate_kpi_in_intent`.

### What the store does not check
- That `days` holds a day once, that its entries sum the session records, or that `refusals` is the sum of its days':
  the engine stores the array and the integer it is given; `ap measure sessions` computes them.
- That a session is recorded once: two `record_session` of one session under two request ids make two runs; the pass
  keeps it so, by one request id per session and record and by matching the runs it found before it records one.
- That `role` holds the read-out's words (`lead`, `worker, no record`, `interactive`, or a stage record's role): it is a
  string of at most 40 bytes.
- That a run's `days` are current: a run whose session file is gone keeps the `days` last measured (a pass leaves a run
  it reads nothing of unchanged, `specs/ap/measure.md` R6).
- That `record` is a stage record's path, or `session` a session of the account: the pass sets them from what it read.
- That a KPI's intent is the intent of its task's work: `set_kpi_intent` is the Lead's or m-kpi's.
- That the program at `/usr/local/bin/ap` answers the functions: an `ap` older than this change refuses an empty
  argument list with these names, and the call is `function_failed`.

### The migration and the rehearsal
`ontology/migrate` knows version 19; its step is empty (no data migration): no stored run gains days and no KPI an
intent. The line `HIGHEST = 19` names it; `19 20` and `9 20` are pairs it does not know (exit 2). The pairs refused on
the version 10 part of the rehearsal are (9, 20), (10, 10) and (10, 9). An `ap` of the version before sends every action
as on version 18, and they apply as on version 18; `ap run` sends `start_run` and `close_run` so in this version too.

The second store of the rehearsal now installs version 18 from Git by its commit and digest (above) instead of the
repository's file, and runs the walk of version 18 on it. Then it installs the repository's file over the objects made
under version 18: every object read under version 18 and the ten views read the same; the schema differs from version
18 only by points 1 to 6 (each is taken off a copy and the rest compared); `ont describe` lists `cost` (`since`,
`until`, `by`, `intent`), `flow` (`intent`, `since`, `until`) and `share` (`since`, `until`, `intent`) beside
`api_spend`, `capacity`, `clause`, `gate`, `horizon` and `route`; `ont_describe` and `ont_action_list` stay within
262,144 bytes (the line `v19_mcp_bytes=`); `ontology/migrate` runs 18 19 (exit 0, the store unchanged) and 19 20 (exit
2). The walk of version 19, each refusal before the action it guards: `record_session` with `ended_at` before
`started_at` (`ended_before_started`) and after now (`ended_in_future`), then one with every parameter, read back by
`ont get` with every property; `extend_session` of a run of `start_run` (`not_a_session_run`), then of the session's run,
read back; `measure_run` of a run the store does not have (`unknown_run`), then of the session's run, read back;
`measure_run` on a run of `start_run` and `close_run`, which keeps its `ended_at` and token counts; `set_kpi_intent` of
an absent KPI and intent (`unknown_kpi`, `unknown_intent`), of a KPI to an intent, reached by `ont around` from the
intent by `intent_kpis`, of that KPI and intent again under another request id (applied), and of a second KPI of that
name to the intent (`duplicate_kpi_in_intent`). The last line of standard output of the rehearsal is `v19 measures: ok`.

Version 19 stays pinned as stated at the head of section "Version 20: eval cases"; the migration and the rehearsal as they
stand now are described in section "Version 20: eval cases", "The migration and the rehearsal".

## Version 20: eval cases
Version 19 remains pinned at
`95783e743d47121aeba19fad870ef2ab52ea4a91:ontology/work.schema.json`,
sha256 `5c3310941b8d6866a64d8b5d8e7ce8249b27159bfde45bc6b4e5ca4674ccbfa8`.
Version 20 only adds to version 19. Every value type, link type, action type, view, function and source of version 19
reads the same in canonical JSON; one object type, its source and the type's name in the grant's `read` are added.

A change of the shared instructions, of a repository's `AGENTS.md` or map, or of a design document is gated by the
routing and intake suites (`evals/README.md`). The cases make the gate run only the cases a change can reach: each case
of the two suites is an object that names the files which hold its facts, so that `evals/cases/select` prints the cases
a change serves and `evals/cases/reproduce` shows, on a full gate that failed, that the same rule would have named the
failing cases with fewer cases than the suites hold (`evals/cases/README.md`). No text of a case is stored.

### `case`: one case of the routing or intake suite
One object per case of each case file `evals/cases/index` is given, written to
`/var/lib/agent-platform/cases/<suite>.cases.jsonl`. Keyed by the hex SHA-256 of `<suite>:<case id>`, so a key stays when
the case's text changes; titled by `case_id`. Every property is read `from` its member of the record.

| Property | Type | Meaning |
| --- | --- | --- |
| `suite` | string | `routing` or `intake` |
| `case_id` | string | the case's `id` in its file |
| `file` | string | the repository path `evals/<suite>/cases.json` of the case file, or for a host file the short name its digest line in `evals/<suite>/host-cases.sha256` gives; never a host path |
| `file_digest` | string | SHA-256 of the case file's bytes |
| `facts` | integer | the case's facts: its `must` facts (routing) or its `expect.missing` facts (intake) |
| `unhomed` | integer | the facts that no Markdown file of the repositories read holds |
| `all` | boolean | the case serves every path: it has no fact, one of its facts is unhomed, or its record would pass 60,000 bytes |
| `serves` | array of strings | sorted `<owner/name>:<path>` of each Markdown file that holds one of its facts; empty when `all` |
| `commits` | array of strings | sorted `<owner/name>@<commit>` of the revisions read |
| `map_digest` | string | SHA-256 of `evals/cases/lib.py`: the rule that made the record |

A file holds a fact when every string of the fact, backticks removed and each run of white space made one space, is in
the file's text made the same way.

### Source and grant
The source `cases` is of kind `records` (`specs/ont/index.md` R14 to R29 of the engine): every line of
`/var/lib/agent-platform/cases/*.cases.jsonl` is one record, its time the member `observed_at` (the producer's run time),
its type the member `type`; `complete_listing` is set, so a case whose file or line is gone is retracted, and
`fresh_for_s` is 86,400. The source is owned by its one type. The grant of the domain reads `case`; it is source-owned,
so the grant derives it no more than it derives `section`. No action, function, view or link type is added.

The type has a description of at most 300 bytes and no property has one: `ont_describe` of the repository's schema grows
by about 2,000 bytes (the line `v20_mcp_bytes=` of the rehearsal was 257,087 of 262,144 when this section was written).

### What the store does not check
- That a record's `serves` lists the files that hold the facts at the commits it names: the engine reads the records as
  the producer wrote them. A producer other than `evals/cases/index` may write any list.
- That `facts` and `unhomed` count the case's facts, that `unhomed` is at most `facts`, or that `all` is true when
  `serves` is empty or `unhomed` above 0.
- That `file_digest` is the digest of the file `file` names, that `map_digest` is the digest of the rule's file at a
  revision, or that `commits` names a commit of the repositories the paths belong to.
- That `suite` is `routing` or `intake`, or that a case id is unique within its suite.

### The migration and the rehearsal
`ontology/migrate` knows version 20; its step is empty (no data migration): no case object exists before this version.
The line `HIGHEST = 20` names it; `20 21` and `9 21` are pairs it does not know (exit 2). The pairs refused on the version
10 part of the rehearsal are (9, 21), (10, 10) and (10, 9). An `ap` of the version before reads and writes as on version
19: no verb of `ap` reads a `case`.

The second store of the rehearsal now installs version 19 from Git by its commit and digest (above) instead of the
repository's file, and runs the walk of version 19 on it. Then it installs the repository's file over the objects made
under version 19, with the glob of the source `cases` rewritten to a directory of the rehearsal's own root: every object
read under version 19 and the ten views read the same; the schema differs from version 19 only by the type, the source
and the grant's `read` (each is taken off a copy and the rest compared); the description of the type, and of each of its
properties that has one, is at most 300 bytes; `ont_describe` and `ont_action_list` stay within 262,144 bytes (the line
`v20_mcp_bytes=`); `ontology/migrate` runs 19 20 (exit 0, the store unchanged) and 20 21 (exit 2). The root of the
rehearsal is made under `/tmp` and not under the caller's `TMPDIR`: every redirected path begins with it, and the size of
the engine's description grows with its length (the version 19 line was 260,682 bytes under the host's long `TMPDIR`
and 254,112 under `/tmp`).

The walk of version 20: an index of `cases` while its directory is absent fails `glob_root_missing`; three records (one
of the intake suite with `all` true and `serves` empty, one of the routing suite with an unhomed fact) are indexed
(`initial`), read back by `ont search` with every property, then indexed again unchanged; a line of another type fails
the source `record_type_mismatch` and changes no head; a file written again without one case retracts it. The last line
of standard output of the rehearsal is `v20 cases: ok`.

## Version 21: documents and rule targets
Version 20 remains pinned at
`949478b56c00cd64d559e01b29e7dbb35d26b7b3:ontology/work.schema.json`,
sha256 `916a9f502ca956644330632efa14963455b16e445a511b2633715189bf19b4c2`.
Version 21 changes version 20 in three places only; every object type, link type, function, source and grant reads the
same, and no parameter, criterion or action name changes, so every caller of `ap` sends the same requests and gets the
same answers. The point of the version: a task directory's `STATE.md`, a Lead's hand-over and the table of bottlenecks
are document views rendered by `ont render` from objects, not files edited by hand. The engine that renders them is the
pin of this version (below).

1. The schema.
   - (a) The value type `finding_kind` gains `bottleneck`, after `note` (`incident`, `lesson`, `drift`, `security`,
     `note`, `bottleneck`); the descriptions of the property `finding.kind` and of the parameter `kind` of
     `open_finding` name it. A finding's kind is set only when it opens, so a bottleneck is a finding opened as one. A
     carried note of the Lead is a finding of kind `lesson`, recorded before this version and closed when the refusal
     that prevents it is delivered; a bottleneck row is a finding of kind `bottleneck`, recorded after delivery.
   - (b) Rule targets: the member `target` of a rule, the string `$<parameter>`, names the parameter whose object the
     rule edits (`specs/ont/action.md` R108 of the engine). The rule of `amend_principle` gets `"target":
     "$principle"`, the rule of `end_delegation` `"$request"` and the rule of `mark_memory_record_superseded`
     `"$record"`: each action declares two parameters of the type its rule edits (`principle` and `parent`; `request` and
     `stopped_by`; `record` and `successor`), and the engine refuses such a rule without a target
     (`ambiguous_rule_target`, R109) when a schema is installed. These are the only three rules of version 20 the
     engine refuses: `ont schema check` of version 20 under the pin names exactly them and of version 21 names none.
     `mark_memory_record_pending` has two parameters of its type too, but its type is keyed by `/native_key`, not by
     `$action_id`, and the engine does not refuse it. No other member of an action changes.
   - (c) Three views, each a document (`{"blocks": [...], "args"?: [...]}`; a block is `{"heading", "table" | "list"}`;
     a list prints `- ` and its cells joined by `: `, `- (none)` when empty and `- (+N more; limit L)` past its limit;
     `specs/ont/render.md` R51 to R54 of the engine). An open intent is one whose `status` is `draft`, `assumed` or
     `confirmed`; a live finding is one whose `state` is `open` or `planned`. The grants do not change: every type the
     views read is in the grant's `read` already.

     | View | Arguments | Blocks, in this order |
     | --- | --- | --- |
     | `lead_state` | `directory` | `Intent`: a list of the open intent of that `directory`, newest `amended_at` first, `$key`, `lead_session`, `lead_named_by`, `notes`, limit 1. `Holds`: a list of the active holds by `set_at`, `$key`, `effect`, `until`, limit 6. `Lessons`: a list of the live findings of kind `lesson` by `first_seen_at`, `$key`, `summary`, limit 8. |
     | `lead_handover` | `directory`, `intent`, `task` | `Mandate`: a table of the open intent of `directory` (`Key`, `Outcome`, `First user`, `Lead`), limit 1. `Criteria`: a table of the criteria of `intent` by `added_at` (`Key`, `State`, `Check`, `Evidence`), limit 40. `Units`: a table of the units of `intent` in the states `draft`, `ready`, `running`, `accepted` and `stopped` by `added_at` (`Key`, `State`, `Class`, `Waits on`), limit 100. `Baseline`: a table of the KPIs of `task` by name (`KPI`, `Current`, `Observed`, `Evidence`), limit 60. `Lessons`: as in `lead_state`, limit 40. |
     | `bottlenecks` | none | `Open`: a table of the live findings of kind `bottleneck` by `$key` (`Key`, `Bottleneck`, `Value and command`, `Last seen`), limit 200. `Closed`: a list of those whose `state` is `closed` or `dismissed` by `$key`: `$key`, `summary`, `reason`, limit 200. |

     So the markdown of `lead_state` is at most 25 lines: two marker lines, three headings, two empty lines and at most
     2, 7 and 9 item lines (an item line and the line `- (+N more; limit L)`). The engine writes a line break inside a
     cell as a space and an opening or closing marker of a block inside a cell with an escape, so a note cannot add a
     line or end its block. `ont describe` of the engine lists the table views and not the documents; a document is
     read with `ont render`. A table view reads the bytes it read under version 20.

2. The engine. `ENGINE-PIN` holds `d35048a568230e4065910ddcea56efa8de1d1db4`, the ontology-platform merge of the unit
   view-doc. Its history holds the merges of the units sec-actor (`87b40bb29575fef8bef595349cdfe642f3a9cd9a`) and
   dom-isolate (`a5230373c9e0da7ab1b9d4b80588262dc0c14f61`), and no other commit is the pin. An `ont` older than the pin
   refuses `blocks` and `target` of a schema (`unknown_field`), so delivery installs the engine before the schema
   (`specs/ap/deliver.md` R37): the call with `engine` first, then the call that installs version 21. Between those two
   calls alone, the three actions of point 1 (b) refuse `ambiguous_rule_target`: the engine of the pin applies the
   strict check to a new install, an identical reinstall included, and refuses a rule without its target (R110).

   A stage of a unit holds no credential for the private ontology-platform, so `cargo install --git` of a pin fails
   there. The rule of `./check`: a unit that moves the pin is made ready only after the Lead installs
   `/usr/local/bin/ont-<its pin>`, which `ci/engine-pin.sh` takes when that file is executable and names the pin (the
   line `check: engine /usr/local/bin/ont-<pin> (pinned)`); a stage sees `/usr` read-only. The host's `ont` moves only by
   delivery with `engine`, in two calls (the engine, then the schema), and until then `ont-<pin>` serves the `./check` of
   the next unit too.

   What a reader of the store sees change since the engine of version 20's pin (`c600967`): a row of `ont log` names its
   actor with `principal` (`uid:<n>`), `host` and `claimed` (the names of the actor's members the caller supplied: `agent`,
   `client`, `role`); a call whose action type is declared by two domains refuses `action_ambiguous` (field `domains`); a
   schema with a rule that needs a target refuses `ambiguous_rule_target`; `--now` with `--store` naming the default store
   refuses `now_at_default_store` (without `--store`, `now_requires_store`).

   The behaviour of `amend_principle` changes with the target. Under `c600967` a call that gave `parent` edited the
   parent: the engine took the first reference parameter of the type in name order, and `parent` sorts before
   `principle`. The rehearsal's row `want-reparent` asserted only the parent's key and so passed. From version 21 the
   call edits `principle` and only sets its `parent`; the parent given is left as it was (its `parent`, `statement`,
   `amended_at` and every other member). A principle that a call with `parent` damaged under `c600967` is repaired by the
   Lead's own reading of `ont log`, not by this version. `end_delegation` and `mark_memory_record_superseded` edit
   `request` and `record`, as under `c600967`, which took the first in name order.

### What the store does not check
- That a lesson is closed when the refusal that prevents it is delivered: `close_finding` is the Lead's step, and a
  lesson that stays open stays in `lead_state`.
- That a bottleneck's key keeps its row number: the key is the native key of the finding, chosen by the Lead when it
  opens one; the store keeps a key unique and nothing more.
- That `STATE.md` holds at most 30 lines, or that a block of it is current. A `lead_state` block is at most 25 lines; the
  file's other lines are the Lead's. `ap state <directory> --text` prints the line count, the number of rendered blocks
  and whether the file is over (`specs/ap/state.md`), and `ont render --check STATE.md` reads a block's currency.
- That the intent of a `directory` is the only one: `lead_state` shows the newest open intent of that `directory` and
  says `- (+N more; limit 1)` when there are others.
- That a finding of kind `lesson` or `bottleneck` is a lesson or a bottleneck in fact: the kind is the opener's word.

### The migration and the rehearsal
`ontology/migrate` knows version 21; its step is empty (no data migration). The line `HIGHEST = 21` names it; `21 22`
and `9 22` are pairs it does not know (exit 2). The pairs refused on the version 10 part of the rehearsal are (9, 22),
(10, 10) and (10, 9). An `ap` of the version before reads and writes as on version 20.

Under the engine of the pin a new install, an identical reinstall included, takes the strict check, which refuses a rule
of point 1 (b) without `target`. The versions the rehearsal installs from Git hold such rules:
`mark_memory_record_superseded` from the version of commit `f46cdf49ba74e117ddaaf387416a0eac1d53f2af` on,
`end_delegation` from version 10, `amend_principle` from version 13. Each pinned version is therefore installed as a
copy in which only those rules gain the `target` of point 1 (b), after the digest of its Git bytes is asserted, beside
the copy that already moves the sources' paths (`redirect.make` does both, and asserts that the copy restored to the
Git bytes differs from them by the three targets alone); no walk of an earlier version is removed. The two installs of
the first store that asserted no digest, version 5 (`f46cdf49ba74e117ddaaf387416a0eac1d53f2af`) and version 6
(`8ad36bf3cf10e19659965cc2d458a921533cdfae`), now assert their Git digests, the ones the second store's `install`
asserts, before their copies.

The second store of the rehearsal now installs version 20 from Git by its commit and digest (above) instead of the
repository's file, and runs the walk of version 20 on it. Then it installs the repository's file over the objects made
under version 20: every object read under version 20 and the twenty views read the same (the table views, byte for
byte but for the schema's version in the marker line); the schema differs from version 20 only by points 1 (a) to (c)
(each is taken off a copy and the rest compared, and the three documents are compared with the blocks above);
`ont_describe` and `ont_action_list` stay within 262,144 bytes (the line `v21_mcp_bytes=` of the rehearsal was 257,111
and 158,163 when this section was written); `ontology/migrate` runs 20 21 and 19 21 (exit 0, the store unchanged) and
21 22 (exit 2).

The walk of version 21: `open_finding` with kind `bottleneck` applies and a word that is not a kind is refused
`invalid_parameter`; `amend_principle` with `principle` and `parent` edits that principle and leaves every member of the
parent and of the parent's own parent as it was; `end_delegation` supersedes `request` and leaves `stopped_by` current;
`mark_memory_record_superseded` marks `record` and leaves `successor` as it was. Then objects in every block (an open
intent with a `directory`, its Lead and notes, a retired intent and an intent of another directory that the views leave
out, criteria, units, a dropped unit that is left out, a KPI of a task with a measurement, active and lifted holds, live,
closed and dismissed lessons, live, closed and dismissed bottlenecks): each document renders twice with the same bytes;
`render --write` into a file with text around one block and `render --check --expect-blocks 1` exit 0, a change of the
store makes `--check` refuse `render_drift`, and `--expect-blocks 2` refuses `render_block_count`; after `close_finding`
of a lesson the next render of `lead_state` lacks it; a second open intent of the directory, ten active holds and ten
more live lessons make `lead_state` exactly 25 lines, with a note of several lines among them. The last line of standard
output of the rehearsal is `v21 documents: ok`.

## Version 22: roles
Version 21 remains pinned at
`72fb5e499221d3dc030404ddfa308c673ba7096e:ontology/work.schema.json`, sha256
`1812ef2baac76e4c78fc3208c69926d73fb6b5bab7f2ee3361cfa6723499cb35`. Version 22 changes version 21 in one place only,
`grants` (and the number `version`); every action type, object type, value type, link type, view, source and function reads
as on version 21 in canonical JSON. The point of the version: one grant of every action to every caller becomes a grant
per role, so that a service that drives units can no longer approve one, a stage applies nothing, and a Lead's every
write logs its role. The contract is `specs/ap/roles.md`.

1. The grants. `grants[0]` is a grant of principal `agent` without `role`: `read` and `derive` those of the one grant of
   version 21, `actions` `[]` and `functions` `["route"]` (a caller with no role calls `route` and applies nothing). Then
   one grant per role, in this order, each with `scope` `{}`, `derive` `[]`, its actions and functions sorted, and `read`
   the grant without a role's when it lists an action (the engine refuses a grant that applies an action without reading
   the types its parameters dereference, `reference_read_forbidden`), else `[]`:

   | Role | Actions | Functions |
   | --- | --- | --- |
   | `lead` | every action type (96) | every function (9) |
   | `dispatch` | `accept_unit`, `amend_unit`, `carry_review`, `close_run`, `close_unit_review`, `merge_unit`, `note_unit_wait`, `record_head`, `reopen_unit`, `resume_unit`, `start_run`, `start_unit`, `start_unit_review`, `stop_unit` | none |
   | `deliver` | `close_install`, `start_install` | none |
   | `watch` | `close_finding`, `open_finding`, `reopen_finding`, `see_finding_again` | none |
   | `route` | none | none |
   | `measure` | `declare_host`, `extend_session`, `measure_run`, `observe_account`, `observe_host`, `record_measurement`, `record_session` | `api_spend`, `capacity`, `cost` |
   | `api` | `close_finding`, `close_run`, `open_finding`, `reopen_finding`, `see_finding_again`, `start_run` | none |
   | `implementer`, `fixer`, `verifier`, `reviewer`, `writer` | none | `clause` |

   `approve_unit` and `record_principle` are in `lead`'s grant alone. A unit that adds an action or a function adds it to
   `lead`'s grant and to each role that applies or calls it.

2. The engine. `ENGINE-PIN` holds `1553ad19d8dc2d642cdeb4a93187e01f864a22c0`, the ontology-platform merge of the unit
   sec-grant, whose history holds the pin of version 21 and no other commit is the pin. Under it the request member
   `role` of `ont action apply` and `ont action validate` is checked: with no role the grant without a role answers
   (`not_granted` for every action), a role the roles file does not list is `role_not_admitted` (`detail`
   `role_not_listed`; `roles_file_absent` without the file), and a function call takes its role from `ONT_ROLE` alone.
   The roles file is `roles.json` in the store's directory, `{"principals":{"uid:<n>":[roles]}}` (`deploy/roles.json`,
   installed by delivery, `specs/ap/deliver.md` R58). The engine that answers `ont` on a host older than the pin takes
   neither `functions` of a grant nor `role` of a body: delivery installs the engine first (`specs/ap/deliver.md` R37).

3. Every apply of `ap` names its role (`specs/ap/roles.md` R3); a stage's run is applied by its driver as `dispatch` with
   the stage's role as the run's parameter, and `ap api batch`'s as `api` with `batch`. The programs outside `ap` that
   apply send a fixed role in the body and keep dropping `ONT_ROLE`: the batch readers `api`, `evals/cases/reproduce` and
   `score --record` `lead`, `ontology/migrate` `deliver`. A migration step that applies an action needs that action in
   `deliver`'s grant. The services carry `Environment=ONT_ROLE=<role>`.

### What the store does not check
- That each request `record_principle` names exists: a criterion tests no element of an array (engine `specs/ont/action.md`
  R68). No existence check is built; a later unit needs the engine or a verb.
- That a root caller claims the role it is: any role the roles file lists may be claimed by any caller of that uid. The
  role is a guard against error; the boundary against a stage is the operating system and the door.
- That a stage applies nothing: the grants say so, the stage's view holds no store.
- That a role's grant keeps up with its programs: a unit that adds an action adds it to the grants itself, and the
  rehearsal asserts the table, not the programs.

### The migration and the rehearsal
`ontology/migrate` knows version 22; its step is empty. `HIGHEST = 22`; `22 23` and `21 21` are pairs it does not know
(exit 2); the pairs refused on the version 10 part of the rehearsal are (9, 23), (10, 10) and (10, 9). Its applies carry
the role `deliver`. An `ap` of the version before sends no role: it is refused `not_granted` until delivery has installed
the roles file and the schema (`deploy/README.md`, "The first delivery of roles").

The first store of the rehearsal installs the repository's file over version 9 and, from then on, claims `lead` on each
apply with a roles file beside the store. The second store installs version 21 from Git by its commit and digest (above)
instead of the repository's file, runs the walk of version 21 on it, then installs the repository's file: every object
read under version 21 and the views read the same, the schema differs from version 21 only by `version` and `grants`,
`ontology/migrate` runs 21 22 and 20 22 (exit 0, the store unchanged) and 22 23 (exit 2). The functions of that copy run a
program of the rehearsal's own, so that the rows ask only whether a grant lets a call through. The rows of version 22:
an apply of `note_intent` with no role is `not_granted` (before and after the roles file is written; the
`env -u ONT_ROLE` of the rehearsal keeps the caller's role out), with the role `lead` and no file `role_not_admitted`,
with a role the file does not list `role_not_admitted`, with `lead` and with `ONT_ROLE=lead` in the environment applied;
`approve_unit` and `record_principle` under each role but `lead` are `not_granted`; an `open_finding` under a stage role
and under `dispatch` is `not_granted`, under `watch` and `api` applied; `declare_host` under `measure` applied and under
`watch` `not_granted`; `start_install` under `deliver` reaches its criteria; `ont fn route` with no role, under
`verifier` and under `deliver` answers; `ont fn clause` under `verifier` answers and with no role is `not_granted`;
`capacity` is `not_granted` with no role and under `verifier` and answers under `measure` and `lead`; `cost` under
`verifier` is `not_granted`; `ont fn clause` under a role the file does not list is `role_not_admitted`. A row whose
refusal changed from the base's answer is named in the pull request.

## Version 23: capacity for dispatch
Version 22 remains the schema of the commit before this one. Version 23 changes version 22 in one place only: the grant
of the role `dispatch` gains `capacity` in `functions` (the list was absent; it is `["capacity"]`), and the number
`version` becomes 23; every action type, object type, value type, link type, view, source and function, and every other
grant, reads as on version 22 in canonical JSON. The point of the version: `ap unit run` is the driver of a unit and
reads the store's function `capacity` once before a verifier round, to place the look on the local PC when the PC is
free and this host is loaded (`specs/ap/unit-run.md` R45). The function call claims the role of the driver,
`dispatch` (`specs/ap/roles.md` R2, R3): `ap work` sets `ONT_ROLE=dispatch` on every run it starts, and a function call
takes its role from `ONT_ROLE` alone.

1. The grant. `dispatch` keeps its fourteen actions and now holds the function `capacity`; the grants of the other roles
   are as on version 22 (`measure` holds `api_spend`, `capacity` and `cost`; `lead` every function).
2. The engine. `ENGINE-PIN` is unchanged: a grant with `functions` is the engine's since version 22.

### The migration and the rehearsal
`ontology/migrate` knows version 23; its step is empty. `HIGHEST = 23`; `23 24` and `21 21` are pairs it does not know
(exit 2); the pairs refused on the version 10 part of the rehearsal are (9, 24), (10, 10) and (10, 9). The walk of
version 22 runs on the repository's file (now version 23): the schema differs from version 21 only by `version` and
`grants`, `ontology/migrate` runs 21 23, 20 23 and 22 23 (exit 0, the store unchanged) and 23 24 (exit 2). One row is
new: `ont fn capacity` with `ONT_ROLE=dispatch` answers (it was `not_granted` under that role on version 22). The
assertions of the rehearsal that named version 22 follow the file's version (23).

## Version 24: subjects
Version 23 remains pinned at
`8c83202ddca01bdc68fba5d00244e0d57d87d288:ontology/work.schema.json`,
sha256 `0d93be949a122324b2d77439b84028ca24f00d71e34ccf2a3b8f78547351f144`.
Version 24 declares the interface `subject`, what a hold, a request or a finding is about, and one action each acts on a
subject. Every value type, object type, link type, action type, view, source, function and grant not named below reads
as on version 23 in canonical JSON. The point of the version: a hold or a finding about a host has nothing to refer to
without another parallel property; the interface lets one reference name an intent, a unit, a finding or a host. The
engine is the pin of this version; `ENGINE-PIN` is `3a1eda9f95d731ab3a43ba9afa7336e965c0c04b` (updated from
`48530577c3d5ad7376b7c57f7a7e6531abef78e6` for `ont serve`, with no schema change).

1. The interface. The top-level member `interfaces` holds `subject` (a description and `properties` `{}`); `intent`,
   `unit`, `finding` and `host` each have `implements` `["subject"]`. `account` implements nothing.
2. The hold. `hold` gains the optional property `subject` (`{"ref": "subject"}`) and the link `hold_subject` /
   `subject_holds` (`many_to_one`, `to` the interface); `task` is optional. `set_hold` takes `subject` and `task` (both
   optional), `effect`, `until` and `scope` (optional, 200 bytes). Its criteria, in this order: `no_subject` (neither
   `subject` nor `task` given), `unknown_subject`, `unknown_task`, `duplicate_active_hold` (an active hold of the same
   `effect` on the same subject, read through `subject_holds`, or on the same task, through `holds`). One rule creates the
   hold with `subject`, `task`, `effect`, `until`, `scope`, `status` `active` and `set_at`. `set_hold_on` is removed;
   `lift_hold` is unchanged.
3. The refusal of work. The criterion `held` of `start_unit`, `resume_unit`, `merge_unit`, `close_unit` and `reopen_unit`
   keeps its code and message and reads `subject_holds` from `$unit` and, with `$intent` given, from `$intent`: a hold on
   a unit or an intent refuses the same actions with the same code as a hold of `set_hold_on` did. The view
   `holds_on_work` lists the active holds that have a subject, oldest `set_at` first, with the columns Effect, Until,
   Subject and Scope.
4. The finding. `finding` gains the optional property `subject` and the link `finding_subject` / `subject_findings`;
   `open_finding`, `see_finding_again` and `reopen_finding` take the optional parameter `subject`, which their rule sets
   (absent: unchanged). No criterion of theirs reads it.
5. The request. `request` gains the optional property `subject` and the link `request_subject` / `subject_requests`;
   `request_route` gains the value `subject`. `route_request` takes `request` and `subject` (both required); criteria
   `request_not_current`, `unknown_subject`, `request_confirms_an_intent`; its rule sets `route` `subject`, `subject` and
   `routed_at` and clears `intent`, `unit` and `finding`. `route_request_to_unit` and `route_request_to_finding` are
   removed. `set_request_aside` also clears `subject`. The criterion `by_not_routed_here` of `confirm_intent`,
   `name_lead` and `waive_criterion` passes for a request routed as on version 23 (`route` `intent`, its `intent` the
   intent) or by the new form (`route` `subject`, its `subject` that intent; for `waive_criterion` the criterion's
   intent); these are the only criteria that read a request's `route`. The view `requests_by_topic` gains the column
   Subject after Intent.
6. Kept for objects written before this version and set by no action: `hold.unit`, `hold.intent`, `request.unit`,
   `request.finding`, the route values `unit` and `finding`, and the links `hold_unit`, `hold_intent`, `request_unit` and
   `request_finding`. The removed actions leave every grant. The engine accepted `linked` from `$subject` (a parameter
   that references the interface), so `duplicate_active_hold` reads the subject and the task.

### What the store does not check
- A finding's subject may name no object: the action reads no property through the interface.
- `route_request` no longer refuses a closed intent (`intent_closed`): an action reads no property through the
  interface. `ap request` checks the intent first: a route given in the request by `specs/ap/request.md` R12, a route
  `supersede` inherits by R17.
- A hold written before this version with `unit` or `intent` and no `subject` is listed by `ap status` with `subject`,
  `unit` and `intent` null and stops no unit, and `holds_on_work` does not list it.
- A request written before this version with the route `unit` or `finding` is read by `ap request` as on version 23
  (`specs/ap/request.md` R16, R20).
- A subject may be a host, a finding, an intent or a unit that is closed, dropped or retired; a hold on it stays active
  until `lift_hold`.

### The migration and the rehearsal
`ontology/migrate` knows version 24; its step is empty. `HIGHEST = 24`; `24 25` is a pair it does not know (exit 2); the
pairs refused on the version 10 part of the rehearsal are (9, 25), (10, 10) and (10, 9). The walk of versions 22 and 23
runs on version 23 installed from Git by the commit and digest above (it ran on the repository's file before); its pair
refused is 23 25. The rehearsal then installs the repository's file over the objects that walk made, with two requests
routed under version 23 (one to an intent, one to a unit): every object reads the same, every view reads the same but
`holds_on_work` (no active hold has a subject yet: no row) and `requests_by_topic` (the same rows, a column more); the
schema differs from version 23 only by points 1 to 6 (the changed names of each section are compared); `ont describe`
lists the interface `subject`; `ont_describe` and `ont_action_list` stay within 262,144 bytes (the line `v24_mcp_bytes=`
was 256,410 and 155,646 when this section was written); `ontology/migrate` runs 23 24 and 22 24 (exit 0, the store
unchanged) and 24 25 (exit 2).

The walk of version 24, each refusal before the action it guards: `set_hold` is refused `no_subject`, `unknown_subject`
(a unit and a host), `unknown_task` (with a subject and alone) and `duplicate_active_hold` (on a subject and on a task);
a hold on a unit refuses its `start_unit` `held` and, lifted, admits it; a hold on an intent refuses the `start_unit` of
its unit and, lifted, admits it; a hold on a host, one on a task alone and one on both apply, and `holds_on_work` lists
the two that have a subject; `route_request` is refused `unknown_subject`, then routes a request to an intent, a unit, a
finding and a host, each time clearing `intent`, `unit` and `finding` (the two requests routed under version 23 are
routed again and lose their old references); `set_request_aside` clears `subject`; `confirm_intent` and `name_lead` by a
request routed to the intent by `route_request` apply, and by one routed to a unit of the same key are refused
`by_not_routed_here`; `open_finding` with a host as subject applies, `see_finding_again` without a subject leaves it,
`see_finding_again` and `reopen_finding` set the subject of a finding that had none; `ont around` from the host reaches
its findings through `subject_findings` and its holds through `subject_holds`. The last line of standard output of the
rehearsal is `v24 subjects: ok`.

## Version 25: the unit of the v3 driver
Version 24 remains pinned at
`3401de353f4a1a22f3fc93f47cb9710de7ac35d7:ontology/work.schema.json`,
sha256 `f5b88e9fac560fbb75181acad0a4cc5234ae6867d7ecc9b5842208282bc11b8b`.
Version 25 removes 19 action types and 3 views that no session applied since 2026-11-17 and that no source of `ap`
names, and gives a unit the fields the v3 driver reads, with five actions that set them. Every value type, object type,
link type, action type, view, source, function and grant not named below reads as on version 24 in canonical JSON. The
point of the version: the description an agent reads (`ont_describe`) carries no action that nobody applies, and the
units v3-unit-object, v3-pass-approval, v3-intent-answers and v3-flow-by-tier compile against generated types that hold
a unit's kind, its first use, its delivery dependencies, its deferral and the approver of its head. `ENGINE-PIN` is
unchanged.

1. Removed action types, each also taken out of every grant: `start_worker_run`, `note_worker_run`, `close_worker_run`,
   `mark_memory_record_pending`, `mark_memory_record_ready`, `mark_memory_record_superseded`, `withdraw_memory_record`,
   `open_plan`, `amend_plan`, `record_scope_review`, `open_thread`, `amend_thread`, `state_objective`,
   `restate_objective`, `confirm_objective`, `amend_objective`, `retire_objective`, `record_check` and `release_item`. As
   on version 24, the object types, properties, value types and link types they wrote (`worker_run`, `memory_record`,
   `thread`, `plan`, `objective`, `item` and theirs) stay for the objects written before, and no action sets them.
2. Removed views: `live_workers` and `closed_workers` (over `worker_run`) and `current_memory_records` (over
   `memory_record`). `ontology/memory-index-walk.py`, the walk of the removed `memory_record` actions and of that view,
   is removed with them; its commands in "Version 3" above no longer run.
3. Value types: `unit_kind`, one of `rust`, `schema`, `instructions`, `removal`, `script`, `typescript`, `config`,
   `import`; `unit_approver`, one of `lead`, `policy`.
4. The optional properties of `unit`: `kind` (`unit_kind`); `use` (string, 600 bytes: the real run that shows the first
   use, or `none:` and the reason); `used_at` (`utc_time`); `use_evidence` (string, 1,000 bytes);
   `depends_delivered` (an array of references to `unit`); `deferred_by` (a reference to `request`); `approved_by`
   (`unit_approver`); `guarded` (boolean). No link type is added: no criterion reads them through a link.
5. `add_unit` and `amend_unit` take the optional parameters `kind`, `use` and `depends_delivered` and set them (absent:
   `amend_unit` keeps the stored value). `record_head` takes the optional parameter `guarded` and sets it.
   `approve_unit` also sets `approved_by` to `lead`.
6. `record_use` (`unit`, `evidence` of at most 1,000 bytes): criteria `unit_not_merged` (the state is `merged` or
   `done`), `use_not_named` (the unit's `use` is present and does not begin with `none:`: the engine of the pin has no
   prefix operator, so the criterion refuses a `use` that is `ge` `none:` and `lt` `none;`, which are exactly the texts
   that begin with `none:`), `evidence_empty`; the rule sets `used_at` to the time of the apply and `use_evidence`.
7. `defer_unit` (`unit`, `by`, a request): criteria `unit_not_deferrable` (the state is `draft`, `ready` or `stopped`)
   and `by_not_the_users_word` (as `waive_criterion`'s); the rule sets `deferred_by` and the state `draft`.
   `undefer_unit` takes the same parameters and the same criterion on `by`, and clears `deferred_by`. `ready_unit`
   gains its last criterion, `deferred`: it fails while `deferred_by` is present.
8. `approve_unit_by_policy` (`unit`, `head`): criteria `unit_not_accepted` and `head_differs` (as `approve_unit`),
   `class_not_contract` (the class is `contract`), `guarded` (the unit's `guarded` is present and false) and
   `not_dispatch` (the actor's role is `dispatch`); the rule sets `approved_head` and `approved_by` `policy`. The
   policy's approval rule of `ap unit run` applies it (unit v3-pass-approval); `merge_unit` and `close_unit` read
   `approved_head` as before, whoever set it.
9. `answer_questions` (`intent`, `questions`, the whole list in the form `amend_intent` takes, and `by`, a request):
   criteria `intent_closed` (as `amend_intent`), `by_not_the_users_word` and `by_not_routed_here` (as
   `confirm_intent`); the rule sets `questions` and leaves `status`, `amended_at`, `confirmed_by` and
   `confirmed_delegated`: an answer does not send a confirmed intent back to draft.
10. The function `flow` takes the optional parameter `by` (a string). Its program reads it from the unit
    v3-flow-by-tier on.
11. The grants. Every grant loses the removed actions. `lead` gains the five new actions; `dispatch` gains
    `approve_unit_by_policy` and `open_finding`; `measure` gains `open_finding`, `see_finding_again`, `close_finding`
    and `reopen_finding` (`specs/ap/roles.md` R2: the policy's approval rule of `ap unit run` and the routing pass, which
    the units v3-pass-approval and v3-routing-map build). A caller of the role `lead` reaches
    `approve_unit_by_policy`'s criteria and is refused `not_dispatch`.

### What the store does not check
- That a unit of `depends_delivered` is delivered, or that it exists: no criterion reads the list; the driver does
  (unit v3-unit-object).
- That `guarded` says the truth: `record_head` stores what its caller says; a head recorded without it leaves the unit
  to the Lead (`guarded` refuses an absent value).
- A `use` that begins with `None:` or with a space before `none:` is a named use: the comparison is of bytes.
- `record_use` applies again on a unit that has a use and replaces `used_at` and `use_evidence`.
- `undefer_unit` of a unit that is not deferred applies and changes nothing; of a unit that does not exist the engine
  refuses it `rule_reference_unavailable` before any criterion (no code of the action). `defer_unit` keeps `ready_at`.
- An answer of `answer_questions` may be empty, and the number of questions is not bounded, as in `amend_intent`.
- `approved_by` of a head approved before this version is absent.

### The migration and the rehearsal
`ontology/migrate` knows version 25; its step is empty. `HIGHEST = 25`; `25 26` is a pair it does not know (exit 2);
the pairs refused on the version 10 part of the rehearsal are (9, 26), (10, 10) and (10, 9), the walk of versions 22
and 23 refuses 23 26 and the walk of version 24 24 26. The rows of the first store from its install over version 9 on
(the install attempts, the rows of version 9, which apply `state_objective`, `restate_objective`, `confirm_objective`,
`amend_objective`, `retire_objective`, `record_check` and `release_item`, and its comparison of the views of version 9,
`live_workers`, `closed_workers` and `current_memory_records` among them) run on version 24 installed from Git by the
commit and digest above, as does the walk of version 24 on the second store; both ran on the repository's file before.
The rehearsal no longer runs `ontology/memory-index-walk.py`, which is removed.

The rehearsal then installs the repository's file over the objects the walk of version 24 made: every object reads the
same, the 20 views that stay read the same but for their version, the three removed views are `unavailable` and each
removed action is `unknown_action`; the schema differs from version 24 only by points 1 to 11 (the changed names of
each section are compared, the five unit actions that stay are those of version 24 but for their additions, and each
grant is that of version 24 less the removed actions plus the new ones); `ont describe` names version 25;
`ont_describe` and `ont_action_list` stay within 262,144 bytes and `ont_describe` is smaller than version 24's
measured in the same run (the line `v25_mcp_bytes=` was 242,806 and 138,844 when this section was written, against
256,410 and 155,646 for version 24); `ontology/migrate` runs 24 25 and 23 25 (exit 0, the store unchanged) and
25 26 (exit 2).

The walk of version 25, each refusal before the action it guards: `add_unit` sets `kind`, `use` and
`depends_delivered`, and `amend_unit` changes `kind` and `depends_delivered` and keeps `use`; `record_use` is refused
`unit_not_merged` on a draft, then, the unit merged after a `record_head` with `guarded` true, `evidence_empty`, and
applies; it is refused `use_not_named` on a merged unit without a use and on one whose use begins with `none:`;
`defer_unit` is refused `unit_not_deferrable` (a running unit) and `by_not_the_users_word` (a preference), and applies on
a ready unit, which returns to draft; `ready_unit` is refused `deferred`; `undefer_unit` is refused
`by_not_the_users_word` and, for a unit that does not exist, `rule_reference_unavailable`, and applies, after which
`ready_unit` applies; `approve_unit_by_policy` of an accepted contract unit is refused `guarded` (its head recorded
`guarded` true), then, the unit reopened and its new head recorded with `guarded` false, `unit_not_accepted` (running),
`head_differs`, `not_dispatch` (role `lead`), `not_granted` (role `watch`) and `class_not_contract` (an accepted plain
unit), and applies under `dispatch` (`approved_by` `policy`); `approve_unit` then sets `approved_by` `lead` and the unit
merges; `answer_questions` is refused `intent_closed` (a retired intent), `by_not_the_users_word` (a preference routed
to the intent) and `by_not_routed_here` (an answer routed to another intent), and applies: the confirmed intent's
`questions` change and no other field; `flow` with `by` answers under `lead`; `open_finding` under `dispatch` and the
four finding actions under `measure` apply. The last line of standard output of the rehearsal is
`v25 driver fields: ok`.

## Version 26: what is used
Version 25 remains pinned at
`3195e3a98be37cd856fb3cb42e497af9452af55c:ontology/work.schema.json`,
sha256 `5da65525b31b666db7a2d1d36c486df4af5be43eae85090ad59b2f6df04f5cab`.
Version 26 removes the 10 action types and 4 views that neither the code of `ap`, nor an installed instruction file, nor
a host script names, and gives a KPI an intent as its home. Every value type, object type, link type, action type, view,
source, function and grant not named below reads as on version 25 in canonical JSON. The point of the version: the
description an agent reads (`ont_describe`) carries no action and no view that nobody uses, so that it has room for the
domains the host will add, and `ci/check-schema-use.py`, a step of `./check content`, refuses a schema that declares one
again. A KPI of a new intent had no home: `define_kpi` required a task, and no program of the host writes a task any more.
`ENGINE-PIN` is unchanged.

1. Removed action types, each also taken out of every grant: `record_decision`, `supersede_decision`, `add_item`,
   `amend_item`, `start_item`, `close_item`, `drop_item`, `set_order`, `triage_decision` and `close_unit`. As on version
   25, the object types, properties, value types and link types they wrote (`decision`, `item`, `board` and theirs,
   and the properties of `unit` that `close_unit` set) stay for the objects written before.
2. Removed views: `kpi_board`, `current_decisions`, `lead_state` and `lead_handover`.
3. `merge_unit`: the message of its criterion `no_repository`, which named `close_unit`, becomes "merge_unit records a
   merge in a repository: choose a unit with one."; its code and its condition are unchanged. A unit without a
   repository has no action that ends it.
4. `kpi`: the property `task` is optional (`required: false`), as version 24 made `hold.task` optional.
5. `define_kpi` takes the optional parameters `intent` and `task` (exactly one of the two), `name`, `definition` and
   `target` as before. Its criteria, in this order: `home_required` (none or both of `intent` and `task` given),
   `unknown_intent`, `unknown_task` (each only when given), `duplicate_kpi` (a KPI of the same name of the intent, read
   through `intent_kpis`, or of the task, through `kpis`). One rule creates the KPI with `task`, `intent`, `name`,
   `definition` and `target`. A KPI of a task given an intent by `set_kpi_intent` is a KPI of that intent: its name is
   taken there.
6. The grants. Every grant loses the removed actions.

### What the store does not check
- `set_kpi_intent` reads the `task` of the KPI it moves and of the intent's KPIs of the same name: it is refused
  `criterion_not_evaluable` for a KPI without a task, and for a KPI of a task when the intent holds a KPI of the same
  name without a task. Nothing is written; the KPI of an intent keeps the intent `define_kpi` gave it.
- A KPI written before this version has a task, and on the host no task was written since the generation before.
- `define_kpi` with `task` does not read the KPIs of an intent: a KPI of a task may share its name with a KPI of an
  intent until `set_kpi_intent` moves it there.

### The check of use
`ci/check-schema-use.py` reads `ontology/work.schema.json` and looks, for every action type and every view, for its name
as a whole word (an underscore is part of a word), and for an action also its generated type name (the name in
CamelCase, as `ont schema gen` makes it for `crates/ap/build.rs`), in the files under `crates/ap/src`, `content`,
`deploy` and `scripts` and in `ontology/migrate`. It prints `unused action <name>` or `unused view <name>` for each name
it does not find and exits 1 when there is one. It takes no list of exceptions: an action a Lead applies by hand is
named in `content/runtime-references/ONTOLOGY-USE.md`. The tests, the rehearsal, the evaluations and this file are not
read: a name used only there is unused.

The same script checks the consumers of the schema: the frames of the stages and every file under `content`, `evals`
and `specs`. A name counts there only in a form tied to the Ontology, never as a bare word: `ap fn <name>` or
`ont fn <name>` (a function); a JSON member `"action_type"` or `"object_type"` whose value is a string of the name form
(an action or an object type; the member `"type"` is not read); and, only under `specs`, a backticked name or a list of
them right after `action`, `function`, `type`, `action type` or `object type`, or a backticked name right before one of
these words (value, link and interface types are not read). A kind is checked only when the schema has its member
(`action_types`, `object_types`, `functions`). Each use the schema lacks prints `missing <kind> <path>:<line> <name>`,
so a change that removes or renames a member names each file that still uses it. A name a file keeps for a part that
left is one line `<kind> <name> <reason>` of `ci/schema-use-allow.txt`; a malformed or repeated line prints
`bad_allow`, and an entry the schema holds again or no file uses prints `stale_allow <kind> <name>`, so the list
cannot grow silently.

### The migration and the rehearsal
`ontology/migrate` knows version 26; its step is empty. `HIGHEST = 26`; `26 27` is a pair it does not know (exit 2);
the pairs refused on the version 10 part of the rehearsal are (9, 27), (10, 10) and (10, 9), the walk of versions 22
and 23 refuses 23 27, the walk of version 24 24 27 and the walk of version 25 25 27. The walk of version 25 runs on
version 25 installed from Git by the commit and digest above (it ran on the repository's file before); every walk
before it already ran on a version pinned in Git, so none of them applies a removed action on the repository's file.

The rehearsal then installs the repository's file over the objects the walk of version 25 made: every object reads the
same, the 16 views that stay read the same but for their version, the four removed views are `unavailable` and each
removed action is `unknown_action`; the schema differs from version 25 only by points 1 to 6 (the changed names of
each section are compared, `merge_unit` is that of version 25 but for the message, `kpi` that of version 25 but for
`task`'s `required`, and each grant is that of version 25 less the removed actions); `ont describe` names version 26;
`ont_describe` and `ont_action_list` stay within 262,144 bytes and both are smaller than version 25's measured in the
same run (the line `v26_mcp_bytes=` was 227,324 and 122,101 when this section was written, against 242,806 and
138,844 for version 25); `ontology/migrate` runs 25 26 and 24 26 (exit 0, the store unchanged) and 26 27 (exit 2).

The walk of version 26, each refusal before the action it guards: `define_kpi` is refused `home_required` (neither
`intent` nor `task`, and both), `unknown_intent` and `unknown_task`, and applies with `intent` (the KPI has the intent
and no task); it is refused `duplicate_kpi` for the same name in the same intent, and applies for that name in another
intent; with `task` it applies, is refused `duplicate_kpi` for the same name of the same task, and a KPI of that task
given the intent by `set_kpi_intent` makes its name refused `duplicate_kpi` in that intent; `record_measurement` and
`set_kpi_target` apply on a KPI of an intent; `set_kpi_intent` is refused `criterion_not_evaluable` for a KPI of a task
whose name a KPI of the intent without a task holds, and for a KPI without a task. The last line of standard output of
the rehearsal is `v26 schema use: ok`.

## Version 27: the plan bound to what its review read
Version 26 remains pinned at
`7d9642de7afc56276d7e2b65d49e12f378b0e348:ontology/work.schema.json`,
sha256 `3d29e773cf69775d046643199abd63bd1dd30e8bc884916756d68dfd6d5bdbd2`.
Version 27 binds a plan review to the blocks of the plan and the design record it read, and closes a lesson with what
prevents it. Every value type, object type, link type, action type, view, source, function and grant not named below
reads as on version 26 in canonical JSON. The point of the version: until now a plan review counted for a unit when it
started after the unit was added, so a write set or a dependency changed after that review was built unreviewed, and
the design record a plan follows was named nowhere in the store. `ENGINE-PIN` is unchanged.

1. The optional properties: of `unit`, `plan_digest` and `plan_reviewed` (`sha256_hex`): the digest of the unit's block
   of the plan as `add_unit` or `amend_unit` left it, and the one an accepting plan review read; of `intent`, `design`
   (string, 300 bytes: the absolute path of the design record) and `plan_design` (`sha256_hex`: the digest of the
   record's bytes an accepting plan review read); of `finding`, `prevented_by` (string, 300 bytes). No link type is
   added.
2. `add_unit` and `amend_unit` take the optional parameter `plan_digest` and set it; absent, `amend_unit` keeps the
   stored value.
3. `name_design` (`intent`, `design`): criteria `intent_closed` (as `amend_intent`) and `design_empty`; the rule sets
   `design` and leaves `status`, `amended_at`, `confirmed_by`, `confirmed_delegated` and `plan_design`. There is no
   removal: another path replaces the design, and a path with the same bytes keeps its mark.
4. `mark_plan_reviewed` (`unit`, `review`, `digest`) sets the unit's `plan_reviewed`; `mark_design_reviewed` (`intent`,
   `review`, `digest`) sets the intent's `plan_design`. Each takes its object in any state and changes nothing else.
   Criteria: `review_not_accepting` (the review exists, is of kind `plan`, is `closed` and has the verdict `accept`)
   and `review_of_another_intent` (the review's `intent` is the unit's `intent`, or the intent).
5. `ready_unit`, criterion `plan_not_reviewed`, keeps its code and its place: for a unit of the lane `objective` with an
   intent, a unit with `plan_digest` passes only when `plan_reviewed` is present and equal to it; a unit without
   `plan_digest` keeps the rule of version 26 (a plan review of the intent, started after the unit was added, closed
   `accept`). Its message serves both.
6. `close_finding` takes the optional parameter `prevented_by` (`nonempty_text`, 300 bytes: `""` is
   `invalid_parameter`) and sets it; its last criterion `lesson_needs_prevention` refuses a finding of kind `lesson`
   without it. Its description gives the three forms: `"unit:<key>"` (a refusal or a check that unit delivered),
   `"eval:<suite>/<case>"` (a case of a suite under `evals/`) and `"text:<path>#<section>"` (a sentence of an
   instruction file, for a lesson nothing can check).
7. The grants. `lead` gains the three new actions; no other grant changes (`specs/ap/roles.md` R2).

### What the store does not check
- That a `digest` of a mark is the digest of anything: `ap unit review` computes it from the text the reviewer read
  (`specs/ap/unit-review.md` R25); a mark applied by hand stores what its caller says.
- That `design` names a file, or an absolute path: `ap intent` checks the form (`specs/ap/intent.md` R25), and the store
  keeps any string of 1 to 300 bytes.
- That `plan_digest` is the digest of the unit's block: `ap` is the one writer of a unit's page; an `amend_unit` applied
  by hand without it keeps the stored digest, so its next mark is lost only when `ap` amends the plan again.
- The form of `prevented_by`: the three forms are the description's, not a pattern.
- A unit stored before this version has no `plan_digest` and keeps the rule of version 26 until an amendment of a field
  of its block gives it one: nothing is migrated.

### The migration and the rehearsal
`ontology/migrate` knows version 27; its step is empty. `HIGHEST = 27`; `27 28` is a pair it does not know (exit 2);
the pairs refused on the version 10 part of the rehearsal are (9, 28), (10, 10) and (10, 9), the walk of versions 22
and 23 refuses 23 28, the walk of version 24 24 28, the walk of version 25 25 28 and the walk of version 26 26 28. The
walk of version 26 runs on version 26 installed from Git by the commit and digest above (it ran on the repository's
file before).

The rehearsal then installs the repository's file over the objects the walk of version 26 made: every object reads the
same and the 16 views read the same but for their version; the schema differs from version 26 only by points 1 to 7
(the changed names of each section are compared, `add_unit` and `amend_unit` are those of version 26 but for
`plan_digest`, `ready_unit` that of version 26 but for `plan_not_reviewed`, `close_finding` that of version 26 but for
its description, `prevented_by` and `lesson_needs_prevention`, and each grant is that of version 26, `lead`'s with the
three actions); `ont describe` names version 27; `ont_describe` and `ont_action_list` stay within 262,144 bytes (the
line `v27_mcp_bytes=` was 233,311 and 127,296 when this section was written, against 227,324 and 122,101 for version
26); `ontology/migrate` runs 26 27 and 25 27 (exit 0, the store unchanged) and 27 28 (exit 2).

The walk of version 27, each refusal before the action it guards: a unit added with `plan_digest` is refused
`plan_not_reviewed` although an accepting plan review of its intent started after it was added; `mark_plan_reviewed` is
refused `review_not_accepting` for a running plan review and one closed `repair`, `review_not_accepting` and
`review_of_another_intent` for a review of kind `page`, and `review_of_another_intent` for an accepted plan review of
another intent; a mark of another digest applies and `ready_unit` is still refused; the mark of the unit's digest
changes `plan_reviewed` alone and `ready_unit` applies; `amend_unit` without `plan_digest` keeps the digest and the
mark, and the unit is made ready again; `amend_unit` with another `plan_digest` returns it to draft and `ready_unit` is
refused until the next mark; a merged unit takes a mark and keeps its state; a unit without `plan_digest` is refused
before and made ready after a plan review that started after it was added; `name_design` is refused `intent_closed` (a
retired intent) and `design_empty`, and applies on a confirmed intent, which keeps every other field; another path
replaces it; `mark_design_reviewed` is refused as `mark_plan_reviewed` is and applies, the intent still confirmed; a
design named again keeps `plan_design`; `mark_plan_reviewed` under `dispatch` and `name_design` under `watch` are
`not_granted`; `close_finding` of a lesson is refused `lesson_needs_prevention` without `prevented_by`,
`invalid_parameter` with `""`, and applies with `unit:<key>`; a note closes without it, also under `measure`. The last
line of standard output of the rehearsal is `v27 plan bound: ok`.

## Version 28: the renamed checkout
Version 27 remains pinned at
`04ee17d1045f9f3d60871d0bd5e211ddbf9718a4:ontology/work.schema.json`,
sha256 `52d4fcae56e4f30084c0b407bb1ca03a9b1181c2b475ee536a2360802d9024da`.
Version 28 follows the regroup of the repositories: `park-kyungchan/agent-platform` is `park-kyungchan/lifecycle-platform`,
and its checkout on the host moves from `/home/palantirkc/platforms/agent-platform` to
`/home/palantirkc/platforms/lifecycle-platform` (`deploy/README.md`, "The regroup cutover"). Every value type, object type,
link type, action type, view, function and grant reads as on version 27 in canonical JSON, but for the points below.
`ENGINE-PIN` is unchanged. The host paths `/etc/agent-platform`, `/var/lib/agent-platform` and the store's own directory
keep their names: every other source of the schema is unchanged.

1. The source `instructions`: its three paths under the checkout (`content/AGENTS.md`, `content/runtime-references/*.md`,
   `content/skills/*/SKILL.md`) begin with `/home/palantirkc/platforms/lifecycle-platform/content/`; its three paths under
   `/root/.agents/` stay.
2. `instruction_file`: the `replace_prefix` of the property `source_copy` maps `/root/.agents/` to
   `/home/palantirkc/platforms/lifecycle-platform/content/`, and the descriptions of the type and of `source_copy` name
   `lifecycle-platform/content`.

### What the store does not check
- That the checkout exists: until the cutover moves it, an index run of `instructions` lists no file under the new
  paths, and an installed file's `source_copy` names a key the store does not hold yet. The source is read again by the
  next index run after the move.
- The repository a stored record names: a unit, a review or an install attempt stored under `park-kyungchan/agent-platform`
  keeps that value. `ap` reads an old name as its new one where it maps a repository to a clone, a stage token or a review
  (`specs/ap/unit.md` R55); nothing is migrated, and `ap deliver`'s attempt names the repository its accepting review
  names, so `start_install`'s `review_not_accepting`, unchanged, compares two equal values.

### The migration and the rehearsal
`ontology/migrate` knows version 28; its step is empty. `HIGHEST = 28`; `28 29` is a pair it does not know (exit 2); the
pairs refused on the version 10 part of the rehearsal are (9, 29), (10, 10) and (10, 9), the walk of versions 22 and 23
refuses 23 29, the walk of version 24 24 29, the walk of version 25 25 29, the walk of version 26 26 29 and the walk of
version 27 27 29. The walk of version 27 runs on version 27 installed from Git by the commit and digest above (it ran on
the repository's file before).

The rehearsal then installs the repository's file over the objects the walk of version 27 made: every object reads the
same and the 16 views read the same but for their version; the schema differs from version 27 only by points 1 and 2
(read back with `lifecycle-platform/content` as `agent-platform/content`, version 28 is version 27 but for its version, and
the seven strings that name the checkout are exactly those of version 27); `ont describe` names version 28; `ont_describe`
and `ont_action_list` stay within 262,144 bytes (the line `v28_mcp_bytes=`); `ontology/migrate` runs 27 28 and 26 28
(exit 0, the store unchanged) and 28 29 (exit 2). The last line of standard output of the rehearsal is
`v28 renamed checkout: ok`.

## Version 29: atomic schema slimming and v4 primitives
Version 28 remains pinned at
`70797e81cdaffa23e5b6af0879724f4e62225613:ontology/work.schema.json`.
Version 29 performs the atomic Tier B/C slimming of `work` (reducing live `ont describe` with `academy_memory@1` well
under 180,000 bytes, >80 KB headroom under the 262,144-byte MCP limit) and adds v4 workflow primitives:

1. **Retired 20 object types** (11 legacy v1–v2: `worker_run`, `decision`, `item`, `objective`, `task`, `thread`, `plan`,
   `packet`, `report`, `board`, `memory_record`; 7 telemetry/index: `host_sample`, `check`, `clause`, `section`, `component`,
   `case`, `instruction_file`; 2 KPI: `kpi`, `measurement`), 36 link types, 10 sources (retaining `installed_binaries` for
   `installed_artifact`, which is referenced by historical `install` rows), 2 redundant views (`active_holds`, `reviews`),
   5 functions (`route`, `clause`, `capacity`, `gate`, `api_spend`), 9 actions (`define_kpi`, `record_measurement`,
   `set_kpi_target`, `set_kpi_intent`, `start_review`, `close_review`, `observe_host`, `observe_account`, `state_allowance`),
   13 unused value types, and 2 roles (`api`, `route`).
2. **`complete_unit` action** (Lead-only): closes non-repository units or `effect` units without `merged_commit` from
   `ready|running|accepted|stopped` directly to `done` with `evidence` and `ended_at`.
3. **5-Stage SDD intent support**: optional `intent.entry_mode` (`requirements_first` | `design_first`), optional
   `intent.clarify_rounds` (`array<struct{index,round,focus}>`) paired with `clarify_intent` (repeatable multi-round
   clarification without resetting `status`, up to 25 questions), and `amend_intent_metadata` (updating `directory`,
   `entry_mode`, `notes`, `design`, `clarify_rounds` without resetting `confirmed` to `draft`).
4. **Polyglot `unit_kind`**: adds `"python"` alongside `rust`, `typescript`, `script`, `schema`, `instructions`, `removal`,
   `config`, `import`.
5. **Engine compatibility**: `engine/specs/ont/action.md#R117` drops retired property keys during `modify_object` /
   `set_reference` so pre-existing objects modified after `work@29` upgrade remain valid.

`ontology/migrate` knows version 29 (`HIGHEST = 29`; its step is empty; `29 30` exits 2). The last line of standard output
of the rehearsal is `v29 atomic slim: ok`.

## Version 33: owner words, waste measures and relevels
Version 32 remains pinned at
`60529f423d4d2ed16a210e3981ee15a48f64ad86:ontology/work.schema.json`,
sha256 `eb3bb8a8a0fb2c62479355147fff0b97f9775a7989aa48f20417f8de1ca56770`.
Version 33 implements wave 2 of the lifecycle Ontology (`docs/designs/lifecycle-ontology-wave-2.md`, rows G, W and L):
owner words gating High and irreversible acts, object properties and SQL functions for waste and relevel measures, and
broadened read-function grants. Every value type, object type, link type, action type, view, source, function and grant
not named below reads as on version 32 in canonical JSON.

1. **Value types**: `act_class` (`key_custody`, `deletion`, `hold_lift`, `secret_removal`, `bypass_merge`,
   `host_install`), `owner_word_status` (`granted`, `used`, `revoked`) and `model_family` (`anthropic`, `google`,
   `openai`).
2. **Object type `owner_word`** (primary key from `$action_id`, owner `ontology`, title `act_class`): ties one verified,
   current `request` to one named act (`act_class`, optional `hold`, `target`, `artifact`, required `status`,
   `granted_at`, optional `used_at`, `revoke_reason`).
3. **Added and updated properties**: `hold.lifted_at` (`utc_time`, optional) and `hold.lift_word` (`ref: owner_word`,
   optional); `install.owner_word` (`ref: owner_word`, optional); `run.duration_seconds` (`integer`, optional) and
   `run.end_state` (`string`, 40 bytes, optional); `unit.merged_at` (`utc_time`, optional); `review.runtime` (`string`,
   40 bytes, optional), `review.family` (`model_family`, optional), `review.author_run` (`ref: run`, optional) and
   `review.author_family` (`model_family`, optional); `check_run.exit_code` becomes optional (`required: false`), and
   `check_run` gains optional `reason` (100 bytes) and `reported_by` (40 bytes).
4. **Link types**: `owner_word_request` (`request_owner_words`), `owner_word_hold` (`hold_owner_words`),
   `owner_word_artifact` (`artifact_owner_words`), `hold_lift_word` (`word_lifted_holds`), `install_owner_word`
   (`word_installs`) and `review_author_run` (`run_reviews`).
5. **Action types**:
   - `grant_owner_word(request, act_class, hold?, target?, artifact?)` (Lead-only): creates a `granted` `owner_word`
     after criteria `not_the_lead`, `request_unknown`, `unknown_artifact`, `words_unverified` (`words_verified` true and
     `record` present), `request_not_current`, `request_kind` (`order`, `decision`, `answer`), `word_given_already` (no
     non-revoked word linked to the request), `act_unnamed` (exactly one target form matching `act_class`),
     `hold_not_active` and `word_before_hold` (`said_at >= set_at`).
   - `revoke_owner_word(owner_word, reason)` (Lead-only): sets a granted word with no linked install to `revoked`
     (`not_the_lead`, `word_not_granted`).
   - `use_owner_word(owner_word, act_class, target)` (Lead-only): marks a granted off-store word `used` (`not_the_lead`,
     `word_not_granted`, `word_other_act`, `in_store_act`, `word_other_target`).
   - `lift_hold`: adds required parameter `owner_word`, criteria `word_not_granted`, `word_other_act`, `word_other_hold`,
     sets `hold.lift_word` and `hold.lifted_at`, and marks the word `used` with `used_at`.
   - `start_install`: adds optional parameter `owner_word`, criterion `install_needs_word` (role `deliver` passes without
     a word; any other role needs a granted `host_install` word for `$target` not yet linked by `word_installs`), and
     sets `install.owner_word`.
   - `supersede_request`: adds criterion `request_grounds_word` (refuses superseding a request linked to a non-revoked
     `owner_word`).
   - `record_session`: adds optional `end_state` and `duration_seconds`; `close_run` adds optional `duration_seconds`;
     `merge_unit` sets `unit.merged_at` to `$now`; `start_unit_review` adds optional `runtime`, `family`, `author_run`,
     `author_family`; `record_check_run` makes `exit_code` optional, requires `ended_at`, adds optional `reason` and
     `reported_by`, and adds criterion `unknown_host`.
6. **SQL functions**: `sql_waste(since, until, intent?)` (`run_minutes`, `reviews_by_family`, `checks_by_host`),
   `sql_owner_words(since, until)` (`words`, `holds_lifted`, `installs_by_word`) and `sql_relevels(since, until)`
   (`merged_units`, `packet_reviews`, `carried_reviews`).
7. **Grants**: `owner_word` is added to `read` and `derive` wherever `check_run` appears; `lead` gains
   `grant_owner_word`, `revoke_owner_word`, `use_owner_word` and the three new SQL functions; `dispatch`, `deliver`,
   `watch` and `measure` gain `share` and `cost`; `measure` gains `record_check_run`, `sql_waste` and `sql_relevels`
   (`specs/ap/roles.md` R2).

### What the store does not check
- `request.words_verified`, `request.record` and the claimed role are caller claims: the store does not re-read the
  session record line or prevent recording one line twice, and an agent claiming role `deliver` bypasses
  `install_needs_word`. Re-reading each word's record line is audited outside this version.
- Off-store acts (`key_custody`, `deletion`, `secret_removal`, `bypass_merge`, hand installs of unindexed files):
  `use_owner_word` checks the word, not the off-store act itself; an act performed without `use_owner_word` leaves no
  store object.
- That `duration_seconds` or `end_state` matches a stage record, or that `family` and `author_family` match a model name
  beyond the `model_family` enum.
- Objects written before version 33 carry no `lift_word`, `lifted_at`, `duration_seconds`, `end_state`, `family`,
  `author_family` or `merged_at`; `sql_owner_words` falls back to `hold.set_at` and `sql_relevels` falls back to
  `unit.ended_at`.

### The migration and the rehearsal
Migration: none. `ontology/migrate` knows version 33 with an empty step (`HIGHEST = 33`, `33: empty_step`), so delivery
migrating from 32 to 33 answers ok with zero carried rows and `33 34` exits 2 (`unknown_pair`).
`ontology/rehearsal.sh` installs `work@33`, records its check run with `ended_at`, lifts its hold through
`grant_owner_word` on a verified request with `record` and `said_at` after `set_at`, and checks `sql_owner_words`,
`sql_waste` and `sql_relevels`. The last line of standard output of the rehearsal is `v33 ont-sql rehearsal: ok`.

## Version 34: the merge train and CI/CD life cycle
Version 33 remains pinned at
`787ee802371994eab18d34aca2f1185cdb0e541e:ontology/work.schema.json`,
sha256 `56ea63e4214ab26084f312a7875d8555e375c751ca668a3a2d836f589b51e872`.
Version 34 implements the merge and CI/CD life cycle (`docs/designs/cicd-merge-lifecycle.md`, candidate
`docs/designs/cicd-merge-lifecycle/make_v34.py`): a shared `trunk` object per protected branch, `merge` attempts that
record requests, starts, landing permits, closes, refusals, withdrawals and installs, hosting-service check properties
on `check_run`, SQL flow and overlap functions, the `merge_queue` view, and the `train` role. Every value type, object
type, link type, action type, view, source, function and grant not named below reads as on version 33 in canonical JSON.

1. **Value types**: `merge_status` (`queued`, `started`, `closed`), `merge_mode` (`up_to_date`, `machine_merge`) and
   `merge_outcome` (`pending`, `landed`, `conflict`, `check_failed`, `head_moved`, `review_missing`, `base_moved`,
   `needs_approval`, `held`, `withdrawn`, `failed`).
2. **Object types**:
   - `trunk` (primary key from `/native_key`, owner `ontology`, implements `subject`, title `repository`): the protected
     branch of one repository (`repository`, `branch`, `tip`, optional `active_merge`, `declared_at`).
   - `merge` (primary key from `$action_id`, owner `ontology`, title `repository`): one attempt to land one reviewed
     head of a pull request (`trunk`, `repository`, `pull_request`, `head`, `review`, `head_branch`, optional `detail`,
     `unit`, `intent`, `requested_by`, optional `approved_by`, `approval_reason`, `status`, `queued_at`, optional
     `mode`, `base`, `candidate`, `candidate_tree`, `relevels`, `permitted_at`, `overlap_files`, `overlap_guarded`,
     `queued_seconds`, `started_at`, `check_conclusion`, `check_seconds`, `outcome` starting `pending`, optional
     `merged_commit`, `landing_seconds`, `closed_at`, `install`, `install_seconds`, `installed_at`).
3. **Added properties on `check_run`**: optional `repository`, `head`, `event`, `external_id`, `conclusion`,
   `queued_seconds`, `pull_request` and `run_kind` (`run` or `job`).
4. **Link types**: `merge_trunk` (`trunk_merges`), `trunk_active_merge` (`active_on_trunks`), `merge_review`
   (`review_merges`), `merge_for_unit` (`unit_merge_requests`) and `merge_install` (`install_merges`).
5. **Action types**:
   - `declare_trunk(trunk, repository, branch, tip)` (Lead-only): declares a trunk once (`trunk_exists`).
   - `request_merge(trunk, repository, pull_request, head, review, unit?, intent?, head_branch, requested_by, approved_by?, approval_reason?)`:
     creates a `queued` `merge` with `outcome` `pending` after criteria `unknown_trunk`, `review_not_accepting`,
     `review_same_family`, `held`, `unit_held`, `approval_not_the_leads`, `already_landed`, `not_approved`,
     `head_not_reviewed`, `unit_intent_required`, `merge_open` and `unit_not_accepted`.
   - `start_merge(merge, trunk, review, unit?, intent?, mode, base, candidate, candidate_tree, overlap_files, overlap_guarded, relevels, queued_seconds)`:
     starts the oldest queued merge and writes `trunk.active_merge` (`not_the_train`, `trunk_differs`,
     `merge_not_queued`, `parameters_differ`, `review_not_accepting`, `unit_held`, `unit_not_accepted`, `trunk_busy`,
     `base_moved`, `not_first`, `overlap_needs_approval`, `held`).
   - `permit_landing(merge, trunk, review, unit?, intent?)`: records `permitted_at` immediately before landing
     (`not_the_train`, `trunk_differs`, `merge_not_started`, `parameters_differ`, `review_not_accepting`, `held`,
     `unit_held`, `unit_not_accepted`).
   - `close_merge(merge, trunk, outcome, merged_commit?, check_conclusion?, check_seconds?, landing_seconds, detail?)`:
     closes a started merge, clears `trunk.active_merge` and updates `trunk.tip` on `landed` (`not_the_train`,
     `trunk_differs`, `merge_not_started`, `outcome_not_a_close`, `landed_not_permitted`, `landed_needs_check`,
     `landed_not_the_candidate`, `landed_needs_commit`).
   - `refuse_merge(merge, outcome, overlap_files?, overlap_guarded?, detail?)`: closes a queued merge the train cannot
     start (`not_the_train`, `merge_not_queued`, `outcome_not_a_refusal`).
   - `withdraw_merge(merge, requested_by)`: closes a queued merge as `withdrawn` (`merge_not_queued`,
     `not_the_requester`).
   - `sync_trunk(trunk, tip)`: records a branch tip moved outside the train while no merge holds the trunk
     (`not_the_train`, `unknown_trunk`, `trunk_busy`).
   - `mark_merge_installed(merge, install?, install_seconds)`: marks a landed merge installed (`merge_not_landed`,
     `install_not_closed`).
   - `record_check_run`: gains the eight optional hosting-service parameters (`repository`, `head`, `event`,
     `external_id`, `conclusion`, `queued_seconds`, `pull_request`, `run_kind`).
6. **SQL functions and views**:
   - Functions: `sql_merge_queue()`, `sql_merge_flow(since, until, repository?)`, `sql_ci_flow(since, until, repository?)`
     and `sql_write_set_overlap()`.
   - Updated `sql_waste`: filters `coalesce(c.run_kind, 'run') = 'run'` so a hosting-service workflow run is counted once
     and its `job` rows are not double-counted.
   - View: `merge_queue` (queued and started merges ordered by `queued_at` ascending).
7. **Grants**: `merge` and `trunk` are added to `read` and `derive` wherever `install` appears; `lead` keeps every
   action and function; `dispatch` gains `request_merge`, `withdraw_merge`, `sql_merge_queue` and
   `sql_write_set_overlap`; `deliver` gains `mark_merge_installed`; `watch` gains `sql_merge_queue` and
   `sql_write_set_overlap`; `measure` gains `sql_ci_flow`, `sql_merge_flow` and `sql_merge_queue`; new role `train`
   (after `measure`, before stage roles, also admitted for `uid:0` in `deploy/roles.json`) holds actions `close_merge`,
   `merge_unit`, `open_finding`, `permit_landing`, `refuse_merge`, `start_merge`, `sync_trunk` and functions
   `sql_merge_flow`, `sql_merge_queue` (`specs/ap/roles.md` R2).

### What the store does not check
- That `tip`, `candidate`, `candidate_tree`, `merged_commit` or `check_conclusion` match the hosting service: the merge
  train reads the real branch and builds deterministic candidates (`specs/ap/merge.md`), and GitHub branch rulesets
  enforce the required checks independently.
- Role isolation among root callers: `train` is a claimed role against `deploy/roles.json`, guarding against mistakes
  rather than isolating root processes.
- `mark_merge_installed` without an `install` object (used for repositories `ap deliver` only checks out) trusts the
  caller's `install_seconds`.

### The migration and the rehearsal
Migration: none (`ont schema plan` from version 33 is non-breaking with 0 uncovered changes). `ontology/migrate` knows
version 34 with an empty step (`HIGHEST = 34`, `34: empty_step`), so delivery migrating from 33 to 34 answers ok with
zero carried rows and `34 35` exits 2 (`unknown_pair`).
`ontology/rehearsal.sh` installs `work@34`, declares a trunk, requests, starts, permits, closes (`landed`) and marks
installed one merge, checks `merge_queue`, `sql_merge_queue`, `sql_merge_flow`, `sql_ci_flow`, `sql_write_set_overlap`
and `sql_waste` with `run_kind`. The last line of standard output of the rehearsal is `v34 ont-sql rehearsal: ok`.

## Version 35: role-less work functions
Version 34 remains pinned at
`118f7e09c7d0d04b1cc7c3f487f643bfcd67f978:ontology/work.schema.json`,
sha256 `323c8371ee4e88023131766ab8fda79b689f17360d0d80ecc78281839d6bf070`.
Version 35 grants every function of the `work` domain that `lead` holds on the role-less grant `grants[0]` so callers
can invoke `work`-domain functions without setting `ONT_ROLE`. Every value type, object type, link type, action type,
view, source, function and role-named grant reads as on version 34 in canonical JSON; only `version` (`35`) and
`grants[0].functions` change.

1. **Grants**: `grants[0]` (principal `agent`, no `role`, `scope` `{}`, `actions` `[]`) gains all 21 sorted functions
   of the `work` domain (`cost`, `flow`, `horizon`, `share`, `sql_check_host`, `sql_ci_flow`, `sql_cost_by_role`,
   `sql_merge_clearance`, `sql_merge_flow`, `sql_merge_queue`, `sql_open_sessions`, `sql_owner_words`,
   `sql_release_plans`, `sql_relevels`, `sql_route_model`, `sql_stop_disposition`, `sql_unit_trace`,
   `sql_units_owing_use`, `sql_waste`, `sql_work_brief`, `sql_write_set_overlap`, `specs/ap/roles.md` R1).
2. **Scope and boundaries**: SQL functions continue checking their view reads against the applying grants (engine
   `fn.md` R40), and `grants[0]` already holds `read` on every `work` object type, so no new data becomes readable.
   Because a grant without `role` applies to every call (`action.md` R114, `schema-language.md` R29), stage roles
   inherit these read-only function grants too (intended; stages still apply no actions and remain isolated by their
   view and door). The `academy_memory` domain is unchanged and stays role-checked (`ONT_ROLE=academy`).

### What the store does not check
- Role isolation among root callers: `grants[0]` covers read-only `work` functions only; actions remain role-checked
  against `deploy/roles.json`, and `academy_memory` keeps its own schema grants.

### The migration and the rehearsal
Migration: none (`ont schema plan` from version 34 is non-breaking with 0 uncovered changes). `ontology/migrate` knows
version 35 with an empty step (`HIGHEST = 35`, `35: empty_step`), so delivery migrating from 34 to 35 answers ok with
zero carried rows and `35 36` exits 2 (`unknown_pair`).
`ontology/rehearsal.sh` installs `work@35`, verifies `printf '{}' | ont fn sql_work_brief` and other `work` functions
answer without `ONT_ROLE` (and under a stage role), and confirms `action apply` without a role is still refused
`not_granted`. The last line of standard output of the rehearsal is `v35 ont-sql rehearsal: ok`.

## Version 36: `carry_review` copies merge fields
Version 35 remains pinned at
`d08487c87080750432ff966c8b30237b05a2d45d:ontology/work.schema.json`,
sha256 `7c59fb8de5f3aa9bb7ee8dadabf0a61a42c04e000ec86ea2df956cfe6431c342`.
Version 36 changes one rule (`carry_review.rules[0].set`) and the version number (`36`); every value type, object type,
link type, view, source, function, grant, and every other action type (as well as `carry_review`'s parameters and
`submission_criteria`) reads as on version 35 in canonical JSON.

1. **`carry_review`**: `rules[0].set` adds plain copies of five optional properties from `$review` alongside `model`,
   `effort`, `prompt`, `prompt_sha256`, `repository`, `unit`, `report` and `report_sha256`:
   `pull_request` (`$review.pull_request`), `family` (`$review.family`), `author_family` (`$review.author_family`),
   `runtime` (`$review.runtime`) and `author_run` (`$review.author_run`).
2. **Merge train compatibility and refusal behavior**: because the carried review now carries `pull_request`, `family`
   and `author_family`, `ap merge request` finds it as the head's closed accepting packet review of the pull request,
   and `request_merge`'s `review_not_accepting` and `review_same_family` criteria hold as they do for the review carried
   (`specs/ap/merge.md` R2). When `$review` lacks any of the five copied properties, the engine refuses `carry_review`
   with `rule_value_unavailable` (naming `parameter: "review"` and the missing `property`): `ap unit run` falls back to
   a verifier round (`specs/ap/unit-run.md` R37), and `ap review start` returns `store_refused` (`specs/ap/review.md` R4).

### What the store does not check
- That `$review.family` and `$review.author_family` differ during `carry_review`: `carry_review` copies them verbatim,
  and `request_merge`'s `review_same_family` enforces cross-family separation when a merge is requested.
- That the unit's patch between the carried review's head and the new head is unchanged (`ap unit run` and
  `ap review start` enforce patch byte-equivalence before applying `carry_review`).

### The migration and the rehearsal
Migration: none (`ont schema plan` from version 35 is non-breaking with 0 uncovered changes). `ontology/migrate` knows
version 36 with an empty step (`HIGHEST = 36`, `36: empty_step`), so delivery migrating from 35 to 36 answers ok with
zero carried rows and `36 37` exits 2 (`unknown_pair`).
`ontology/rehearsal.sh` installs `work@36`, carries a complete accepting unit review via `carry_review`, verifies all
five copied fields on `ont get`, confirms `request_merge` succeeds with the carried review (passing
`review_not_accepting` and `review_same_family`), and verifies that omitting any one of the five fields on the source
review refuses `carry_review` with `rule_value_unavailable`. The last line of standard output of the rehearsal is
`v36 ont-sql rehearsal: ok`.

## Version 37: a same-family review admitted by the policy
Version 36 remains pinned at
`95242163941505701dd04a2495d47f64a16cd7bf:ontology/work.schema.json`,
sha256 `d4dfa86b3d957942976a5f4d6092fcb8f5b24b1f70471bd2063f93b89df4b6fd`.
Version 37 admits a review on the judged work's own model family when the policy admitted it at the start of the
look. Why: the user's word of 2026-12-11 (request `act-rq-9fe96dbbf330b4caa049c653eba752d7`) that a same-family review
is allowed while every other family reads under `quota_routing.min_remaining_percent`. The admission is decided once,
at the start of the look, and recorded on the review, so that a merge reads a fact of the review and not the quota of
its own moment (a quota reset between the look and the merge does not refuse a review admitted before it). Every
value type, link type, view, source, function, grant, every other object type and action type, and every other
criterion and rule reads as on version 36 in canonical JSON.

1. **`review.same_family_admitted`** (`boolean`, optional): the look ran on the judged work's own model family because,
   at its start, the policy admitted it (`routing.cross_family` false, or every other family under
   `quota_routing.min_remaining_percent`).
2. **`start_unit_review`**: the optional parameter `same_family_admitted` (`boolean`), set on the review as given and
   left unset when absent. `ap unit run` passes it for a unit's verifier look on the author's family
   (`specs/ap/unit-run.md` R19); a page look and `ap review start` pass nothing.
3. **`carry_review`**: the same optional parameter, set on the carried review as given (a rule value
   `$review.same_family_admitted` would refuse `rule_value_unavailable` for every review without it), guarded by the
   new criterion `carried_admission_not_on_review`, which refuses the parameter `true` unless the carried review holds
   it `true`. `ap unit run`'s carry (`specs/ap/unit-run.md` R37) passes `true` exactly when the carried review holds
   `true`, and nothing otherwise.
4. **`request_merge`**: the criterion `review_same_family` keeps its code, its message and its guard (`$review` exists,
   `family` and `author_family` present) and passes when the two families differ or the review holds
   `same_family_admitted` `true`. Its kept message reads "recorded and differ"; it is shown only on a refusal, where it
   still names what a review without the record needs. `request_merge` gains no parameter, `merge` no property.

### What the store does not check
- That the policy did admit the look: `same_family_admitted` is the caller's record (`ap unit run` reads the policy and
  the quota snapshot at the start of the look, `specs/ap/policy.md` R22). How `family` and `author_family` are recorded
  is unchanged.
- How to restore version 36's behaviour without a schema change: `ap` passes nothing, and every review then reads as
  on version 36.

### The migration and the rehearsal
Migration: none (`ont schema plan` from version 36 is non-breaking; its entries are `/action_types/carry_review`,
`/action_types/request_merge`, `/action_types/start_unit_review` and the added
`/object_types/review/properties/same_family_admitted`). `ontology/migrate` knows version 37 with an empty step
(`HIGHEST = 37`, `37: empty_step`), so delivery migrating from 36 to 37 answers ok with zero carried rows, changes no
existing object's values, and `37 38` exits 2 (`unknown_pair`).
`ontology/rehearsal.sh` installs `work@37` and holds, against the real engine: a same-family review without the
record, or with it `false`, is refused `review_same_family` by `request_merge`, and with it `true` is applied; a
cross-family review is applied with the record absent, `false` or `true`; a review whose `family` or `author_family`
is missing is refused `review_same_family` whatever the record; `carry_review` without the parameter is applied as on
version 36 (and the carried review then lacks the record); `carry_review` with the parameter `true` of a review
without it, or with it `false`, is refused `carried_admission_not_on_review`; with the parameter `true` of a review
that holds it `true` it is applied and the carried review passes `request_merge`. The last line of standard output of
the rehearsal is `v37 ont-sql rehearsal: ok`.

## Version 38: the write-set overlap reads drafts and names the states
Version 37 remains pinned at
`b6e061d19ff5a212a47d3ed93bd28ebdd5bb8013:ontology/work.schema.json`,
sha256 `4ff39643b12b66515e83148a29e43a1d0d5e3ad349bca1920c91c437569a33ea`.
Version 38 lets `sql_write_set_overlap` see a unit still in `draft`. Why: two units of different intents that were
meant to change the same file, one of them a draft after an amend and the other running, read `[]` in
`ap status --sql-brief` because the function read only `ready`, `running`, `accepted` and `stopped` units, so a Lead had
no row to order the pair by `depends_on`. Every value type, link type, view, source, grant, every other function,
object type and action type, criterion and rule reads as on version 37 in canonical JSON; only `version` (`38`) and
the function `sql_write_set_overlap` differ.

1. **`sql_write_set_overlap()`** keeps no parameter. It reads units in the states `draft`, `ready`, `running`,
   `accepted` and `stopped`; a unit with an empty write set joins no pattern and so is in no row. Its row gains two
   strings, `state` and `other_state`, the states of `unit` and `other_unit` (the unit with the smaller key is `unit`),
   so a Lead reads which of the pair is in flight. Pairs within one intent stay out, as does a pair of another
   repository. The function returns at most 50 rows, ordered by `unit`, `other_unit` and `pattern`; rows past 50 are not
   returned (`ap status --sql-brief` keeps the first pattern of each pair among them, `specs/ap/status.md` R58).

### What the store does not check
- That a pair is ordered: no action refuses `ready_unit` for a row of this function; the Lead orders the pair by
  `depends_on`.

### The migration and the rehearsal
Migration: none (`ont schema plan` from version 37 is non-breaking; its one entry is
`/functions/sql_write_set_overlap`). `ontology/migrate` knows version 38 with an empty step (`HIGHEST = 38`,
`38: empty_step`), so delivery migrating from 37 to 38 answers ok with zero carried rows, changes no existing object's
values, and `38 39` exits 2 (`unknown_pair`).
`ontology/rehearsal.sh` installs `work@38` and holds, against the real engine: two drafts of different intents that
share a pattern give a row whose `state` and `other_state` are `draft`, a third draft of the first intent gives no row
with its own intent's draft, and after one of the pair is made `ready` its row names `ready` and `draft`. The last line
of standard output of the rehearsal is `v38 ont-sql rehearsal: ok`.

## Version 39: a host's readings
Version 38 remains pinned at
`e92552c60aa1591e5c4396f47769d76b8b0f3d27:ontology/work.schema.json`,
sha256 `f2e9b945b217ce2d1608448b7d79101e0c2f5d2661cf9d527f47d9f2ef6c5fd3`.
Version 39 adds the action type `record_host_readings`, granted to `lead` and `dispatch`. Why: the host object of the
PC declares `cpus`, `load_x100`, `available_mb` and `observed_at` (`specs/ap/run.md` R76), but no action wrote them, so
placement had no reported state to read. Every value type, link type, view, source, function, object type, every
other action type and every other grant reads as on version 38 in canonical JSON; only `version` (`39`), the added
action type and the `actions` of the grants of `lead` and `dispatch` differ.

1. **`record_host_readings(host, node, machine, declared_at, cpus, load_x100, available_mb, observed_at)`**, all
   required: one `create_or_modify_object` of `host` that sets the eight members. The caller passes the declaration
   it read (`node`, `machine`, `declared_at`), so a host this action creates is declared as the caller read it.
   Criterion `declaration_changed` refuses when the host exists and its `node`, `machine` or `declared_at` differ from
   the parameters (a `declare_host` came between the read and the apply); criterion `older_reading` refuses when the
   host exists, holds an `observed_at`, and the parameter `observed_at` is strictly older. Both evaluate for a missing
   host: `all` stops at the false `exists`, and `present` guards a host without a reading (engine
   `specs/ont/action.md` R71, R77, R85). An equal `observed_at` is applied.

### What the store does not check
- That the readings are true: the store records what the caller's probe read.
- That a reading is fresh: a reader compares `observed_at` with its own clock (`specs/ap/run.md` R76).

### The migration and the rehearsal
Migration: none (`ont schema plan` from version 38 is non-breaking; its entries are the added
`/action_types/record_host_readings` and `/grants`). `ontology/migrate` knows version 39 with an empty step
(`HIGHEST = 39`, `39: empty_step`), so delivery migrating from 38 to 39 answers ok with zero carried rows, changes no
existing object's values, and `39 40` exits 2 (`unknown_pair`).
`ontology/rehearsal.sh` installs `work@39` and holds, against the real engine: `record_host_readings` claiming
`dispatch` creates a host it does not find with the parameters' declaration and readings, a strictly older
`observed_at` is refused `older_reading`, and a changed `machine` is refused `declaration_changed`. The last line of
standard output of the rehearsal is `v39 ont-sql rehearsal: ok`.

## Version 40: ready without looks of a change that will exist as a diff
Version 39 remains pinned at
`b832a04446881d1d4dee8ed6731e5126ae9bd964:ontology/work.schema.json`,
sha256 `338b471eceaf1231968adf2af48724ac5eec0f6fa475920d0382d236267cc10d`.
Version 40 changes only the submission criteria of `ready_unit`. Why: a unit with a repository is reviewed once, on
its diff, by the packet review that `accept_unit` asks (`head_not_reviewed`), and a look at its page before the change
exists repeated that review on a description (the user's acceptance of the schema change, 2026-12-14). Every value type,
link type, view, source, function, object type, every other action type and every grant reads as on version 39 in
canonical JSON; only `version` (`40`) and the two criteria below differ.

1. **`plan_not_reviewed` is removed.** No plan review is asked of a unit to be made ready. `plan_digest` and
   `plan_reviewed` stay stored and `mark_plan_reviewed` still writes them; the design record's review
   (`design_not_reviewed`, judged by `ap`, `specs/ap/unit.md` R53) is unchanged.
2. **`page_not_reviewed` is narrowed** to a unit without a repository: its `all` gains `{"none": [{"present":
   "$unit.repository"}]}` after `exists`. A unit without a repository has no diff and no packet review and ends by
   `complete_unit`, so its page is the whole change and keeps its look; a unit with a repository is no longer refused
   for want of one. Its code, message, place and the rest of its condition are as on version 39.

### What the store does not check
- That a unit with a repository is reviewed: `accept_unit`'s `head_not_reviewed` asks a closed accepting packet review
  of the head before a merge, as before.

### The migration and the rehearsal
Migration: none (`ont schema plan` from version 39 is non-breaking: a criterion removed and one narrowed touch no
head). `ontology/migrate` knows version 40 with an empty step (`HIGHEST = 40`, `40: empty_step`), so delivery migrating
from 39 to 40 answers ok with zero carried rows, changes no existing object's values, and `40 41` exits 2
(`unknown_pair`). The old binary with the new schema still refuses a contract unit without a page review by its own
check (stricter); the new binary with the old schema is refused by the store (stricter): no window of the delivery admits
more than the end state.
`ontology/rehearsal.sh` installs `work@40` and holds, against the real engine: a contract unit of an intent with no
plan review, with a repository and no page review, is made ready; a contract unit without a repository and no page
review is refused `page_not_reviewed`. The last line of standard output of the rehearsal is `v40 ont-sql rehearsal: ok`.

## Version 41: owed uses of open intents only
Version 40 remains pinned at
`13ba44d0a610aed88257e4181b4c1c76432e7de8:ontology/work.schema.json`,
sha256 `7b3e2e06b2663369e8cd4ead5031d6aac7f80460cb7992a0e26a72b4b3274486`.
Version 41 changes only the function `sql_units_owing_use`. Why: an owed use of an intent that is met or retired is
closed by rule, not by a run, so a reader of owed uses asked for the open ones and filtered the rest by hand. Every
value type, link type, view, source, object type, action type, grant and every other function reads as on version 40
in canonical JSON; only `version` (`41`) and the function's `sql` and `description` differ.

1. **`sql_units_owing_use` leaves out a unit whose intent is met or retired.** A merged unit with a required `use`
   and no `used_at` is listed unless an `intent` object whose key is the unit's `intent` reference has the status
   `met` or `retired` (`NOT EXISTS` over `object_intent`). A unit without an intent, or whose intent is not in the
   store, stays listed with its `intent_key` as before. Its parameters (none), its returned struct (`unit_key`,
   `intent_key`, `class`, `use`, `merged_commit`, `ended_at`), its order (`ended_at`, then the unit's key) and its
   `answer_bytes` are as on version 40.
2. **Who may call it.** The text now reads the view `object_intent` too; `grants[0]` (no role, scope `{}`) already reads
   every `work` object type, so every caller that could call it on version 40 still can (engine `specs/ont/fn.md` R40).

### What the store does not check
- That the uses left out were made: closing them, or recording them, is the Lead's act (`record_use`).
- `sql_work_brief`'s `units_owing_use` counts per listed intent as before; it lists intents `draft` and `confirmed`.

### The migration and the rehearsal
Migration: none (`ont schema plan` from version 40 is non-breaking: a function's text changed touches no head).
`ontology/migrate` knows version 41 with an empty step (`HIGHEST = 41`, `41: empty_step`), so delivery migrating from
40 to 41 answers ok with zero carried rows, changes no existing object's values, and `41 42` exits 2 (`unknown_pair`).
`ontology/rehearsal.sh` installs `work@41` and holds, against the real engine: four merged units owing a use, of a
confirmed intent later closed met, of a confirmed intent later retired, of no intent and of an intent not in the store,
are listed; after the close and the retirement the first two are no longer listed and the other two are listed as
before, in the function's order. The last line of standard output of the rehearsal is `v41 ont-sql rehearsal: ok`.



## Version 42: waves, questions, decisions and repositories
Version 41 remains pinned at
`06b58b853fe523cf3c842996304c88f3373c3b17:ontology/work.schema.json`,
sha256 `4e254e9e6762b4b491e864cfae448e5cd2add71b7df392b130db21e8acfa659b`.
Version 42 only adds. Why: what a wave is, which questions are owed and to whom, what a Lead decided within a wave,
and which paths of a repository are generated or shared change in the world and were read from files and session
text; one store call now answers each (corpus: `palantir/docs/foundry/ontology/ontology-structural-guidance.md:20-24`,
`:73-76`; `ontology-anti-patterns.md:196-205`, `:349-360`; `dynamic-scheduling/scheduling-overview.md:28-32`).
`session_event`, `release_plan`, `disposition`, `sql_release_plans`, `sql_stop_disposition` and the integer
`unit.wave` read as on version 41.

1. **Value types** `wave_state` (`planned`, `running`, `blocked`, `done`), `question_target` (`user`, `design_lead`),
   `question_class` (`decision`, `parked_act`, `clarification`, `reminder`), `question_state` (`open`, `answered`,
   `withdrawn`) and `decision_kind` (`departure`, `choice_where_silent`, `waive`, `defer`, `repair_route`,
   `approval_with_reason`, `review_verdict`, `request_routing`, `finding_triage`, `scope_split`, `escalation`).
2. **Object types**, each Ontology-owned, keyed `/native_key`, every property described:
   - `wave` (implements `subject`, title `design_heading`): `intent`, `number`, `priority`, `design_path` (300),
     `design_heading` (200), `design_digest`, `limits` (200), `opened_by` (a request), `opened_at`, `state`
     required; `plan_digest`, `lead_session` (64), `lead_lease_until`, `limits_extra` (600), `ended_at`,
     `end_reason` (600) optional. Links `wave_intent`, `wave_opened_by`.
   - `question` (implements `subject`, title `text`): `from` (64), `to`, `class`, `state`, `text` (1200), `asked_at`
     required; `intent`, `wave`, `unit`, `default_answer` (600), `answer` (1200), `answered_by_request`,
     `answered_by_session` (64), `command`, `readback`, `undo` (600 each), `due_at`, `answered_at` optional. Links
     `question_intent`, `question_wave`, `question_unit`, `question_answered_by_request`.
   - `decision` (title `statement`): `wave`, `kind`, `statement` (600), `reason` (600), `basis` (300), `session`
     (64), `at` required; `unit` optional. Links `decision_wave`, `decision_unit`.
   - `repository` (implements `subject`, title `name`): `name` (200), `updated_at` required; `generated_paths`,
     `shared_doc_paths` (arrays of `write_pattern`) optional.
3. **Optional properties** `unit.wave_ref` (a reference to a wave, link `unit_wave`, beside the integer `wave`),
   `intent.priority` (written by `amend_intent_metadata`'s new optional parameter `priority`) and
   `credit_pool.soft_used_pct`, `hard_used_pct`, `reserve_floor_pct`, `budget_floor_usd_micros` (integers, written by
   `upsert_credit_pool`'s four new optional parameters; an absent one leaves the stored value).
4. **Actions**, granted to `lead` alone:
   - `open_wave`: creates a `planned` wave of an open intent by a current request (`wave_exists`, `intent_closed`,
     `by_not_current`).
   - `take_wave`: sets the wave `running` with `lead_session` and `lead_lease_until`, and the intent's
     `lead_session` and `lead_named_by`, by a current request of kind order, decision or delegation (`wave_unknown`,
     `wave_done`, `intent_differs`, `intent_closed`, `by_not_the_users_word`, `lease_not_ahead`; `leased_to_another`
     while another session's lease runs).
   - `block_wave`: a planned or running wave becomes `blocked` with `end_reason` (`wave_not_live`); `take_wave` runs
     it again.
   - `close_wave`: a wave not done becomes `done`, `ended_at` and `lead_lease_until` now, `end_reason` given.
   - `ask_question`: creates an `open` question (`question_exists`; `intent_unknown`, `wave_unknown`, `unit_unknown`
     for a named absent object; `parked_act_unnamed` when a parked act lacks `command`, `readback` or `undo`).
   - `answer_question`: an open question becomes `answered` (`question_not_open`); one `to` the user needs `by`, a
     current request whose words are verified (`by_not_the_users_word`), one `to` the design Lead the answering
     `session` (`session_missing`).
   - `withdraw_question`: an open question becomes `withdrawn`, its reason in `answer`, with the session and the time.
   - `record_decision`: creates a decision of an existing wave (`decision_exists`, `wave_unknown`, `unit_unknown`).
   - `upsert_repository`: creates or updates a repository with `updated_at` now.
5. **Functions** of kind sql, granted on `grants[0]` (no role), `lead` and `dispatch`:
   - `sql_wave_brief(wave)`: one row of the wave (none for an unknown key) with its intent, number, priority, state,
     design section and digests, lease, limits, and the counts `units`, `units_open`, `units_merged`,
     `open_questions`, `open_user_questions`, `decisions` and `active_holds`. A unit is of the wave when its
     `wave_ref` names it, or, without `wave_ref`, when its integer `wave` is the wave's `number` and its intent the
     wave's.
   - `sql_wave_result(wave)`: rows `{kind, key, state, detail, at}` of the wave, its units (`detail` the merged
     commit), its decisions (the statement) and its questions (the answer, else the text), ordered by kind, time, key.
   - `sql_open_questions(to?, wave?)`: the open questions, of one target and one wave when given, the earliest
     `due_at` first (none last), then `asked_at` and key.
6. **Grants**: the four types join `read` and `derive` of `grants[0]` and `read` of every role grant that lists an
   action.

### What the store does not check
- No action of version 42 writes `unit.wave_ref`: `add_unit` and `amend_unit` are built by `ap` as typed requests, so
  a parameter there waits for the verb that sets it; until then a unit is placed in a wave by its integer `wave`.
- That a lease is honoured off the store: `take_wave` refuses another session only while the lease runs.
- That a question's `command`, `readback` and `undo` are right, or that a decision's `basis` exists.
- Ordinary properties cannot be cleared (engine `action.md` R73): `close_wave` ends the lease by setting
  `lead_lease_until` to the close, and keeps `lead_session` as the last session that led.

### The migration and the rehearsal
Migration: none (`ont schema plan` from version 41 is non-breaking: every change is `added` or `changed` and touches no
head). `ontology/migrate` knows version 42 with an empty step (`HIGHEST = 42`, `42: empty_step`), so delivery
migrating from 41 to 42 answers ok with zero carried rows, changes no existing object's values, and `42 43` exits 2
(`unknown_pair`).
`ontology/rehearsal.sh` installs `work@42` and holds, against the real engine: a wave opened, taken (another session's
take refused while the lease runs, a lease in the past refused), blocked and closed (its lease ends at the close);
questions to the user and to the design Lead asked, answered (without the user's verified word refused, without a
session refused) and withdrawn; a decision, a hold on the wave and a repository recorded; `sql_open_questions`,
`sql_wave_brief` and `sql_wave_result` answering with and without a role; `intent.priority` and the credit pool's
pacing and floors written. The last line of standard output of the rehearsal is `v42 ont-sql rehearsal: ok`.


## Version 43: the queue of ready units
Version 42 remains pinned at
`eae5fdd07c91ebf8b0a516c132ec8545f9c87a74:ontology/work.schema.json`,
sha256 `6a6bd3de37bd0776c66ad1f186ae9bae8c8144648ffbe9792c17a780cd6f733f`.
Version 43 only adds the function `sql_next_units`. Why: which ready unit may start now, and on what each other one
waits, was read by a Lead from `sql_write_set_overlap`, holds, pools and the order of waves by hand; one deterministic
store call now answers it, so the order of work is a query and not a judgement (corpus:
`palantir/docs/foundry/dynamic-scheduling/scheduling-overview.md:28-32`). Every value type, link type, view, source,
object type, action type and every other function reads as on version 42 in canonical JSON; only `version` (`43`), the
added function and the `functions` of four grants differ.

1. **`sql_next_units()`**, kind sql, no parameter, returns an array of `{unit, intent, wave, repository, priority,
   ready_at, decision, constraint, blocker, queue_pos}` (`answer_bytes` 262144). It reads every unit in state `ready`
   with a non-empty `repository`, ordered by `priority`, then `ready_at` (none first), then key; `queue_pos` is the
   row's place in that order, from 1. A unit's wave is the wave its `wave_ref` names, or, without `wave_ref`, the wave
   of its intent whose `number` is its integer `wave` (as `sql_wave_brief` reads it; `""` for none); its `priority` is
   the wave's priority, else its intent's `priority`, else 99. `decision` is `wait` when one of the constraints below
   holds, the first that holds giving `constraint` and `blocker`; else `start_now` with both `""`:
   - `held`: an active hold whose `unit` or `subject` is the unit, whose `intent` or `subject` is its intent, or whose
     `subject` is its wave; `blocker` the hold's key (the smallest).
   - `dependency_not_merged`: a unit of its `depends_on` that is not in the store in state `merged` or `done`;
     `blocker` that unit's key (the first in `depends_on`).
   - `write_set_overlap`: its write set meets that of another unit of the same repository in state `running`,
     `accepted` or `stopped`; `blocker` that unit's key (the smallest).
   - `write_set_wait`: its write set meets that of another `ready` unit of the same repository whose (`ready_at`, key)
     is strictly smaller; `blocker` that older unit's key (the oldest). It holds whatever that older unit waits on, so
     a younger unit never starts while an older one it meets is ready.
   - `pool_hard`: a credit pool whose `provider` is the `runtime` of the unit's `implementer` or `verifier` holds
     `hard_used_pct` and `remaining_pct`, and `100 - remaining_pct >= hard_used_pct`; `blocker` the pool's key (the
     smallest).
   - `pool_soft`: as `pool_hard` with `soft_used_pct`, when the unit's priority is above 1.

   Two write sets meet as in `sql_write_set_overlap`: the same pattern, or one pattern `<dir>/**` holding the other.
   A meeting is not counted when the paths both hold (the narrower pattern) are a path, or lie under a `<dir>/**`
   path, of the repository's `shared_doc_paths` or `generated_paths` (the `repository` object whose key or `name` is
   the unit's `repository`).
2. **Grants**: `sql_next_units` joins the `functions` of `grants[0]` (no role), `lead`, `dispatch` and `watch`. The text
   reads `object_unit`, `object_wave`, `object_intent`, `object_repository`, `object_credit_pool` and `object_hold`,
   each in `read` of those grants (engine `specs/ont/fn.md` R40).

### What the store does not check
- That a unit is started in this order: no action refuses `start_unit` for a row that says `wait` (`start_unit`
  keeps its own `held` and `dependency_not_merged`); `ap unit run` and `ap work` do not yet read the function.
- A hold on a host: a unit names no host, so such a hold is not read here.
- That a pool's numbers are fresh: a pool without `remaining_pct` holds no unit; one written `-1` (unknown) reads
  as used past every threshold, and so holds.

### The migration and the rehearsal
Migration: none (`ont schema plan` from version 42 is non-breaking: its entries are the added
`/functions/sql_next_units` and `/grants`, and none touches a head). `ontology/migrate` knows version 43 with an empty
step (`HIGHEST = 43`, `43: empty_step`), so delivery migrating from 42 to 43 answers ok with zero carried rows,
changes no existing object's values, and `43 44` exits 2 (`unknown_pair`).
`ontology/rehearsal.sh` installs `work@43` and holds, against the real engine, for ready units of one repository with
a generated and a shared path: a unit met by a running unit waits `write_set_overlap`; of two ready units that meet,
the younger waits `write_set_wait` on the older, also when the older is itself held; two units that meet only on
the generated and the shared path both start; a unit held directly, and one whose wave is held, wait `held` on the
hold; a unit whose dependency runs waits `dependency_not_merged`; units whose runtime's pool is past its hard or soft
threshold wait `pool_hard` and `pool_soft`, and a unit of priority 1 is not held by the soft threshold; rows come in
order of the wave's, else the intent's, else the default priority, then `ready_at`, with `queue_pos` 1, 2, ...; the
answer is the same without a role and with `lead`, `dispatch` and `watch`; after the unit's hold is lifted that unit
starts and the younger one still waits on it. The last line of standard output of the rehearsal is
`v43 ont-sql rehearsal: ok`.


## Version 44: nine restricted properties
Version 43 remains pinned at
`b9ce42418e7181a280614daf8ce08267eb5c0073:ontology/work.schema.json`,
sha256 `cf9ecb22d37a3c17b41a293a94cfe330b5a7777bc49b0b84f1a5281c38c7caa5`.
Version 44 only marks. Why: a user's own words, an agent's reading of them, the free text of holds, questions, units
and intents are private text that a read for an outside model must never carry, and a reader that left them out by
hand could forget one; the store now leaves them out of every export read (corpus:
`palantir/docs/foundry/object-permissioning/object-security-policies.md:20-26`;
`palantir/docs/foundry/security/property-security-markings.md:9-25`). Every value type, link type, view, source,
function, action type and grant reads as on version 43 in canonical JSON; only `version` (`44`) and the member
`restricted: true` (engine `specs/ont/schema-language.md` R36) on nine properties differ:

| Object type | Restricted properties |
| --- | --- |
| `request` | `words`, `reading` |
| `hold` | `effect`, `lift_reason` |
| `question` | `text`, `answer` |
| `unit` | `notes`, `stop_detail` |
| `intent` | `notes` |

1. **A read without `export`** answers each of the nine as on version 43: `ap`, the Lead and every role read them as
   before, and no action, criterion, function or view changes.
2. **A `get` or `search` with `export: true`** (engine `specs/ont/read-sql.md` R44) answers none of the nine; a `where`
   or `select` naming one is refused `restricted_property_in_export`. A `log` with `export: true` is refused
   `export_forbidden_on_log`: a row's parameters are the raw words of a call, so a reader for an outside model drops
   the parameters that write one of the nine (`evals/batch/README.md`).

### What the store does not check
- That a reader for an outside model asks `export: true`: the batch builders of `evals/batch/` do; the mark is no
  grant and hides nothing from a read without it.
- Text copied from one of the nine into another property (a finding's summary, a criterion's evidence) is not
  marked by the copy.

### The migration and the rehearsal
Migration: none (`ont schema plan` from version 43 is non-breaking: its nine entries are `restricted_added` at
`/object_types/<type>/properties/<property>`, each with `heads` 0, and `uncovered` is empty; a mark removed later is
`restricted_removed`, breaking, engine `specs/ont/schema-plan.md` R17). `ontology/migrate` knows version 44 with an
empty step (`HIGHEST = 44`, `44: empty_step`), so delivery migrating from 43 to 44 answers ok with zero carried rows,
changes no existing object's values, and `44 45` exits 2 (`unknown_pair`). An `ont` older than the mark refuses this
schema (`unknown_field`), so the engine that reads `restricted` is installed first.
`ontology/rehearsal.sh` installs `work@44` and holds, against the real engine: the nine marks and no other; the plan
from this schema without the nine marks at version 43 (byte for byte version 43) is the nine `restricted_added`
changes, `breaking` false and `uncovered` empty, its line `work@43 -> work@44 plan: 9 restricted_added, breaking: no,
uncovered: 0, plan_sha256: <digest>` on standard output; with a value in each of the nine, a `search` of each of the
five types with `export: true` answers the same objects with the same fields less the restricted ones and a `get`
answers none of them, while without `export` (or with `export: false`) every one is answered; a `where` on `effect`
with `export: true` is refused `restricted_property_in_export` and a `log` with `export: true`
`export_forbidden_on_log`. The last line of standard output of the rehearsal is `v44 ont-sql rehearsal: ok`.


## Version 45: the role of an act and the class of its word
Version 44 remains pinned at
`a45f897ecde5946af5378a62260148c391b1e7fd:ontology/work.schema.json`,
sha256 `7605ce89e74225b579d99dbb82baf7c798d42de97a3c33eb358f118b28fd7f96`.
Version 45 lets `sql_owner_words` class every install and every hold lift as needing an owner's word or not. Why: the
measure of High acts without a word counted every install without a word, those of `ap deliver` (which need none,
`install_needs_word`) with those of a Lead, so the Lead reading it could not tell an act that skipped its word from one
that needed none. Every value type, link type, view, source and every object type, action type, function and grant
not named below reads as on version 44 in canonical JSON; `version` is `45`.

**The rule.** An install and a hold keep the role that applied the act: `start_install` and `lift_hold` write it, by
their rule, from `$actor.role` (engine `specs/ont/action.md` R120: the role the action log records for the call's
actor, a claim, R12 and R13). An act **needs a word** (`needs_word`) unless that role is `deliver`; with the role
`deliver` it needs none (`no_word_needed`). A row without a role needs a word. The rule is the one `install_needs_word`
judges at apply (role `deliver` passes without a word); it is written here and in no file of `specs/ap`.

**The label.** `role_from` says where the role came from: `rule`, written by the action's rule at the act; `log`,
carried by `ontology/migrate` from the action log for a row written before this version. A `log` role is a claim: it
is the role the log keeps for the row's own `start_install` or `lift_hold` apply, as that apply claimed it.

1. **Value types** `role_source` (`rule`, `log`) and `word_class` (`needs_word`, `no_word_needed`).
2. **Properties**: `install.role` and `hold.role` (`string`, 40 bytes, optional) and `install.role_from` and
   `hold.role_from` (`role_source`, optional).
3. **`start_install`** sets `role` to `$actor.role` and `role_from` to `rule` on the install it creates;
   **`lift_hold`** sets them on the hold it lifts. Their parameters, criteria (`install_needs_word` among them) and
   every other value they write are as on version 44, and so is who may apply them.
4. **`carry_install_role(install, role)`** and **`carry_hold_role(hold, role)`** (roles `deliver`, which
   `ontology/migrate` claims, and `lead`, which holds every action type, `specs/ap/roles.md` R2): set `role` (the
   parameter, `nonempty_text`, 40 bytes) and `role_from` `log` on one install, or on one hold whose status is
   `lifted`, that has no role. Criteria: `unknown_install` (the install exists) or `hold_not_lifted` (the hold exists
   and is lifted), and `role_kept` (the row has no role: a row that has one is never changed). Only
   `ontology/migrate` applies them. They are two actions, not one: a rule edits the object of a parameter the request
   supplies (engine `specs/ont/action.md` R108), so one action cannot edit an install or a hold as the call chooses.
5. **`sql_owner_words`** adds two measures and one optional parameter; its parameters `since` and `until`, its
   returned struct, its order and every row of its version 33 measures (`words`, `holds_lifted`,
   `installs_by_word`) are as on version 44:
   - `installs_by_class`: the installs started in the window (`started_at`, as `installs_by_word`);
   - `holds_lifted_by_class`: the holds lifted in the window (`coalesce(lifted_at, set_at)`, as `holds_lifted`);
   each counted by the key `<class>/<word>/<role_from>`: class `needs_word` or `no_word_needed` by the rule above,
   word `with_word` or `without_word` (`install.owner_word`, `hold.lift_word`), and `role_from` `rule`, `log` or `none`
   (no role). Every install and every hold lift of the window is in exactly one key; the acts without a word among
   those that need one are the keys `needs_word/without_word/*`. The optional parameter `class` (`word_class`) keeps,
   in these two measures only, the rows of that class; absent, every class is counted.

### What the store does not check
- That a role is true: a role is the actor's claim (engine `specs/ont/action.md` R13), checked against the roles file
  when the call is made (R112) and kept as claimed; a `log` role is the claim of the logged apply, carried later.
- Rows the migration could not carry: an install or a lifted hold whose own apply has no role in the action log, or
  whose log row the log withheld, keeps no role, is classed `needs_word` with `role_from` `none`, and is counted in
  the migration's `without_role`.
- An active hold keeps no role until `lift_hold` lifts it; a hold is classed only when lifted.

### The migration and the rehearsal
`ont schema plan` from version 44 is non-breaking: it names the added value types, the four properties, the two
actions and the function's parameter, and no change touches a head (`heads` 0). No engine migration (`backfill`) is
declared: a `backfill` sets one value on every head (engine `specs/ont/schema-plan.md` R1, R9), and each row needs its
own logged role; a required property would make the plan breaking, which `ap deliver`'s install refuses without an
accepted plan (`plan_not_accepted`, `specs/ap/deliver.md` R44). The backfill is the data step of `ontology/migrate`:
`ontology/migrate` knows version 45 (`HIGHEST = 45`, `45: step_45`; versions 42 to 44 keep their empty steps). Its
touched heads are every install (status `running` or `closed`) and every hold of status `lifted` without a role: the
rows written before this version. For each, it reads from `ont log` (no role; every page) the role the actor of its own
`start_install` or `lift_hold` apply claimed (the row whose edits name the install or the hold) and applies
`carry_install_role` or `carry_hold_role` with it, as every apply of `ontology/migrate`, with `--client migrate` and the
role `deliver` (request id `migrate-45-<install|hold>-<key>`): it never writes a role from its own `$actor.role` and
never changes a row that has a role. A row whose apply has no logged role (or one over the 40 bytes of `role`) keeps
none and is counted. It prints `{"carried": n, "already": m, "without_role": k}` (`already`: rows that keep a `log` role
already); a second run carries nothing; `45 46` exits 2 (`unknown_pair`). Between the schema install and the migration,
a row without a role is classed `needs_word/<word>/none`.
`ontology/rehearsal.sh` installs `work@45` and holds, against the real engine (its section 21, after the sections of
versions 42 to 44): `lift_hold` as `lead` writes `role` `lead` and `role_from` `rule` on both holds the rehearsal
lifts; `sql_owner_words` answers `holds_lifted_by_class` with the one key `needs_word/with_word/rule` (count 2) and its
version 33 rows unchanged, the same with `class` `needs_word` and no class row with `no_word_needed`;
`carry_hold_role` refuses a hold that keeps a role (`role_kept`) and an active hold (`hold_not_lifted`). The schema of
version 44 is this file without the additions above; the rehearsal holds its bytes to the sha256 pinned above, and
section 20 reads the schema of version 43 from it. Then, in a second scratch store at version 44, a hold lifted as
`lead` keeps no role; `ont schema plan` of version 45 is not breaking, touches no head and names the added members;
after the install, `ontology/migrate` 44 45 answers `{"carried": 1, "already": 0, "without_role": 0}` and the hold
keeps `lead` with `role_from` `log`, an active hold stays without a role, a second run answers
`{"carried": 0, "already": 1, "without_role": 0}`, 45 46 exits 2, and `sql_owner_words` answers
`needs_word/with_word/log`. No install is started (its target is a file of the host's index); `start_install` writes
its role by the same rule form. The last line of standard output of the rehearsal is `v45 ont-sql rehearsal: ok`.


## Version 46: unused types removed
Version 45 remains pinned at
`40d01900b8fe8d99cbf736c381660cb1f816df25:ontology/work.schema.json`,
sha256 `0fb31cc8770097328d84b4c993a989103fb2fd883fd822ab5929c0deb6b1c8b3`.
Version 46 only removes. Why: three object types were declared with an action to write each and one
function to read one, and no caller of `ap` or of the content ever applied the action or called the function; the
store holds no head of them. A type nothing writes still costs every reader of the schema, every grant and every
check that walks it. Every value type, object type, link type, action type, view, source and function not named
below reads as on version 45 in canonical JSON; `sql_stop_disposition` (which reads units, reviews and runs, not
`disposition`) is unchanged; `version` is `46`.

1. **Object types** `session_event`, `release_plan` and `disposition`.
2. **Link types** `session_event_session` (`session_event` to `agent_session`) and `disposition_subject`
   (`disposition` to `subject`).
3. **Action types** `record_session_event`, `record_release_plan` and `record_disposition`.
4. **Function** `sql_release_plans`.
5. **Value types** `session_event_kind`, `release_action`, `release_plan_status`, `disposition_verdict` and
   `spoke_mode`, which only the removed members used. The name `spoke_mode` in `crates/ap` names a mode of the code,
   not this value type, and stays.
6. **Grants**: every grant loses the removed names from `read`, `derive`, `actions` and `functions`: `grants[0]`
   its reads, derives and `sql_release_plans`, `lead` its reads, the three actions and the function; `dispatch` `record_session_event`; `deliver` `record_release_plan` and
   `sql_release_plans`; `watch` `record_disposition`; `measure` and `train` their reads (`specs/ap/roles.md` R2).
   No grant gains a name.

### What the store does not check
- That no caller outside this repository names a removed member: such a call is now refused (`unknown_function` for
  `sql_release_plans`, engine `specs/ont/fn.md` R5; an unknown action or object type for the others).
- `agent_session` and `automation_rule` stay; nothing here judges whether they are used.

### The migration and the rehearsal
`ont schema plan` from version 45 is breaking (a removal is, engine `specs/ont/schema-plan.md` R4): it names the 14
removed members and `/grants`; every removal touches 0 heads (R5) and declares no migration, so `uncovered` is empty
(R6). The install takes the accepted plan (`--accepted-by`, R8 and R13); `ap deliver` delivers it as an accepted
breaking plan (`specs/ap/deliver.md` R44). `ontology/migrate` knows version 46 (`HIGHEST = 46`, `46: empty_step`):
there is no row to carry; `45 46` prints `{"carried": 0, "already": 0, "without_role": 0}` and `46 47` exits 2
(`unknown_pair`).
`ontology/rehearsal.sh` installs `work@46`; its sections 3, 4 and 6 no longer apply or call the removed members (the
`not_granted` refusal of section 4 is now that of `record_eval_run` as `watch`). The schema of version 45 is this
file with the removed members put back in their places and names (the rehearsal holds them); the rehearsal holds its
bytes to the sha256 pinned above, and sections 20 and 21 read the schemas of versions 44 and 45 from it. Its section
22, in the scratch store of section 21 at version 45: `ont schema plan` of version 46 is breaking with `uncovered`
empty and names exactly the removed members, each at 0 heads, and `/grants`; the install without `--accepted-by` is
refused `plan_not_accepted` and with it answers `breaking` and the plan's sha256; `ontology/migrate` 45 46 carries
nothing; `ont describe` of each removed member answers no entry of its kind and that of
`sql_stop_disposition` its one entry; `ont fn sql_release_plans` is
refused `unknown_function`; `sql_stop_disposition` still answers. The last line of standard output of the rehearsal is
`v46 ont-sql rehearsal: ok`.


## Version 47: what a wave owes its Lead, and the approval packet
Version 46 remains pinned at
`b35c1ac3f460722d63ba34cf662e80ccb8579cae:ontology/work.schema.json`,
sha256 `b46affda6036e73384d20b0fd39b6d1c5094f16dd3fc195fa856d684b93549c3`.
Version 47 only adds. Why: the cases in a wave that wait for its Lead (a stop, a refused merge, a guarded head
without approval, a question past its time) were found by reading many objects one call at a time; one store call
now lists them, the approval packet a Lead reads before approving a guarded head is recorded on the unit, and the
waves of an intent are listed by number for the wave lease. Every
value type, object type, link type, action type, view, source, function and grant not named below reads as on
version 46 in canonical JSON; `version` is `47`.

1. **Properties** `unit.approval_packet_at` (`utc_time`) and `unit.approval_packet_digest` (`sha256_hex`), both
   optional.
2. **`record_approval_packet(unit, digest)`**: sets `approval_packet_at` to `$now` and `approval_packet_digest` to
   `digest` on an accepted unit; a later call replaces both. Criteria `unit_not_accepted` (the unit exists and is
   `accepted`) and `not_the_lead` (the actor's role is `lead`).
3. **`sql_wave_exceptions(wave)`** answers rows `{kind, subject, detail}` ordered by `kind`, `subject` and `detail`
   (at most 1000), for the units of the wave (by `wave_ref`, or without one by the integer `wave` and the intent, as
   `sql_wave_result`) and its questions; a wave of state `blocked`, or none of that key, answers no row:
   - `stopped`: a stopped unit; detail its `stop_cause`.
   - `ready_waiting`: a ready unit whose `ready_at` is more than 30 minutes before `:now` and whose `waits_on` is
     `start failed`, `no repository`, or begins `run refused: `, `tier over bar` or `dependency dropped: ` (the waits
     the dispatcher does not clear by itself); detail the `waits_on`.
   - `merge_refused`: an accepted unit whose newest merge at its head is closed with outcome `conflict`,
     `check_failed`, `head_moved`, `review_missing`, `base_moved`, `needs_approval`, `held` or `failed`, and no merge
     at that head is open; detail the outcome and the merge key.
   - `approve` and `packet_missing`: an accepted unit whose head is guarded (`guarded` true) and not the
     `approved_head`, with an approval packet (detail its digest) or without one (detail the head).
   - `amended_after_stop`: a draft unit with a `stop_cause` (an amendment took it back from a stop); detail the cause.
   - `effect_unguarded`: an accepted unit of class `effect` whose head is not guarded; detail the head.
   - `install_failed`: a unit with a merge that shows `installed_at` and whose `install` closed `failed` or
     `failed_restored`; detail the outcome and the install key.
   - `finding_open`: an open finding (by `unit` or by a `subject` that is the unit) of a unit that is `done` or has a
     merge with `installed_at`; subject the finding, detail the unit.
   - `question_due`: an open question of the wave whose `due_at` is before `:now`; detail the `due_at`.
4. **Grants**: `lead` gains `record_approval_packet` and `sql_wave_exceptions`, `grants[0]` gains
   `sql_wave_exceptions` (`specs/ap/roles.md` R2).
5. **View `waves_of_intent`** (argument `intent`, the intent's key): the waves of the intent by `number`, columns
   `Key`, `Number` and `State`. `ap` finds the wave of a unit without `wave_ref` through it, by the unit's intent and
   integer `wave`, for the wave lease (`specs/ap/unit.md` R67, `specs/ap/unit-run.md` R63, `specs/ap/merge.md` R17).

### What the store does not check
- That the digest is that of a packet anyone read: `record_approval_packet` keeps what the Lead gives; nothing here
  makes or reads the packet.
- A unit's retries, a ready refused at `ap unit ready` and a running unit cut after its retry: the store holds no
  count of retries and no refusal that was only printed, so no row reads them; a stopped unit is listed whatever its
  retries were.
- That `sql_wave_exceptions` is read: no rule or command calls it on this version.

### The migration and the rehearsal
`ont schema plan` from version 46 is non-breaking: it names the two properties, the action, the function, the view
and `/grants`, each at 0 heads. `ontology/migrate` knows version 47 (`HIGHEST = 47`, `47: empty_step`): there is no row
to carry; `46 47` prints `{"carried": 0, "already": 0, "without_role": 0}` and `47 48` exits 2 (`unknown_pair`).
`ontology/rehearsal.sh` installs `work@47`. The schema of version 46 is this file without the additions above; the
rehearsal holds its bytes to the sha256 pinned above, section 22 installs it, and the schema of version 45 is read
from it. Its section 23, in the scratch store of section 22 at version 46: the plan of version 47 is not breaking and
names the added members; after the install and the migration, a wave of the intent with a stopped unit, a unit an
amendment took back from a stop, a ready unit on `start failed` and one on a slot, a unit of another wave, a guarded
accepted head and an accepted `effect` whose head is not guarded answers `amended_after_stop`, `effect_unguarded`,
`packet_missing` and `stopped`, then 60 minutes later also `question_due` and `ready_waiting` (not the slot);
`record_approval_packet` refuses a stopped unit (`unit_not_accepted`) and, applied, turns `packet_missing` into
`approve` with the digest; `waves_of_intent` renders the wave of the intent; a wave of no key and the blocked wave
answer no row. The last line of standard output of
the rehearsal is `v47 ont-sql rehearsal: ok`.


## Version 48: the dispatcher readies the drafts of a compiled wave
Version 47 remains pinned at
`1c236ca39b862e44b120c61f8f8cdb7a619318ad:ontology/work.schema.json`,
sha256 `6553f2634d156d598dfe078edc20bacf88e490359dda2f69e3ceca92da273f7b`.
Version 48 only widens one grant. Why: a compiled wave (one whose plan the Lead verified and whose digest the wave
stores) advances without a standing Lead session: each pass of `ap work` readies the drafts of such a wave whose
dependencies are merged (`specs/ap/work.md` R30). Every value type, object type, link type, action type, view, source,
function and grant not named below reads as on version 47 in canonical JSON; `version` is `48`.

1. **Grants**: the grant of role `dispatch` gains the single action `ready_unit` (`specs/ap/roles.md` R2). It gains
   neither `add_unit` nor `approve_unit`: what a wave holds and what merges past a guard stay the Lead's. No stage, no
   event rule and no principal of the PC gains `add_unit`, `ready_unit` or `approve_unit`.

### What the store does not check
- That a `ready_unit` applied as `dispatch` is one of a compiled wave, or that the wave's plan digest was verified:
  `ap work` checks both before it applies (`specs/ap/work.md` R30); the criteria of `ready_unit` are those of version
  47 whoever applies it.

### The migration and the rehearsal
`ont schema plan` from version 47 is non-breaking and names `/grants` only, at 0 heads. `ontology/migrate` knows
version 48 (`HIGHEST = 48`, `48: empty_step`): there is no row to carry; `47 48` prints
`{"carried": 0, "already": 0, "without_role": 0}` and `48 49` exits 2 (`unknown_pair`). `ontology/rehearsal.sh`
installs `work@48`. The schema of version 47 is this file without the grant above; the rehearsal holds its bytes to
the sha256 pinned above, section 23 installs it, and the schema of version 46 is read from it. Its section 24, in the
scratch store of section 23 at version 47: the plan of version 48 is not breaking and names `/grants` only; after the
install and the migration, a draft of the intent is readied by `ready_unit` applied as `dispatch`, and (run as root)
`add_unit` and `approve_unit` applied as `dispatch` are refused `not_granted`. The last line of standard output of the
rehearsal is `v48 ont-sql rehearsal: ok`.

## Version 49: the author family of a Dependabot pull request
Version 48 remains pinned at
`2b7463cfbaffa0290b1318b31674aab0a4efdace:ontology/work.schema.json`,
sha256 `aa51019bfaedb01b233db85f5ead3729337f91795f3130a1b6ea0c04d5d81b01`.
Version 49 adds one value to one value type. Why: a review of a Dependabot pull request has no model family as its
author, so without a value for it `request_merge`'s `review_same_family` refused every such review
(`specs/ap/merge.md` R2). The value names Dependabot alone, not bots in general: a bot that is not Dependabot is not
admitted by it. Every value type not named below, every object type, link type, action type, view, source, function,
grant and criterion reads as on version 48 in canonical JSON; `version` is `49`.

1. **`model_family`** gains the value `dependabot`, appended last: `anthropic`, `google`, `openai`, `dependabot`.
   The change is additive: no value is renamed or removed, and every property and parameter of the type
   (`review.family` and `review.author_family`, and the parameters `family` and `author_family` of
   `start_unit_review` that set them; `carry_review` copies both from the carried review) admits it as it admits the
   other three.
2. **Who records it.** Only `ap review start`'s identity check of a Dependabot pull request (the unit
   `wd-dependabot-admission`) records `author_family` `dependabot`, after it has checked that the pull request's author
   is Dependabot. No model maps to the value (the family function of `specs/ap/review.md` R5 maps none to it), so it is
   never a reviewer's `family`.
3. **`request_merge`** is unchanged: `review_same_family` passes a review that records both families when they differ,
   so a review with `author_family` `dependabot` and any model family as `family` passes it.

### What the store does not check
- That a review recorded with `author_family` `dependabot` is of a pull request Dependabot opened: `ap` checks the
  author before it records the value; no criterion reads the pull request's author.
- That `family` is never `dependabot`: no model maps to it, so `ap` never records it there.

### The migration and the rehearsal
`ont schema plan` from version 48 is non-breaking and names `/value_types/model_family` only, at 0 heads; the stored
rows of every object read the same before and after. `ontology/migrate` knows version 49 (`HIGHEST = 49`,
`49: empty_step`): there is no row to carry; `48 49` prints `{"carried": 0, "already": 0, "without_role": 0}` and
`49 50` exits 2 (`unknown_pair`). `ontology/rehearsal.sh` installs `work@49`. The schema of version 48 is this file
without the value above; the rehearsal holds its bytes to the sha256 pinned above, section 24 installs it, and the
schema of version 47 is read from it. Its section 25, in the scratch store of section 24 at version 48: the plan of
version 49 is not breaking and names the value type only; after the install a unit's row reads as before it and the
migration carries nothing; a review recorded with `author_family` `dependabot` and `family` `openai` (and one with
`family` `anthropic`) passes `request_merge`'s `review_same_family`; `start_unit_review` with a family value the
schema does not hold (`bot`, as `author_family` or as `family`) is refused `invalid_parameter`. The last line of
standard output of the rehearsal is `v49 ont-sql rehearsal: ok`.

## Version 50: the design lead, and the handover and cap of a wave
Version 49 remains pinned at
`3cba65dcaccff3b01837d8ef682643e55de0272c:ontology/work.schema.json`,
sha256 `470712d2adfc07886e955e33a53dbe7ebeefbad797ec77e10509272759d54b22`.
Version 50 adds a role, the handover a wave is opened with, and the cap on active waves. Why: a session that designs
for the Lead asks and answers questions and records the decisions its design makes, but neither plans, readies nor
approves; a wave is opened with what the session that takes it needs to know; and the number of waves that run at once,
and the paths they write, are held by the store rather than by each session's care. Every value type, object type,
link type, action type, view, source, function, grant and criterion not named below reads as on version 49 in
canonical JSON; `version` is `50`.

1. **Value types** `wave_mode` (`compiled`, `standing`), `wave_line` (`platform`, `domain`) and `wave_selector` (pattern
   `^[A-Za-z0-9._:/-]{1,80}$`, a key a rendered table carries without escape).
2. **`wave`** gains eight optional properties: `selector`, `mode`, `line`, `close_bar`, `stop_condition`, `baseline`,
   `write_paths` (`write_pattern[]`) and `first_units` (unit keys). They are optional on the object: no stored wave is
   backfilled, and a wave opened before version 50 reads without them. `selector` is the wave's native key again, render-safe
   (engine `render.rs` `safe_value`), so a view filters on it; it is not named `wave_key` because
   `ci/check-schema-design.py` reads a text property named after an object type with `_key` as a key kept as text in
   place of a reference (`string_key`).
3. **`open_wave`** requires the eight as parameters and sets them. Each text (`close_bar`, `stop_condition`,
   `baseline`) is at most 500 bytes (`invalid_parameter`); `baseline` is a baseline or `none: <reason>`. New criteria,
   appended: `selector_differs` (`selector` equals the wave's native key, `sql_wave_key`), `mode_disagrees_plan`
   (`mode` is `compiled` exactly when `plan_digest` is not empty), `write_paths_too_many` (at most 10),
   `write_path_too_long` (each at most 120 bytes), `first_units_too_many` (at most 8), `first_unit_too_long` (each
   at most 80 bytes), `handover_too_large` (the eight members as a handover renders them, escaped as `ont render`
   escapes a cell and arrays joined by `, `, at most 3,600 bytes, `sql_handover_bytes`), `wave_over_cap`
   (`sql_wave_cap_room` of its mode and line is above 0) and `wave_paths_overlap` (no write path overlaps one of an
   active wave, `sql_wave_paths_overlap`). A unit named in `first_units` need not exist yet; both arrays may be empty.
4. **The cap.** `sql_wave_cap_room(mode, line)` holds the caps in one place: line `platform` mode `standing` 2,
   `platform` `compiled` 1, `domain` (either mode) 1; it answers the cap less the active waves of that class. A wave
   is active when it is not done and has a unit `ready` or `running`; a blocked wave with such a unit counts. A wave
   without `line` (one opened before version 50) counts as `platform`, without `mode` as `standing`. Missing
   parameters read `standing` and `platform`. Given `unit`, it answers for that unit's wave and answers 1 when the
   wave is absent, done or already active (the unit adds no active wave).
5. **`ready_unit`, `resume_unit` and `reopen_unit`** gain `wave_over_cap` and `wave_paths_overlap` for the unit's
   wave: an act that would make an idle wave active is refused past the cap of its class, or when the wave's paths
   overlap those of another active wave. `take_wave` and `block_wave` are unchanged.
6. **`decision`**: `wave` becomes optional and `intent` is new. **`record_decision`** takes an optional `intent` and
   gains `wave_or_intent` (exactly one of `wave` and `intent`), `intent_unknown` and, appended,
   `kind_not_for_design_lead` (applied as `design_lead`, only `departure` and `choice_where_silent`); `wave_unknown`
   now refuses a named wave that does not exist.
7. **Functions** `sql_handover_bytes`, `sql_list_size`, `sql_list_widest`, `sql_wave_cap_room`, `sql_wave_key` and
   `sql_wave_paths_overlap`, held by the grant without a role and by `lead`.
8. **Grants**: a grant of role `design_lead` right after `lead`'s (`specs/ap/roles.md` R2): actions `answer_question`,
   `ask_question`, `open_finding`, `plan_finding_as_intent`, `record_decision`, `see_finding_again`,
   `withdraw_question`, functions `sql_open_questions`, `sql_open_sessions`, `sql_write_set_overlap`, the reads of the
   grant without a role. It holds none of `add_unit`, `ready_unit`, `approve_unit`, `approve_unit_by_policy`,
   `name_lead`, `open_wave`, `take_wave` and `block_wave`. `deploy/roles.json` gives `uid:0` the role.

### What the store does not check
- That `close_bar`, `stop_condition` and `baseline` say something true, or that `first_units` become units.
- The cap of an act that does not ready, resume or reopen a unit: a unit that `start_unit` runs was ready already.

### The migration and the rehearsal
`ont schema plan` from version 49 is non-breaking and names the added value types, properties, functions, the action
types above and `/grants`, at 0 heads. `ontology/migrate` knows version 50 (`HIGHEST = 50`, `50: empty_step`): there
is no row to carry; `49 50` prints `{"carried": 0, "already": 0, "without_role": 0}` and `50 51` exits 2
(`unknown_pair`). `ontology/rehearsal.sh` installs `work@50`. The schema of version 49 is this file without the members
above; the rehearsal holds its bytes to the sha256 pinned above, section 25 installs it, and the schema of version 48
is read from it. Its section 26, in the scratch store of section 25 at version 49: the plan of version 50 is not
breaking; after the install and the migration units read as before and a stored wave gains no member; `open_wave`
refuses each missing or ill-formed member, each bound one item or byte past it, a key that differs, a mode that
disagrees with the plan and a handover past 3,600 bytes, and opens one at every bound; the caps of each class refuse
`open_wave`, `ready_unit`, `resume_unit` and `reopen_unit` past them, overlapping paths are refused, and a ready in a
wave already active passes; `record_decision` takes a wave or an intent, and as `design_lead` only its two kinds; and
(run as root) every action `design_lead` never holds is refused `not_granted` to it. The last line of standard output
of the rehearsal is `v50 ont-sql rehearsal: ok`.

## Domain corpus
`ontology/corpus.schema.json` declares the separate `corpus` domain (version 1, in the `work` schema's namespace) for
public corpus custody and operational decisions (`publication` indexed from `palantir/index/items.jsonl` and
`anthropic/index/items.jsonl` via the `records` source `publications`, plus Ontology-owned `publication_ruling`,
`search_release` and `citation`). It declares three SQL functions (`release_gate`, `withdrawn_items` and
`served_releases`) and six role-scoped actions (`propose_release` and `record_citation` for `corpus_intake`;
`publish_release`, `rollback_release`, `withdraw_publication` and `restore_publication` for `corpus_steward`), while
unauthenticated/roleless reads admit all four types and all three functions.

`ci/check-schema-design.py --schema ontology/corpus.schema.json` (run in `./check` `python_steps`) holds the `corpus`
schema to zero design anti-pattern offenders without a debt list. `ontology/corpus/` holds its `roles.json` (`uid:0`
holding both roles), `install.sh` (targeting `/var/lib/ontology-platform/ont/corpus` or `$CORPUS_STORE`: `--plan`
against an empty scratch directory while absent, and `--commit <sha> --accepted-by <request> --plan-sha256 <digest>`
verifying the plan digest before any write, with `--file` admitted only on a non-default directory), `rehearsal.sh`
(exercising `roles`, `log`, `gate`, `publish`, `withdraw`, `index` and `install` on a scratch store it removes), and
`proposal.md` (proposal form v1, parts C to K). Nothing in `ontology/corpus/` is installed by merging or by
`ap deliver`; the Lead installs it from the merged commit after the user's typed acceptance of `install.sh --plan`'s
digest.

## Version 51: forest, amendments, depth provenance, ledger and handover view (dmo-2-functions)

Version 51 adds additive schema support for `design-method-ontology` (`dmo-2-functions`):

- Value types: `depth_tier` (`T1|T2|T3`); `decision_kind` gains `depth`.
- `decision` gains optional `depth`, `proposed_depth`, `request` (reusable across decision kinds), `depth_intents`, `depth_paths` and `depth_method`.
- `record_decision` adds `depth_incomplete`, `depth_not_proposed` (calling `sql_design_depth_level`), `depth_request_not_owners`, `depth_request_not_routed_here` and `depth_fields_without_kind` (excluding `request`).
- `open_wave` adds `first_unit_form` via `sql_first_units_valid` (`^[A-Za-z0-9._-]{1,80}$`).
- View `wave_handover` (args `[selector]`) renders the eight handover members in `sql_handover_bytes` order.
- SQL functions granted to `lead` and `design_lead` (`sql_first_units_valid` to `lead`): `sql_design_forest` (`answer_bytes` 4000, space-delimited rows embedding `sql_next_units` verbatim), `sql_design_amendments` (`answer_bytes` 32768, newest 1..10), `sql_design_depth` and `sql_design_depth_level` (guarded list ⊇ `policy.json` `units.approval.guarded`), and `sql_design_ledger` (`answer_bytes` 4096).

## Version 52: service pass evidence (`ohb-pass-schema`)

Version 51 remains pinned at `ea5d97a9:ontology/work.schema.json`, sha256 `3d9914b4070493185ddfab87f2352c1a0e49fc4d3bb53da6d3e0cf423ba9a09f`.
Version 52 adds additive, non-breaking schema support for durable per-invocation service pass evidence consumed by the existing `watch:delivery` and `watch:records` detectors (no new detector namespace; `designs/helium-oht-waveb-redesign-20261218.md`):

- Value types: `pass_outcome` (`ok|degraded|failed`), `member_result` (`ok|failed|skipped|expected_offline`), `service_unit` (`^[a-z0-9-]+\.service$`).
- Object type `service_pass` (`primary_key` `$action_id`, link `service_pass_host` to `host`): `service`, `host`, `trigger` (`<= 200` B), `started_at`, `ended_at`, `next_due_by`, `outcome`, and `members` (`array<struct{member, member_result, reason_code, detail}>`, without `max_bytes` on struct fields per `ont-core` `StructType`).
- Action `record_service_pass`: enforces `host_unknown`, `members_empty` (`$members != []`), `ended_before_started` (`ended_at >= started_at`), and `outcome_mismatch` (`outcome == sql_pass_outcome_of(members)`). Granted to `lead` and `watch` only.
- SQL functions: `sql_pass_outcome_of(members) -> string` (`failed` if `>=1` `failed` and `0` `ok`; `degraded` if `>=1` `failed` and `>=1` `ok`; else `ok` — legitimate `skipped`/`expected_offline` yield `ok`; held via `grants[0]` and `lead`) and `sql_service_health(service?) -> array<struct{service, last_outcome, last_ended_at, last_ok_at, next_due_by, silent, failed_reasons, repeated_failed_reasons}>` (sub-day UTC `silent` via `ont_day(:now)` arithmetic without `printf %02d`, `failed_reasons` from latest pass, `repeated_failed_reasons` in both last 2 passes; granted to `lead`, `watch`, and `grants[0]`). `sql_work_brief` is unchanged.
- Criterion 3 (7-day pass-integrity read): count `service_pass` rows where `outcome = 'ok'` and any member has `member_result = 'failed'` (must be `0`).
- `ontology/migrate` knows version 52 (`HIGHEST = 52`, `52: empty_step`); `51 52` carries nothing and `52 53` exits 2 (`unknown_pair`). `ontology/rehearsal.sh` installs `work@52` and ends with `v52 ont-sql rehearsal: ok`.

## Version 53: `rule` grant and `dispatch` `sql_service_health` (`ais-rule-uid`)

Version 52 remains pinned at `7b325273:ontology/work.schema.json`, sha256 `6e674af9266badaad6d0288c7b2c2461c06907f7b055a77e6741b21bc4813287`.
Version 53 adds additive, non-breaking grant updates (`designs/neon-ais-wave3-design-20261218.md` section 2.3; finding `ohb-dispatch-sql-service-health-grant-20261219`):

- Adds 14th grant `role: "rule"` (right after `train`; `grants[0]` stays unchanged with all 39 `work` functions) holding all `work` functions (including `sql_service_health`) and narrow non-gate rule actions: `ask_question`, `block_wave`, `open_finding`, `record_use`, `reopen_finding`, `see_finding_again`. Lead-only gates (`approve_unit` etc.) stay `lead`-only.
- Adds `sql_service_health` to `dispatch`'s granted functions so `ap status --sql-brief` works under `ONT_ROLE=dispatch`.
- `deploy/roles.json` maps `uid:970` (`ap-rule`) to `["rule"]`; `uid:0` does not gain `rule`.
- `ontology/migrate` knows version 53 (`HIGHEST = 53`, `53: empty_step`); `52 53` carries nothing and `53 54` exits 2 (`unknown_pair`). `ontology/rehearsal.sh` installs `work@53` and ends with `v53 ont-sql rehearsal: ok`.

## Version 54: G1 review lineage and additive telemetry hooks

Version 53 remains pinned at `d9daf04c:ontology/work.schema.json`, sha256 `14917743e6dc7f6da9d7926da557b8a88a6dddc2b6b0095634b6b9a995288253`.
Version 54 adds G1 review lineage enforcement and additive telemetry hooks prior to the PG17 schema freeze:

- `start_unit_review.submission_criteria` `subject_required`: keeps `page` requiring `$unit` and `plan` requiring `$intent`, and requires `packet`, `integrated`, `integration`, and `design` reviews to name `$unit` or `$intent` (except `kind: "packet"` with `author_family: "dependabot"`).
- `close_unit_review.submission_criteria` `session_required`: requires `$session` whenever `$verdict != "abandoned"` and any of `$unit`, `$review.unit`, or `$review.intent` is present (preserving `writer_cannot_review` and leaving `abandoned` closes unobstructed).
- `run` gains optional `trace_id` (`string`, `max_bytes: 128`); `start_run` gains optional `trace_id`; `record_session` gains optional `effort` (`string`, `max_bytes: 20`), `settled_usd_micros` (`integer`), and `trace_id` (`string`, `max_bytes: 128`); `extend_session` gains optional `effort` (`string`, `max_bytes: 20`) and `settled_usd_micros` (`integer`), each mapped in its rule.
- `sql_cost_by_role` compares against `substr(:since, 1, 10)` and `substr(:until, 1, 10)` so both `YYYY-MM-DD` and RFC3339 timestamps evaluate identically on SQLite and PostgreSQL.
- `ontology/migrate` knows version 54 (`HIGHEST = 54`, `54: empty_step`); `53 54` carries nothing and `54 55` exits 2 (`unknown_pair`). `ontology/rehearsal.sh` installs `work@54` and ends with `v54 ont-sql rehearsal: ok`.

## Version 55: Carbon+Opus-trimmed AP Orchestrator v2 additive migration

Version 54 remains pinned at `2afe3861:ontology/work.schema.json`, sha256 `e9a3afec9febe1aa7c6025a379adb2b783059dba34561d87942a4d6689c2848e`.
Version 55 adds strictly additive, non-breaking fields, criteria, and read-only SQL functions under verified owner Option B order `act-rq-d62e2914460b49ba2e18ea0ebc40d0d2` (zero `orchestration_plan` event object, zero new single-property setter actions):

- Value types: `request_lane`, `wave_constraint_state`, `automation_rule_mode`.
- `request.lane` (optional, folded into `record_request` and `route_request`).
- `wave.{partition_key, constraint_state}` (optional, folded into `open_wave`, `take_wave`, and `block_wave`).
- `automation_rule.{depends_on_rule, partition_key, paused_reason, auto_paused_at, mode}` (optional, folded into `upsert_automation_rule`, with `depends_on_rule` typed as `{"ref": "automation_rule"}`). Adds `submission_criteria` `self_dependency_forbidden`, `cooldown_negative`, `depends_on_rule_unknown`, and `mode_enabled_mismatch` (checked when `$mode` is supplied; checking stored `$automation_rule.mode` when `$mode` is omitted is tracked as a follow-up) on `upsert_automation_rule`. When `mode` is `active` it supersedes any prior `paused_reason`/`auto_paused_at` text (`paused_reason=""` blanks the text).
- `install.{duration_seconds, deliver_wait_seconds, build_seconds}` (optional integers, folded into `close_install`, with `duration_negative` submission criterion rejecting negative values).
- `withdraw_question.submission_criteria` adds `user_question_cannot_be_withdrawn` rejecting withdrawal when `$question.to == "user"` (Opus `PRE-01`).
- Read-only SQL functions `sql_forest_brief()` and `sql_orchestrator_queue()` (no raw PG views), added alphabetically to `grants[0]`, `lead`, `rule`, `dispatch`, and `watch`.
- `ontology/migrate` knows version 55 (`HIGHEST = 55`, `55: empty_step`); `54 55` carries nothing and `55 56` exits 2 (`unknown_pair`). `ontology/rehearsal.sh` installs `work@55` and ends with `v55 ont-sql rehearsal: ok`.

## Version 56: Pacing policy, suppression brakes, and offload_archive lifecycle

Version 55 remains pinned at `04a6c3fe:ontology/work.schema.json`, sha256 `f76a1cf9e526c05c575ef2b8edfb324a374c6f34cdc47606028c1d50acff9d8c`.
Version 56 adds strictly additive, non-breaking schema support for `rs-pacing-policy`, `od-suppression` (D4 automated-start brake), and `offload_archive` (`specs/ap/archive.md` R25/R28/R29/R30/R35/R36/R39/R41), incorporating all Opus Round 3 fixes (`MF-A`–`MF-C`, `SF-A`–`SF-D`, `Nit`):

- Value types: `daily_cap_pct_val` (`integer` `1..=100`), `suppression_scope` (`host|intent|wave|unit|pool`), `suppression_status` (`active|ended`), `archive_state` (`uploading|abandoned|uploaded|verified|restorable|planned|pruned|closed`), `archive_class_kind` (all R5/R41 retention classes), and `md5_hex` (`^[0-9a-f]{32}$`).
- `credit_pool` gains optional `daily_cap_pct` (`daily_cap_pct_val`), folded into `upsert_credit_pool` (which gains criterion `credit_pool_priority_negative`, `priority >= 0`); existing `soft_used_pct`, `hard_used_pct`, and `reserve_floor_pct` remain the single source of truth.
- New object type `suppression` (keyed by `$action_id`): timed automated-start brake (`set_suppression`, `end_suppression`, granted to `lead` and `rule` only; writes `created_by`/`ended_by` from `$actor.role` and `ended_at` from `$now`).
- New object type `offload_archive` (native key `/native_key`): immutable `word_target` (`ap-archive:<class>:<id>`, `SF-A`), `dir_count` and `unresolved_hold_count` integers (lengths of `log.jsonl` arrays, no path arrays, `MF-C`), `remote_name` (mapped from `log.jsonl` `remote_object`, avoiding `vague_name`). Actions: `import_offload_archive` (lead-only, required ref `archive` per `MF-B`, writes `updated_at: "$now"`), `record_offload_archive` (lead/watch, monotonic, immutable `word_target`, refuses non-`uploading -> abandoned` per `SF-D`), `prune_offload_archive` (lead-only, atomic `owner_word` consumption bound to `$archive.word_target`), `close_offload_archive` (lead-only, bound to the same consumed `owner_word` and `$archive.word_target`).
- SQL functions: `sql_active_suppressions`, `sql_archives_pending_prune`, `sql_pace`, and `sql_pool_daily_share` (using implicit `:now` and portable SQLite/PG SQL).
- `sql_next_units` patched on the real 3-level `q`/`a`/`u` query (`MF-A`): adds `sup_key` (`constraint='suppressed'`, right after `held`), `reserve_key` (`constraint='pool_reserve'`, right after `pool_hard`), and `soft_busy` (in-flight `u2.state = 'running'` matching `json_extract(u2.implementer, '$.runtime')`) to both `decision` and `constraint`/`blocker`, keeping `pool_hard` and `pool_soft` intact.
- Grants (`SF-B`): `offload_archive` and `suppression` added to base `read` and action-bearing roles; all 4 new functions added to `grants[0]`, `lead`, and `rule`; `sql_active_suppressions` and `sql_pace` added to `dispatch`; `sql_archives_pending_prune` and `record_offload_archive` added to `watch`; `import_offload_archive`, `prune_offload_archive`, and `close_offload_archive` stay `lead`-only.
- `ontology/migrate` knows version 56 (`HIGHEST = 56`, `56: empty_step`); `55 56` carries nothing and `56 57` exits 2 (`unknown_pair`). `ontology/rehearsal.sh` installs `work@56` and ends with `v56 ont-sql rehearsal: ok`.

## Version 57: Top-3 PG17 hotspot rewrites and Ontology Decision Ladder (`D1`/`D3`/`D5`)

Version 56 remains pinned at `806f8151:ontology/work.schema.json`, sha256 `49ff87703e10af03629a971b2c5d956a978ef48ab3a8801c6bb03c8736144a62`.
Version 57 is strictly additive and non-breaking (`breaking: false, uncovered: []`; 28 object types, 104 actions, 47 functions = 43 SQL + 4 program, 14 grant entries):

- **Top-3 PG17 hotspot rewrites (exact `work@56` output parity):**
  - `sql_work_brief`: eliminates correlated/scalar subqueries in favor of 5 constant-structure joins (`intent`, grouped `unit`, `hold`, `finding`, `credit_pool`).
  - `sql_write_set_overlap`: pre-filters active units with non-null `write_set` and joins `repo` + cross-intent before `json_each`.
  - `sql_wave_exceptions`: folds 6 disjoint unit-state exceptions into 1 `CASE` arm (`10 -> 5` `UNION ALL` arms) with exact `work@56` parity across `merge_refused`, `install_failed` (`m.installed_at IS NOT NULL`), `finding_open` (`f.unit` or `f.subject`, detail `u._key`), and `question_due` (strict `<`).
- **D1 `sql_ontology_governance_metrics(since, until)`:** 6 windowed `[since, until)` cohorts over `object_*` views (`decisions_recorded` is a count returning `rate_bps` `10000` or `-1`; `merge_landed` uses `outcome = 'landed'`, `outcome = 'withdrawn'` exempt; case-sensitive `substr(u.use, 1, 5) = 'none:'`; zero `NULL`s).
- **D3 `ready_unit` `objective_use_required`:** rejects missing, `""`, `"none:"`, and `"none: "` on `objective` drafts (`none: [case1, case2]` form); synced with `READY_CRITERIA` (12 items in exact schema order) and readiness-time trim check (`objective_use_present`) in `crates/ap/src/unit/object.rs` (`ready()` and `program_first()`, the only `ap` `ready_unit` paths) so stored `"none:   "` / whitespace-only values are refused on normal `ap` ready and review paths.
- **D5 `sql_decisions_due([kind], [after_subject])`:** bounded priority queue (`LIMIT 80`, `detail` truncated to `substr(..., 1, 64)`, `answer_bytes: 262144` accommodating `Id::validate` 512-byte keys while keeping `<=100`-byte-subject pages `<= 58 KB <= 65,536 B`; `ORDER BY` branches on `:kind IS NOT NULL` so page 1 and continuation share identical `(kind, subject)` order; case-sensitive `substr(u.use, 1, 5) != 'none:'`; `coalesce(i.status, '')` prevents dropping `use_owed` on NULL intent status; `question_due` covers all open questions; future-window suppressions ending within 24h stay `expiring_24h` priority 3; `after_subject` fails closed without `kind`; `recommended_action` names verified `work@57` actions only).
- **Grants:** both new read-only functions added to `grants[0]` (`base`), `lead`, and `rule` (`47` functions = `43` SQL + `4` program).
- `ontology/migrate` knows version 57 (`HIGHEST = 57`, `57: empty_step`); `56 57` carries nothing and `57 58` exits 2 (`unknown_pair`). `ontology/rehearsal.sh` reconstructs pinned `work@56`, installs `work@57`, verifies FX-1..FX-7, and ends with `v57 ont-sql rehearsal: ok`.

## Version 60: the front door, judged decisions and the third design round

Additive and not breaking. Owner orders: `act-rq-fcf665dd20cfd524336728041aff2f8b`, `act-rq-f1305108e1642520c6bf006d1dbf5d23`.

- `sql_front_door([directory], [limit])` answers what to do next and what waits for the owner, in the order it is
  printed, as rows of `section`, `key`, `text` (at most 200 bytes), `at` and `rank`:
  - `intent`: every confirmed or assumed intent, those of `directory` first, then the newest activity (a time of the
    intent, its criteria, units or decisions). The text is the first line of its notes that begins with `next`, or
    with `parked`, and the counts of its criteria.
  - `owner`: open questions to the user, then requests that nobody routed within an hour, those with one reading as one
    row with their count; the oldest first.
  - `broken`: open findings that say something fails now. These are the urgent ones, and those of severity `act` of the
    detectors `watch:*`, because `ap watch` closes such a finding once its passes no longer see it. Not
    `watch:bypass-audit` and `watch:compliance`: they speak of an event that is over. Findings of one detector with the
    same words before the first colon are one row. Then the last merge of a pull request when it closed within three
    days without landing (the store does not know whether the pull request is still open), and the last install of a
    target when it did not succeed.
  - `hold`: the active holds. `more`: what the limit, the drafts, the other findings and the due decisions add up to.
- A decision can be judged. `record_decision` takes `expected`, `undo` and `due_at`; `set_decision_expectation` gives them,
  once, to a decision recorded without them; `judge_decision` (role `lead`) writes `outcome` (`held`, `failed`,
  `unclear`), `outcome_note` and `outcome_at`. A second judgement needs `reason`. `sql_decisions_due` lists the decisions
  that are due and not judged first (kind `judge_decision`, priority 0).
- `start_unit_review` refuses a plan or design review of an intent with `design_rounds_spent` when two versions (heads) of
  it were reviewed since its last amendment, the review's `head` is not already one of them, and no decision of kind
  `approval_with_reason` names it after the last of those versions was first closed. So a second reader of an already
  reviewed version is no new round, and each further round is decided on its own. `sql_design_rounds_spent(intent, [head])`
  answers it beforehand.
- `note_intent` stamps `intent.noted_at`; `sql_work_brief` lists assumed intents too, the newest activity first.
- `check_run`, `record_check_run`, `sql_ci_flow` and `sql_waste` say that nothing writes check runs since pull request 958.
- `ontology/migrate` carries nothing for the pair `59 60`.
