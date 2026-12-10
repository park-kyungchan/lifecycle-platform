#!/usr/bin/env python3
"""Candidate work@34 from work@33 for the merge and CI/CD life cycle (intent cicd-merge-lifecycle). Synthetic proof only.
Usage: make_v34.py v33.json v34.json merge_queue.sql merge_flow.sql ci_flow.sql write_set_overlap.sql"""
import json, sys
s = json.load(open(sys.argv[1]))
assert s["version"] == 33
s["version"] = 34
vt, ot, at, lt, fn = s["value_types"], s["object_types"], s["action_types"], s["link_types"], s["functions"]
C = {"value_type": "commit_or_digest"}
T = {"value_type": "utc_time"}
N = {"value_type": "nonempty_text"}

# ---- Data: the trunk (the shared object of every merge) and the merge (one attempt to land one reviewed head) ----
vt["merge_status"] = {"base": "string", "enum": ["queued", "started", "closed"]}
vt["merge_mode"] = {"base": "string", "enum": ["up_to_date", "machine_merge"]}
vt["merge_outcome"] = {"base": "string", "enum": ["pending", "landed", "conflict", "check_failed", "head_moved", "review_missing", "base_moved", "needs_approval", "held", "withdrawn", "failed"]}
ot["trunk"] = {
  "description": "The protected branch of one repository that merges land on, keyed <owner>/<name>:<branch>. Every merge writes it: its tip is the commit the next merge must be built on.",
  "owner": "ontology", "implements": ["subject"], "primary_key": {"from": "/native_key"}, "title": "repository",
  "properties": {
    "repository": {"type": N, "required": True, "max_bytes": 200, "description": "owner/name."},
    "branch": {"type": N, "required": True, "max_bytes": 200, "description": "The branch name, main."},
    "tip": {"type": C, "required": True, "description": "The commit of the branch as the last landed or synced merge left it."},
    "active_merge": {"type": {"ref": "merge"}, "required": False, "description": "The one started merge that holds the trunk: written by start_merge, cleared by close_merge. The shared object every start writes."},
    "declared_at": {"type": T, "required": True}}}
ot["merge"] = {
  "description": "One attempt to land one reviewed head of a pull request on a trunk: requested (queued), started when it takes the trunk, closed after a read of the real branch.",
  "owner": "ontology", "primary_key": {"from": "$action_id"}, "title": "repository",
  "properties": {
    "trunk": {"type": {"ref": "trunk"}, "required": True, "description": "The trunk the head lands on."},
    "repository": {"type": N, "required": True, "max_bytes": 200},
    "pull_request": {"type": "integer", "required": True},
    "head": {"type": C, "required": True, "description": "The reviewed head: the second parent of the merge commit."},
    "review": {"type": {"ref": "review"}, "required": True, "description": "The closed accepting packet review of exactly head."},
    "head_branch": {"type": N, "required": True, "max_bytes": 200, "description": "The pull request's branch name at the request: part of the candidate's subject."},
    "detail": {"type": "string", "required": False, "max_bytes": 100, "description": "A code beside the outcome of a refusal or a close (head_in_trunk, external_merge, check_time)."},
    "unit": {"type": {"ref": "unit"}, "required": False},
    "intent": {"type": {"ref": "intent"}, "required": False},
    "requested_by": {"type": N, "required": True, "max_bytes": 200, "description": "The session or stage that asked."},
    "approved_by": {"type": N, "required": False, "max_bytes": 200, "description": "The Lead session that read an overlap on a guarded path and approved it (role lead only)."},
    "approval_reason": {"type": N, "required": False, "max_bytes": 600, "description": "Why the Lead approved the overlap."},
    "status": {"type": {"value_type": "merge_status"}, "required": True},
    "queued_at": {"type": T, "required": True},
    "mode": {"type": {"value_type": "merge_mode"}, "required": False, "description": "up_to_date: the trunk's tip is an ancestor of head. machine_merge: the candidate is the clean machine merge of tip and head."},
    "base": {"type": C, "required": False, "description": "The trunk's tip the candidate was built on."},
    "candidate": {"type": C, "required": False, "description": "The candidate commit: parents base and head, the candidate tree, a fixed identity and date, so that the same inputs give the same commit after a restart."},
    "candidate_tree": {"type": C, "required": False, "description": "The tree git merge-tree gives for base and head; the landed commit's tree."},
    "relevels": {"type": "integer", "required": False, "description": "Re-level commits (merges of the trunk) on the pull request's own first-parent line, counted when the candidate is built."},
    "permitted_at": {"type": T, "required": False, "description": "When permit_landing applied: the review, the holds and the unit were read again right before the landing."},
    "overlap_files": {"type": "integer", "required": False, "description": "Files changed both by the pull request and on the trunk since its merge base."},
    "overlap_guarded": {"type": "boolean", "required": False, "description": "Whether one of those files matches a guarded pattern of the policy."},
    "queued_seconds": {"type": "integer", "required": False, "description": "Seconds from queued to started, written by the train."},
    "started_at": {"type": T, "required": False},
    "check_conclusion": {"type": "string", "required": False, "max_bytes": 40, "description": "The required check's conclusion on the candidate, or reused when the head's own passed check stands for the same tree."},
    "check_seconds": {"type": "integer", "required": False},
    "outcome": {"type": {"value_type": "merge_outcome"}, "required": True, "description": "pending until the merge closes; then how it closed."},
    "merged_commit": {"type": C, "required": False},
    "landing_seconds": {"type": "integer", "required": False, "description": "Seconds from started to closed."},
    "closed_at": {"type": T, "required": False},
    "install": {"type": {"ref": "install"}, "required": False, "description": "The first closed install whose commit holds merged_commit (ap deliver)."},
    "install_seconds": {"type": "integer", "required": False, "description": "Seconds from landed to that install's close."},
    "installed_at": {"type": T, "required": False}}}
def link(name, frm, via, to, rev):
    lt[name] = {"from": frm, "via": via, "to": to, "cardinality": "many_to_one", "names": {"forward": name, "reverse": rev}}
link("merge_trunk", "merge", "trunk", "trunk", "trunk_merges")
link("trunk_active_merge", "trunk", "active_merge", "merge", "active_on_trunks")
link("merge_review", "merge", "review", "review", "review_merges")
link("merge_for_unit", "merge", "unit", "unit", "unit_merge_requests")
link("merge_install", "merge", "install", "install", "install_merges")

# The required check on GitHub is the same real-world entity as a check on a host: one more host (github), a few more facts.
for k, v in {"repository": {"type": "string", "required": False, "max_bytes": 200, "description": "owner/name, for a check of the hosting service (version 34)."},
             "head": {"type": C, "required": False, "description": "The commit the check ran for (version 34)."},
             "event": {"type": "string", "required": False, "max_bytes": 40, "description": "pull_request, push or merge candidate (version 34)."},
             "external_id": {"type": "string", "required": False, "max_bytes": 100, "description": "The run's id on the hosting service: one object a run and job (version 34)."},
             "conclusion": {"type": "string", "required": False, "max_bytes": 40, "description": "success, failure, cancelled or skipped (version 34)."},
             "queued_seconds": {"type": "integer", "required": False, "description": "Seconds from created to started (version 34)."},
             "pull_request": {"type": "integer", "required": False, "description": "The pull request the check ran for, when one (version 34)."},
             "run_kind": {"type": "string", "required": False, "max_bytes": 10, "description": "run for a whole workflow run, job for one of its jobs: sums take one kind (version 34)."}}.items():
    ot["check_run"]["properties"][k] = v
    at["record_check_run"]["parameters"][k] = {x: y for x, y in v.items() if x != "description"}
    at["record_check_run"]["rules"][0]["set"][k] = "$" + k

# ---- Action: one business operation each ----
TRAIN = {"code": "not_the_train", "message": "Only the merge train does this: apply it with the role train.", "all": [{"actor": {"role": "train"}}]}
ACCEPT = {"code": "review_not_accepting", "message": "A merge needs the closed accepting packet review of exactly head, of this pull request, in repository.",
          "all": [{"exists": "$review"}, {"eq": ["$review.status", "closed"]}, {"present": "$review.verdict"}, {"eq": ["$review.verdict", "accept"]}, {"eq": ["$review.kind", "packet"]},
                  {"present": "$review.repository"}, {"eq": ["$review.repository", "$repository"]}, {"eq": ["$review.head", "$head"]},
                  {"present": "$review.pull_request"}, {"eq": ["$review.pull_request", "$pull_request"]}]}
SAME_FAMILY = {"code": "review_same_family", "message": "A merge needs a review whose model family and whose author's family are recorded and differ.",
               "all": [{"exists": "$review"}, {"present": "$review.family"}, {"present": "$review.author_family"}, {"ne": ["$review.family", "$review.author_family"]}]}
UNIT_OK = {"code": "unit_not_accepted", "message": "A unit's merge needs the accepted unit at this head.",
           "none": [{"all": [{"present": "$unit"}, {"none": [{"all": [{"exists": "$unit"}, {"in": ["$unit.state", ["accepted"]]}, {"present": "$unit.head"}, {"eq": ["$unit.head", "$head"]}]}]}]}]}
UNIT_APPROVED = {"code": "not_approved", "message": "The Lead approves this head first (approve_unit): the unit's class is contract or effect.",
                 "none": [{"all": [{"present": "$unit"}, {"exists": "$unit"}, {"in": ["$unit.class", ["contract", "effect"]]}, {"none": [{"all": [{"present": "$unit.approved_head"}, {"eq": ["$unit.approved_head", "$head"]}]}]}]}]}
REVIEW_FRESH = {"code": "head_not_reviewed", "message": "The review must have started after the unit's last amendment.",
                "none": [{"all": [{"present": "$unit"}, {"exists": "$unit"}, {"present": "$unit.amended_at"}, {"none": [{"gt": ["$review.started_at", "$unit.amended_at"]}]}]}]}
OWN = {"code": "parameters_differ", "message": "Give the merge's own review, unit and intent.",
       "all": [{"eq": ["$merge.review", "$review"]},
               {"any": [{"all": [{"present": "$unit"}, {"present": "$merge.unit"}, {"eq": ["$merge.unit", "$unit"]}]}, {"none": [{"present": "$unit"}, {"present": "$merge.unit"}]}]},
               {"any": [{"all": [{"present": "$intent"}, {"present": "$merge.intent"}, {"eq": ["$merge.intent", "$intent"]}]}, {"none": [{"present": "$intent"}, {"present": "$merge.intent"}]}]}]}
STILL_ACCEPT = {"code": "review_not_accepting", "message": "The review is no longer the closed accept (revoked since the request).",
                "all": [{"exists": "$review"}, {"eq": ["$review.status", "closed"]}, {"present": "$review.verdict"}, {"eq": ["$review.verdict", "accept"]}]}
UNIT_AT_HEAD = {"code": "unit_not_accepted", "message": "The unit left the accepted state or its head moved.",
                "none": [{"all": [{"present": "$unit"}, {"none": [{"all": [{"exists": "$unit"}, {"in": ["$unit.state", ["accepted"]]}, {"present": "$unit.head"}, {"eq": ["$unit.head", "$merge.head"]}]}]}]}]}
UNIT_HELD = {"code": "unit_held", "message": "An active hold names the merge's unit or intent: wait for its condition, then lift_hold.",
             "none": [{"all": [{"present": "$unit"}, {"linked": {"from": "$unit", "link": "subject_holds", "where": {"all": [{"eq": ["status", "active"]}]}}}]},
                      {"all": [{"present": "$intent"}, {"linked": {"from": "$intent", "link": "subject_holds", "where": {"all": [{"eq": ["status", "active"]}]}}}]}]}
HELD = {"code": "held", "message": "An active hold names this trunk: wait for its condition, then lift_hold.",
        "none": [{"linked": {"from": "$trunk", "link": "subject_holds", "where": {"all": [{"eq": ["status", "active"]}]}}}]}
OF_TRUNK = {"code": "trunk_differs", "message": "Give the merge's own trunk.", "all": [{"exists": "$merge"}, {"exists": "$trunk"}, {"eq": ["$merge.trunk", "$trunk"]}]}
at["declare_trunk"] = {
  "description": "Declare the trunk of a repository once, with its tip as read from the hosting service.",
  "parameters": {"trunk": {"type": {"ref": "trunk"}, "required": True}, "repository": {"type": N, "required": True, "max_bytes": 200},
                 "branch": {"type": N, "required": True, "max_bytes": 200}, "tip": {"type": C, "required": True}},
  "submission_criteria": [{"code": "trunk_exists", "message": "This trunk is declared: its tip moves by close_merge and sync_trunk only.", "none": [{"exists": "$trunk"}]}],
  "rules": [{"create_or_modify_object": "trunk", "set": {"repository": "$repository", "branch": "$branch", "tip": "$tip", "declared_at": "$now"}}]}
at["request_merge"] = {
  "description": "Ask that a reviewed head of a pull request lands on a trunk: the merge is queued; the train starts it in the order of the requests.",
  "parameters": {"trunk": {"type": {"ref": "trunk"}, "required": True}, "repository": {"type": N, "required": True, "max_bytes": 200},
                 "pull_request": {"type": "integer", "required": True}, "head": {"type": C, "required": True}, "review": {"type": {"ref": "review"}, "required": True},
                 "unit": {"type": {"ref": "unit"}, "required": False}, "intent": {"type": {"ref": "intent"}, "required": False},
                 "head_branch": {"type": N, "required": True, "max_bytes": 200},
                 "requested_by": {"type": N, "required": True, "max_bytes": 200}, "approved_by": {"type": N, "required": False, "max_bytes": 200},
                 "approval_reason": {"type": N, "required": False, "max_bytes": 600}},
  "submission_criteria": [
    {"code": "unknown_trunk", "message": "Name a declared trunk (declare_trunk).", "all": [{"exists": "$trunk"}, {"eq": ["$trunk.repository", "$repository"]}]},
    ACCEPT, SAME_FAMILY, HELD, UNIT_HELD,
    {"code": "approval_not_the_leads", "message": "Only the Lead approves an overlap on a guarded path, with its session and its reason.",
     "none": [{"all": [{"any": [{"present": "$approved_by"}, {"present": "$approval_reason"}]}, {"none": [{"all": [{"actor": {"role": "lead"}}, {"present": "$approved_by"}, {"present": "$approval_reason"}]}]}]}]},
    {"code": "already_landed", "message": "This head of this pull request has landed on this trunk.",
     "none": [{"linked": {"from": "$trunk", "link": "trunk_merges", "where": {"all": [{"eq": ["pull_request", "$pull_request"]}, {"eq": ["head", "$head"]}, {"eq": ["outcome", "landed"]}]}}}]},
    UNIT_APPROVED, REVIEW_FRESH,
    {"code": "unit_intent_required", "message": "A unit of the lane objective names its intent.",
     "none": [{"all": [{"present": "$unit"}, {"exists": "$unit"}, {"eq": ["$unit.lane", "objective"]}, {"none": [{"all": [{"present": "$intent"}, {"present": "$unit.intent"}, {"eq": ["$unit.intent", "$intent"]}]}]}]}]},
    {"code": "merge_open", "message": "This pull request already has a queued or started merge: withdraw it or wait for its close.",
     "none": [{"linked": {"from": "$trunk", "link": "trunk_merges", "where": {"all": [{"eq": ["pull_request", "$pull_request"]}, {"in": ["status", ["queued", "started"]]}]}}}]},
    UNIT_OK],
  "rules": [{"create_object": "merge", "set": {"trunk": "$trunk", "repository": "$repository", "pull_request": "$pull_request", "head": "$head", "review": "$review", "head_branch": "$head_branch",
             "unit": "$unit", "intent": "$intent", "requested_by": "$requested_by", "approved_by": "$approved_by", "approval_reason": "$approval_reason", "status": "queued", "outcome": "pending", "queued_at": "$now"}}]}
at["start_merge"] = {
  "description": "The train takes the trunk for the oldest queued merge, with the candidate it built on the trunk's tip. Refused while another merge holds the trunk or when the tip is not the base the candidate was built on.",
  "parameters": {"merge": {"type": {"ref": "merge"}, "required": True}, "trunk": {"type": {"ref": "trunk"}, "required": True}, "review": {"type": {"ref": "review"}, "required": True},
                 "unit": {"type": {"ref": "unit"}, "required": False}, "intent": {"type": {"ref": "intent"}, "required": False},
                 "mode": {"type": {"value_type": "merge_mode"}, "required": True}, "base": {"type": C, "required": True}, "candidate": {"type": C, "required": True}, "candidate_tree": {"type": C, "required": True},
                 "overlap_files": {"type": "integer", "required": True}, "overlap_guarded": {"type": "boolean", "required": True}, "relevels": {"type": "integer", "required": True}, "queued_seconds": {"type": "integer", "required": True}},
  "submission_criteria": [
    TRAIN, OF_TRUNK,
    {"code": "merge_not_queued", "message": "Choose a queued merge.", "all": [{"eq": ["$merge.status", "queued"]}]},
    OWN, STILL_ACCEPT, UNIT_HELD, UNIT_AT_HEAD,
    {"code": "trunk_busy", "message": "Another merge holds this trunk: wait for its close.", "none": [{"present": "$trunk.active_merge"}]},
    {"code": "base_moved", "message": "The trunk's tip is not the base of this candidate: build the candidate again on the tip.", "all": [{"eq": ["$trunk.tip", "$base"]}]},
    {"code": "not_first", "message": "An older merge is queued on this trunk: the train starts merges in the order of the requests.",
     "none": [{"linked": {"from": "$trunk", "link": "trunk_merges", "where": {"all": [{"eq": ["status", "queued"]}, {"lt": ["queued_at", "$merge.queued_at"]}]}}}]},
    {"code": "overlap_needs_approval", "message": "The pull request and the trunk both changed a guarded file: a Lead reads the overlap and approves (request_merge with approved_by).",
     "none": [{"all": [{"eq": ["$overlap_guarded", True]}, {"none": [{"present": "$merge.approved_by"}]}]}]},
    HELD],
  "rules": [{"modify_object": "merge", "set": {"status": "started", "mode": "$mode", "base": "$base", "candidate_tree": "$candidate_tree", "overlap_files": "$overlap_files",
             "overlap_guarded": "$overlap_guarded", "relevels": "$relevels", "candidate": "$candidate", "queued_seconds": "$queued_seconds", "started_at": "$now"}},
            {"modify_object": "trunk", "set": {"active_merge": "$merge"}}]}
at["permit_landing"] = {
  "description": "The train reads the store again right before the landing: the merge is started on this trunk, its review is still the closed accept, and no active hold names the trunk, the unit or the intent. Only a permitted merge lands.",
  "parameters": {"merge": {"type": {"ref": "merge"}, "required": True}, "trunk": {"type": {"ref": "trunk"}, "required": True}, "review": {"type": {"ref": "review"}, "required": True},
                 "unit": {"type": {"ref": "unit"}, "required": False}, "intent": {"type": {"ref": "intent"}, "required": False}},
  "submission_criteria": [
    TRAIN, OF_TRUNK,
    {"code": "merge_not_started", "message": "Choose the started merge of this trunk.", "all": [{"eq": ["$merge.status", "started"]}, {"present": "$trunk.active_merge"}, {"eq": ["$trunk.active_merge", "$merge"]}]},
    OWN, STILL_ACCEPT, HELD, UNIT_HELD, UNIT_AT_HEAD],
  "rules": [{"modify_object": "merge", "set": {"permitted_at": "$now"}}]}
at["close_merge"] = {
  "description": "The train closes a started merge after a read of the real branch: landed moves the trunk's tip to the merged commit; any other outcome leaves the tip.",
  "parameters": {"merge": {"type": {"ref": "merge"}, "required": True}, "trunk": {"type": {"ref": "trunk"}, "required": True},
                 "outcome": {"type": {"value_type": "merge_outcome"}, "required": True}, "merged_commit": {"type": C, "required": False},
                 "check_conclusion": {"type": "string", "required": False, "max_bytes": 40}, "check_seconds": {"type": "integer", "required": False},
                 "landing_seconds": {"type": "integer", "required": True}, "detail": {"type": "string", "required": False, "max_bytes": 100}},
  "submission_criteria": [
    TRAIN, OF_TRUNK,
    {"code": "merge_not_started", "message": "Choose a started merge.", "all": [{"eq": ["$merge.status", "started"]}]},
    {"code": "outcome_not_a_close", "message": "A started merge closes as landed, check_failed, base_moved, review_missing, held or failed.", "all": [{"in": ["$outcome", ["landed", "check_failed", "base_moved", "review_missing", "held", "failed"]]}]},
    {"code": "landed_not_permitted", "message": "landed follows permit_landing.", "any": [{"ne": ["$outcome", "landed"]}, {"present": "$merge.permitted_at"}]},
    {"code": "landed_needs_check", "message": "landed names the passed check of the candidate tree.", "any": [{"ne": ["$outcome", "landed"]}, {"all": [{"present": "$check_conclusion"}, {"eq": ["$check_conclusion", "success"]}]}]},
    {"code": "landed_not_the_candidate", "message": "A machine merge lands as its recorded candidate commit and as no other.",
     "any": [{"ne": ["$outcome", "landed"]}, {"ne": ["$merge.mode", "machine_merge"]}, {"all": [{"present": "$merged_commit"}, {"present": "$merge.candidate"}, {"eq": ["$merged_commit", "$merge.candidate"]}]}]},
    {"code": "landed_needs_commit", "message": "landed names the merged commit; another outcome names none.",
     "any": [{"all": [{"eq": ["$outcome", "landed"]}, {"present": "$merged_commit"}]}, {"all": [{"ne": ["$outcome", "landed"]}, {"none": [{"present": "$merged_commit"}]}]}]}],
  "rules": [{"modify_object": "merge", "set": {"outcome": "$outcome", "merged_commit": "$merged_commit", "check_conclusion": "$check_conclusion", "check_seconds": "$check_seconds",
             "landing_seconds": "$landing_seconds", "detail": "$detail", "status": "closed", "closed_at": "$now"}},
            {"clear_reference": {"object_type": "trunk", "property": "active_merge"}},
            {"modify_object": "trunk", "set": {"tip": "$merged_commit"}}]}
at["refuse_merge"] = {
  "description": "The train closes a queued merge it cannot start (a conflict, a moved head, a missing review, a guarded overlap without approval), so that it does not block the merges behind it.",
  "parameters": {"merge": {"type": {"ref": "merge"}, "required": True}, "outcome": {"type": {"value_type": "merge_outcome"}, "required": True},
                 "overlap_files": {"type": "integer", "required": False}, "overlap_guarded": {"type": "boolean", "required": False}, "detail": {"type": "string", "required": False, "max_bytes": 100}},
  "submission_criteria": [TRAIN,
    {"code": "merge_not_queued", "message": "Choose a queued merge.", "all": [{"exists": "$merge"}, {"eq": ["$merge.status", "queued"]}]},
    {"code": "outcome_not_a_refusal", "message": "A queued merge closes as conflict, head_moved, review_missing, needs_approval, held or failed.", "all": [{"in": ["$outcome", ["conflict", "head_moved", "review_missing", "needs_approval", "held", "failed"]]}]}],
  "rules": [{"modify_object": "merge", "set": {"outcome": "$outcome", "overlap_files": "$overlap_files", "overlap_guarded": "$overlap_guarded", "detail": "$detail", "status": "closed", "closed_at": "$now"}}]}
at["withdraw_merge"] = {
  "description": "The requester or the Lead withdraws a queued merge.",
  "parameters": {"merge": {"type": {"ref": "merge"}, "required": True}, "requested_by": {"type": N, "required": True, "max_bytes": 200}},
  "submission_criteria": [{"code": "merge_not_queued", "message": "Only a queued merge is withdrawn; a started one ends by the train.", "all": [{"exists": "$merge"}, {"eq": ["$merge.status", "queued"]}]},
                          {"code": "not_the_requester", "message": "The one that requested the merge withdraws it, or the Lead.", "any": [{"actor": {"role": "lead"}}, {"eq": ["$merge.requested_by", "$requested_by"]}]}],
  "rules": [{"modify_object": "merge", "set": {"outcome": "withdrawn", "status": "closed", "closed_at": "$now"}}]}
at["sync_trunk"] = {
  "description": "The train records a tip that the branch got outside the train (a break-glass merge), read from the hosting service, while no merge holds the trunk.",
  "parameters": {"trunk": {"type": {"ref": "trunk"}, "required": True}, "tip": {"type": C, "required": True}},
  "submission_criteria": [TRAIN, {"code": "unknown_trunk", "message": "Name a declared trunk.", "all": [{"exists": "$trunk"}]},
                          {"code": "trunk_busy", "message": "A merge holds this trunk.", "none": [{"present": "$trunk.active_merge"}]}],
  "rules": [{"modify_object": "trunk", "set": {"tip": "$tip"}}]}
at["mark_merge_installed"] = {
  "description": "ap deliver names the closed install that holds a landed merge's commit.",
  "parameters": {"merge": {"type": {"ref": "merge"}, "required": True}, "install": {"type": {"ref": "install"}, "required": False}, "install_seconds": {"type": "integer", "required": True}},
  "submission_criteria": [{"code": "merge_not_landed", "message": "Choose a landed merge not yet marked installed.", "all": [{"exists": "$merge"}, {"eq": ["$merge.outcome", "landed"]}, {"none": [{"present": "$merge.installed_at"}]}]},
                          {"code": "install_not_closed", "message": "An install, when named, is closed and installed (a repository ap deliver only checks out names none).",
                           "none": [{"all": [{"present": "$install"}, {"none": [{"all": [{"exists": "$install"}, {"eq": ["$install.status", "closed"]}, {"eq": ["$install.outcome", "installed"]}]}]}]}]}],
  "rules": [{"modify_object": "merge", "set": {"install": "$install", "install_seconds": "$install_seconds", "installed_at": "$now"}}]}

# ---- Logic: the queue and the flow as native SQL ----
fn["sql_merge_queue"] = {"kind": "sql", "description": "The queued and started merges of every trunk, in the order the train takes them (version 34).",
  "parameters": {}, "returns": {"array": {"struct": {"trunk": "string", "merge": "string", "pull_request": "integer", "status": "string", "queued_at": "string", "mode": "string"}}}, "answer_bytes": 65536,
  "sql": open(sys.argv[3]).read().strip()}
fn["sql_merge_flow"] = {"kind": "sql", "description": "The merges closed in a window of UTC times [since, until): by outcome and mode, their seconds queued, checking and landing, to install, and how many waited over 15 and 30 minutes for the install (version 34).",
  "parameters": {"since": {"type": "string", "required": True}, "until": {"type": "string", "required": True}, "repository": {"type": "string", "required": False}},
  "returns": {"array": {"struct": {"measure": "string", "key": "string", "count": "integer", "seconds": "integer"}}}, "answer_bytes": 65536,
  "sql": open(sys.argv[4]).read().strip()}
fn["sql_ci_flow"] = {"kind": "sql", "description": "The checks of the hosting service that ended in a window [since, until): seconds by event and conclusion, and the seconds of pull-request checks whose head is not the head its pull request landed with (version 34).",
  "parameters": {"since": {"type": "string", "required": True}, "until": {"type": "string", "required": True}, "repository": {"type": "string", "required": False}},
  "returns": {"array": {"struct": {"measure": "string", "key": "string", "count": "integer", "seconds": "integer"}}}, "answer_bytes": 65536,
  "sql": open(sys.argv[5]).read().strip()}
fn["sql_write_set_overlap"] = {"kind": "sql", "description": "Pairs of open units of different intents whose write sets hold the same pattern or one's pattern is a directory of the other's path (version 34).",
  "parameters": {}, "returns": {"array": {"struct": {"unit": "string", "other_unit": "string", "intent": "string", "other_intent": "string", "pattern": "string"}}}, "answer_bytes": 65536,
  "sql": open(sys.argv[6]).read().strip()}

w = fn["sql_waste"]["sql"]; old = "FROM object_check_run AS c WHERE c.ended_at >= :since AND c.ended_at < :until AND :intent IS NULL GROUP BY key"
assert old in w
fn["sql_waste"]["sql"] = w.replace(old, "FROM object_check_run AS c WHERE c.ended_at >= :since AND c.ended_at < :until AND :intent IS NULL AND coalesce(c.run_kind, 'run') = 'run' GROUP BY key")

# ---- Security: a role for the train; the requester roles; deliver marks installs ----
READ_NEW = ["merge", "trunk"]
train = None
for g in s["grants"]:
    for k in ("read", "derive"):
        if g.get(k) and "install" in g[k]: g[k] = sorted(set(g[k]) | set(READ_NEW))
    r = g.get("role")
    if r == "lead":
        g["actions"] = sorted(set(g["actions"]) | {"declare_trunk", "request_merge", "withdraw_merge", "start_merge", "permit_landing", "close_merge", "refuse_merge", "sync_trunk", "mark_merge_installed"})
        g["functions"] = sorted(set(g["functions"]) | {"sql_merge_queue", "sql_merge_flow", "sql_ci_flow", "sql_write_set_overlap"})
    if r == "dispatch":
        g["actions"] = sorted(set(g["actions"]) | {"request_merge", "withdraw_merge"}); g["functions"] = sorted(set(g["functions"]) | {"sql_merge_queue", "sql_write_set_overlap"})
    if r == "deliver":
        g["actions"] = sorted(set(g["actions"]) | {"mark_merge_installed"})
    if r == "measure":
        g["functions"] = sorted(set(g["functions"]) | {"sql_merge_queue", "sql_merge_flow", "sql_ci_flow"})
    if r == "watch":
        train = json.loads(json.dumps(g))
        # the brief (ap status --sql-brief) reads with the role watch by default: it reads the overlaps and the queue
        g["functions"] = sorted(set(g["functions"]) | {"sql_merge_queue", "sql_write_set_overlap"})
train["role"] = "train"
train["actions"] = ["close_merge", "merge_unit", "open_finding", "permit_landing", "refuse_merge", "start_merge", "sync_trunk"]
train["functions"] = ["sql_merge_flow", "sql_merge_queue"]
# the role train stands with the service roles (after measure), before the stage roles
s["grants"].insert([g.get("role") for g in s["grants"]].index("measure") + 1, train)
s["views"]["merge_queue"] = {"object_type": "merge", "args": [], "filter": {"all": [{"in": ["status", ["queued", "started"]]}]}, "order": [{"property": "queued_at", "direction": "asc"}],
  "columns": [{"header": "Queued", "property": "queued_at"}, {"header": "Repository", "property": "repository"}, {"header": "PR", "property": "pull_request"},
              {"header": "Status", "property": "status"}, {"header": "Mode", "property": "mode"}, {"header": "By", "property": "requested_by"}]}
json.dump(s, open(sys.argv[2], "w"), indent=1, ensure_ascii=False); open(sys.argv[2], "a").write("\n")
