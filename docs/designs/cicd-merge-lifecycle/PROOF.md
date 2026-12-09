# Proof of the candidate work@34 on the engine (2026-12-09, synthetic data only)

Candidate: `make_v34.py v33.json v34.json merge_queue.sql merge_flow.sql` (v33 = lifecycle-platform 41c8d019
`ontology/work.schema.json`, sha256 56ea63e4). v34 sha256 29a5bcf4.
- `ont schema check v34.json`: clean, checked against academy_memory, academy_read, work; pin version 34.
- `ont --sql-store store schema plan v34.json`: breaking no, uncovered 0, 30 changes, plan_sha256 f100ab54 (`plan-v34.md`).
- `run_proof.py` builds a scratch store from nothing (v33 installed by file, then v34 through its plan; `roles.json` admits
  lead, measure, deliver, dispatch and train for uid:0), seeds a synthetic request, intent and accepting packet reviews,
  and applies each case with `ont --sql-store store --now <t> action apply` under the role that would apply it. The store
  is a directory of the task directory, outside Git; nothing here reads or writes the host's store.
- Not proven here: `mark_merge_installed` (it needs an install of an indexed installed file; its criteria have the
  forms of M1 to M4) and the worker of `ap merge` (code of unit 3).

A refusal shows its code and the failed criteria. Engine ont 0.1.0 e3c39c05.


M1 the trunk, the queue and its refusals (roles lead and train)

    request_merge (lead): REFUSED submission_criteria ["unknown_trunk"]
    declare_trunk (lead): applied
    request_merge (lead): applied
    request_merge (lead): REFUSED submission_criteria ["merge_open"]
    request_merge (lead): REFUSED submission_criteria ["review_not_accepting"]
    request_merge (lead): applied
    request_merge (lead): applied
    fn sql_merge_queue: [{"mode": "", "pull_request": 1, "queued_at": "2026-12-09T12:02:00Z", "status": "queued", "trunk": "synthetic/repo:main"}, {"mode": "", "pull_request": 2, "queued_at": "2026-12-09T12:02:10Z", "status": "queued", "trunk": "synthetic/repo:main"}, {"mode": "", "pull_request": 3, "queued_at": "2026-12-09T12:02:20Z", "status": "queued", "trunk": "synthetic/repo:main"}]

M2 one merge holds the trunk; the order of the requests; only the train starts (the stale-base merge of pull request 544 as a refusal)

    start_merge (train): REFUSED submission_criteria ["not_first"]
    start_merge (lead): REFUSED not_granted
    start_merge (train): REFUSED submission_criteria ["base_moved"]
    start_merge (train): applied
    start_merge (train): REFUSED submission_criteria ["trunk_busy"]
    sync_trunk (train): REFUSED submission_criteria ["trunk_busy"]
    close_merge (train): REFUSED submission_criteria ["landed_needs_commit"]
    close_merge (train): applied
    trunk.tip is the merged commit: True
    start_merge (train): REFUSED submission_criteria ["base_moved"]
    start_merge (train): applied
    close_merge (train): applied
    trunk.tip unchanged after a failed check: True ; merge B: {'status': 'closed', 'outcome': 'check_failed'}

M3 an overlap on a guarded path waits for a Lead and does not block the queue

    start_merge (train): REFUSED submission_criteria ["overlap_needs_approval"]
    refuse_merge (train): REFUSED submission_criteria ["outcome_not_a_refusal"]
    refuse_merge (train): applied
    request_merge (lead): applied
    start_merge (train): applied
    close_merge (train): applied

M4 a hold on the trunk (the setting "Do not merge"), a withdrawal, a sync after a merge outside the train

    set_hold (lead): applied
    request_merge (lead): REFUSED submission_criteria ["held"]
    (hold kept; a second trunk shows the rest)
    declare_trunk (lead): applied
    request_merge (dispatch): applied
    withdraw_merge (dispatch): applied
    sync_trunk (train): applied
    trunk 2 tip is the synced commit: True

M5 two trains at once: exactly one start is applied

    two start_merge of two merges queued in the same second, applied at once: ['applied', 'refused submission_criteria ["trunk_busy"]']

M7 a check of the hosting service as a check_run on the host github (role measure)

    declare_host (lead): applied
    record_check_run (measure): applied
    record_check_run (measure): applied

M6 the flow as a function (role lead)

    fn sql_merge_queue: [{"mode": "machine_merge", "pull_request": 21, "queued_at": "2026-12-09T12:30:10Z", "status": "started", "trunk": "synthetic/race:main"}, {"mode": "", "pull_request": 20, "queued_at": "2026-12-09T12:30:10Z", "status": "queued", "trunk": "synthetic/race:main"}]
    fn sql_merge_flow: [{"count": 2, "key": "success", "measure": "check_seconds", "seconds": 800}, {"count": 2, "key": "not_installed", "measure": "install_seconds", "seconds": 0}, {"count": 1, "key": "check_failed/machine_merge", "measure": "merges", "seconds": 420}, {"count": 2, "key": "landed/machine_merge", "measure": "merges", "seconds": 840}, {"count": 1, "key": "needs_approval/none", "measure": "merges", "seconds": 0}, {"count": 1, "key": "withdrawn/none", "measure": "merges", "seconds": 0}, {"count": 1, "key": "guarded", "measure": "overlap", "seconds": 0}, {"count": 1, "key": "none", "measure": "overlap", "seconds": 0}, {"count": 2, "key": "landed", "measure": "queued_seconds", "seconds": 120}]
    fn sql_merge_flow (role dispatch): "REFUSED not_granted"

Measures of W0 (2026-12-07T14:30Z to 2026-12-09T14:30Z), re-runnable from this directory:
- `measure.py <since> <until> [--live]`: merges, re-levels, pull-request and push runs, superseded minutes, checks by
  host, deliver refusals, merged to installed (M1 to M4 of the record).
- `mt.py <repository>`: `git merge-tree` against the tree of every merge and re-level commit (63 of 63; 30 of 33, 3 conflicts).
- `overlap.py <repository> <since> <until>`: files changed by a pull request and by main meanwhile (9 of 45 merges).
- `lang.py <repository> <since> <until>`: the language classes each merge changed (15 of 45 without Rust or engine).
- `c5.py`: accepting packet reviews before the merge (30 of 45, 6 of 18, 0 of 6); `sleeps.py <since> <until>`: waiting calls of Lead sessions.
