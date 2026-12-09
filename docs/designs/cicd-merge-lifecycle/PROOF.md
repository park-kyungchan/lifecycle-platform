# Proof of the candidate work@34 on the engine (2026-12-09, synthetic data only), revision 4

Revision 2 answers the attack `design-review/a1.md` (verdict repair): the trunk's `active_merge` written by the start,
`permit_landing` before a landing, a close that stands alone, the Lead's grants with a criterion for the train, an
approval only from the Lead, the review's pull request and family, the trunk declared once. Its counterexamples are
cases below: a stage that approves its own overlap, a review of another pull request, a review revoked and a hold set
while the check runs, a close with an outcome that is no close, a second declare. Revision 3 answers round 2
(`a2.md`): a merge keeps the outcome pending until it closes; landed needs a passed check and, for a machine merge, the
recorded candidate; a landed head is refused again; the start reads the review and the unit; both review families are
required; the requester or the Lead withdraws; an install is marked with or without an install object; `sql_waste`
counts a run of the hosting service once. Revision 4 answers the plan review: the role watch, with which the brief
reads, is granted `sql_write_set_overlap` and `sql_merge_queue` (M9).

Candidate: `make_v34.py v33.json v34.json merge_queue.sql merge_flow.sql ci_flow.sql write_set_overlap.sql` (v33 =
lifecycle-platform 41c8d019 `ontology/work.schema.json`, sha256 56ea63e4). v34 sha256 323c8371.
- `ont schema check v34.json`: clean, checked against academy_memory, academy_read, work; pin version 34.
- `ont --sql-store store schema plan v34.json`: breaking no, uncovered 0, 35 changes, plan_sha256 768bb240 (`plan-v34.md`).
- `run_proof.py` builds a scratch store from nothing (v33 installed by file, then v34 through its plan; `roles.json` admits
  lead, measure, deliver, dispatch and train for uid:0), seeds a synthetic request, intent and accepting packet reviews,
  and applies each case with `ont --sql-store store --now <t> action apply` under the role that would apply it. The store
  is a directory of the task directory, outside Git; nothing here reads or writes the host's store.
- Not proven here: `mark_merge_installed` with an install object (it needs an indexed installed file), the rows of
  `sql_write_set_overlap` (no open unit is seeded; its form passed the engine at check and at run) and the worker of
  `ap merge` (code of unit 5).

A refusal shows its code and the failed criteria. Engine ont 0.1.0 e3c39c05.


M1 the trunk, the queue and the refusals of a request (roles lead, dispatch)

    request_merge (lead): REFUSED submission_criteria ["unknown_trunk"]
    declare_trunk (lead): applied
    declare_trunk (lead): REFUSED submission_criteria ["trunk_exists"]
    request_merge (lead): applied
    request_merge (lead): REFUSED submission_criteria ["merge_open"]
    request_merge (lead): REFUSED submission_criteria ["review_not_accepting"]
    request_merge (lead): REFUSED submission_criteria ["review_not_accepting"]
    request_merge (lead): REFUSED submission_criteria ["review_same_family"]
    request_merge (lead): REFUSED submission_criteria ["review_same_family"]
    request_merge (dispatch): REFUSED submission_criteria ["approval_not_the_leads"]
    request_merge (dispatch): applied
    request_merge (lead): applied
    fn sql_merge_queue: [[1, "queued"], [2, "queued"], [3, "queued"]]

M2 one merge holds the trunk; the order of the requests; only the train starts; the stale base of pull request 544 as a refusal

    start_merge (train): REFUSED submission_criteria ["not_first"]
    start_merge (lead): REFUSED submission_criteria ["not_the_train"]
    start_merge (train): REFUSED submission_criteria ["base_moved"]
    start_merge (train): applied
    trunk.active_merge is merge A: True
    start_merge (train): REFUSED submission_criteria ["trunk_busy"]
    sync_trunk (train): REFUSED submission_criteria ["trunk_busy"]
    close_merge (train): REFUSED submission_criteria ["landed_not_permitted"]
    close_merge (train): REFUSED submission_criteria ["outcome_not_a_close"]
    permit_landing (train): REFUSED submission_criteria ["parameters_differ"]
    permit_landing (train): applied
    close_merge (train): REFUSED submission_criteria ["landed_needs_check", "landed_not_the_candidate", "landed_needs_commit"]
    close_merge (train): REFUSED submission_criteria ["landed_not_the_candidate"]
    close_merge (train): REFUSED submission_criteria ["landed_needs_check"]
    close_merge (train): applied
    request_merge (lead): REFUSED submission_criteria ["already_landed"]
    trunk.tip is the merged commit, active_merge cleared: True True
    start_merge (train): REFUSED submission_criteria ["base_moved"]
    start_merge (train): applied
    close_merge (train): applied
    trunk.tip unchanged after a failed check: True ; merge B: {'status': 'closed', 'outcome': 'check_failed'}

M3 an overlap on a guarded path waits for the Lead and does not block the queue

    start_merge (train): REFUSED submission_criteria ["overlap_needs_approval"]
    refuse_merge (train): REFUSED submission_criteria ["outcome_not_a_refusal"]
    refuse_merge (train): applied
    request_merge (lead): REFUSED submission_criteria ["approval_not_the_leads"]
    request_merge (lead): applied
    start_merge (train): applied

M4 between the start and the landing: a revoked review, a hold; the trunk is freed, nothing lands

    revoke_review (lead): applied
    permit_landing (train): REFUSED submission_criteria ["review_not_accepting"]
    close_merge (train): applied
    request_merge (lead): applied
    start_merge (train): applied
    set_hold (lead): applied
    permit_landing (train): REFUSED submission_criteria ["held"]
    close_merge (train): applied
    request_merge (lead): REFUSED submission_criteria ["held"]
    set_hold (lead): applied
    trunk free and tip unchanged: True True

M5 a second trunk: a hold on the intent, a withdrawal, a sync after a merge outside the train

    declare_trunk (lead): applied
    request_merge (lead): REFUSED submission_criteria ["unit_held"]
    request_merge (dispatch): applied
    withdraw_merge (dispatch): REFUSED submission_criteria ["not_the_requester"]
    withdraw_merge (dispatch): applied
    sync_trunk (train): applied
    trunk 2 tip is the synced commit: True

M6 two trains at once: exactly one start is applied

    two start_merge of two merges queued in the same second, applied at once: ['applied', 'refused submission_criteria ["trunk_busy"]']

M7 checks of the hosting service as check_run on the host github (role measure); a run and its job; a superseded head

    declare_host (lead): applied
    record_check_run (measure): applied
    record_check_run (measure): applied
    record_check_run (measure): applied
    record_check_run (measure): applied

M7b a landed merge is marked installed, with and without an install object (role deliver)

    mark_merge_installed (deliver): REFUSED submission_criteria ["merge_not_landed"]
    mark_merge_installed (deliver): applied
    mark_merge_installed (deliver): REFUSED submission_criteria ["merge_not_landed"]
    fn sql_waste checks_by_host (a run of the hosting service once, its job not added): [{"count": 2, "key": "github", "measure": "checks_by_host", "seconds": 855}, {"count": 1, "key": "unknown", "measure": "checks_by_host", "seconds": 456}]

M8 the flow as functions

    fn sql_merge_queue: [{"merge": "act-rq-a3f1a30791f40e5f900b9e39bbfb91ba", "mode": "machine_merge", "pull_request": 21, "queued_at": "2026-12-09T12:30:10Z", "status": "started", "trunk": "synthetic/race:main"}, {"merge": "act-rq-d5c990a963765b9485379dd5e4436c07", "mode": "", "pull_request": 20, "queued_at": "2026-12-09T12:30:10Z", "status": "queued", "trunk": "synthetic/race:main"}]
    fn sql_merge_flow: [{"count": 1, "key": "success", "measure": "check_seconds", "seconds": 400}, {"count": 1, "key": "within_15_min", "measure": "install_seconds", "seconds": 120}, {"count": 1, "key": "check_failed/machine_merge", "measure": "merges", "seconds": 420}, {"count": 1, "key": "held/machine_merge", "measure": "merges", "seconds": 420}, {"count": 1, "key": "landed/machine_merge", "measure": "merges", "seconds": 420}, {"count": 1, "key": "needs_approval/none", "measure": "merges", "seconds": 0}, {"count": 1, "key": "review_missing/machine_merge", "measure": "merges", "seconds": 420}, {"count": 1, "key": "withdrawn/none", "measure": "merges", "seconds": 0}, {"count": 1, "key": "none", "measure": "overlap", "seconds": 0}, {"count": 1, "key": "landed", "measure": "queued_seconds", "seconds": 60}, {"count": 1, "key": "landed", "measure": "relevels", "seconds": 0}]
    fn sql_merge_flow (repository synthetic/other): [{"count": 1, "key": "withdrawn/none", "measure": "merges", "seconds": 0}, {"count": 0, "key": "landed", "measure": "queued_seconds", "seconds": 0}, {"count": 0, "key": "landed", "measure": "relevels", "seconds": 0}]
    fn sql_ci_flow: [{"count": 2, "key": "pull_request/success", "measure": "check_seconds", "seconds": 855}, {"count": 1, "key": "rust/test", "measure": "job_seconds", "seconds": 416}, {"count": 1, "key": "landed_head", "measure": "pull_request_seconds", "seconds": 430}, {"count": 1, "key": "superseded", "measure": "pull_request_seconds", "seconds": 425}]
    fn sql_merge_flow (role dispatch): "REFUSED not_granted"

M9 write sets of open units of two intents that meet

    fn sql_write_set_overlap (no open unit): []
    fn sql_write_set_overlap (role watch, the default role of the brief): []
    fn sql_merge_queue (role watch): rows 2
    fn sql_merge_flow (role watch): "REFUSED not_granted"

Measures of W0 (2026-12-07T14:30Z to 2026-12-09T14:30Z), re-runnable from this directory:
- `measure.py <since> <until> [--live]`: merges, re-levels, pull-request and push runs, superseded minutes, checks by
  host, deliver refusals, merged to installed (M1 to M4 of the record).
- `mt.py <repository>`: `git merge-tree` against the tree of every merge and re-level commit (63 of 63; 30 of 33, 3 conflicts).
- `overlap.py <repository> <since> <until>`: files changed by a pull request and by main meanwhile (9 of 45 merges).
- `lang.py <repository> <since> <until>`: the language classes each merge changed (15 of 45 without Rust or engine).
- `c5.py`: accepting packet reviews before the merge (30 of 45, 6 of 18, 0 of 6); `sleeps.py <since> <until>`: waiting calls of Lead sessions.
