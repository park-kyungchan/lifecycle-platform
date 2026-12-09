#!/usr/bin/env python3
"""Candidate work@33 from work@32 for wave 2 (rows G, W, L). Synthetic proof only. Usage: make_v33.py v32.json v33.json"""
import json, sys
s = json.load(open(sys.argv[1]))
assert s["version"] == 32
s["version"] = 33
vt, ot, at, lt, fn = s["value_types"], s["object_types"], s["action_types"], s["link_types"], s["functions"]

# ---- G: the owner's word for each High or irreversible act ----
vt["act_class"] = {"base": "string", "enum": ["key_custody", "deletion", "hold_lift", "secret_removal", "bypass_merge", "host_install"]}
vt["owner_word_status"] = {"base": "string", "enum": ["granted", "used", "revoked"]}
ot["owner_word"] = {
  "description": "The owner's own word for one High or irreversible act: a verified request, granted once for one named act, used once by that act.",
  "owner": "ontology", "primary_key": {"from": "$action_id"}, "title": "act_class",
  "properties": {
    "request": {"type": {"ref": "request"}, "required": True, "description": "The user's message that gives the word; words_verified true, current."},
    "act_class": {"type": {"value_type": "act_class"}, "required": True, "description": "The class of the act the word allows."},
    "hold": {"type": {"ref": "hold"}, "required": False, "description": "The hold the word lets lift (act_class hold_lift)."},
    "target": {"type": "string", "required": False, "max_bytes": 300, "description": "The off-store target in words (a repository secret's name, a path, a pull request); never a value."},
    "artifact": {"type": {"ref": "installed_artifact"}, "required": False, "description": "The installed file a host_install word lets start_install change."},
    "status": {"type": {"value_type": "owner_word_status"}, "required": True, "description": "granted, used by its act, or revoked."},
    "granted_at": {"type": {"value_type": "utc_time"}, "required": True},
    "used_at": {"type": {"value_type": "utc_time"}, "required": False},
    "revoke_reason": {"type": "string", "required": False, "max_bytes": 600}}}
ot["hold"]["properties"]["lifted_at"] = {"type": {"value_type": "utc_time"}, "required": False, "description": "When lift_hold applied (version 33)."}
ot["hold"]["properties"]["lift_word"] = {"type": {"ref": "owner_word"}, "required": False, "description": "The owner's word that lifted the hold (version 33)."}
ot["install"]["properties"]["owner_word"] = {"type": {"ref": "owner_word"}, "required": False, "description": "The owner's word for an install a Lead starts (version 33)."}
lt["owner_word_request"] = {"from": "owner_word", "via": "request", "to": "request", "cardinality": "many_to_one", "names": {"forward": "owner_word_request", "reverse": "request_owner_words"}}
lt["owner_word_hold"] = {"from": "owner_word", "via": "hold", "to": "hold", "cardinality": "many_to_one", "names": {"forward": "owner_word_hold", "reverse": "hold_owner_words"}}
lt["owner_word_artifact"] = {"from": "owner_word", "via": "artifact", "to": "installed_artifact", "cardinality": "many_to_one", "names": {"forward": "owner_word_artifact", "reverse": "artifact_owner_words"}}
lt["hold_lift_word"] = {"from": "hold", "via": "lift_word", "to": "owner_word", "cardinality": "many_to_one", "names": {"forward": "hold_lift_word", "reverse": "word_lifted_holds"}}
lt["install_owner_word"] = {"from": "install", "via": "owner_word", "to": "owner_word", "cardinality": "many_to_one", "names": {"forward": "install_owner_word", "reverse": "word_installs"}}

LEAD = {"code": "not_the_lead", "message": "Only the Lead does this: apply it with the role lead.", "all": [{"actor": {"role": "lead"}}]}
at["grant_owner_word"] = {
  "description": "The Lead records the owner's own word for one High or irreversible act: one verified, current request grounds one word, for one named act.",
  "parameters": {
    "request": {"type": {"ref": "request"}, "required": True},
    "act_class": {"type": {"value_type": "act_class"}, "required": True},
    "hold": {"type": {"ref": "hold"}, "required": False},
    "target": {"type": "string", "required": False, "max_bytes": 300},
    "artifact": {"type": {"ref": "installed_artifact"}, "required": False}},
  "submission_criteria": [
    LEAD,
    {"code": "request_unknown", "message": "Name an existing request (ap request list).", "all": [{"exists": "$request"}]},
    {"code": "unknown_artifact", "message": "Choose an indexed installed file.", "none": [{"all": [{"present": "$artifact"}, {"none": [{"exists": "$artifact"}]}]}]},
    {"code": "words_unverified", "message": "The words must be read from the session record (ap request supersede with words_from).", "all": [{"eq": ["$request.words_verified", True]}, {"present": "$request.record"}]},
    {"code": "request_not_current", "message": "A superseded request gives no word.", "all": [{"eq": ["$request.status", "current"]}]},
    {"code": "request_kind", "message": "Only an order, a decision or an answer gives a word.", "all": [{"in": ["$request.kind", ["order", "decision", "answer"]]}]},
    {"code": "word_given_already", "message": "This request already grounds a granted or used word: one message, one act; ask the owner for a word for this act.", "none": [{"linked": {"from": "$request", "link": "request_owner_words", "where": {"all": [{"ne": ["status", "revoked"]}]}}}]},
    {"code": "act_unnamed", "message": "Name the act once: a hold for hold_lift; an installed file or a target for host_install; a target for the others.", "any": [
      {"all": [{"eq": ["$act_class", "hold_lift"]}, {"present": "$hold"}, {"none": [{"present": "$target"}, {"present": "$artifact"}]}]},
      {"all": [{"eq": ["$act_class", "host_install"]}, {"none": [{"present": "$hold"}]}, {"any": [{"all": [{"present": "$artifact"}, {"none": [{"present": "$target"}]}]}, {"all": [{"present": "$target"}, {"none": [{"present": "$artifact"}]}]}]}]},
      {"all": [{"in": ["$act_class", ["key_custody", "deletion", "secret_removal", "bypass_merge"]]}, {"present": "$target"}, {"none": [{"present": "$hold"}, {"present": "$artifact"}]}]}]},
    {"code": "hold_not_active", "message": "Choose an active hold.", "none": [{"all": [{"present": "$hold"}, {"ne": ["$hold.status", "active"]}]}]},
    {"code": "word_before_hold", "message": "The word must be said after the hold was set.", "none": [{"all": [{"present": "$hold"}, {"lt": ["$request.said_at", "$hold.set_at"]}]}]}],
  "rules": [{"create_object": "owner_word", "set": {"request": "$request", "act_class": "$act_class", "hold": "$hold", "target": "$target", "artifact": "$artifact", "status": "granted", "granted_at": "$now"}}]}
at["revoke_owner_word"] = {
  "description": "The Lead revokes a granted word that will not be used.",
  "parameters": {"owner_word": {"type": {"ref": "owner_word"}, "required": True}, "reason": {"type": "string", "required": True, "max_bytes": 600}},
  "submission_criteria": [LEAD, {"code": "word_not_granted", "message": "Choose a granted word no install has used.", "all": [{"exists": "$owner_word"}, {"eq": ["$owner_word.status", "granted"]}, {"none": [{"linked": {"from": "$owner_word", "link": "word_installs"}}]}]}],
  "rules": [{"modify_object": "owner_word", "set": {"status": "revoked", "revoke_reason": "$reason"}}]}
at["use_owner_word"] = {
  "description": "Record that an off-store act (key custody, deletion, secret removal, bypass merge, a hand install) is done now under its granted word; the engine checks the word, not the act.",
  "parameters": {"owner_word": {"type": {"ref": "owner_word"}, "required": True}, "act_class": {"type": {"value_type": "act_class"}, "required": True}, "target": {"type": "string", "required": True, "max_bytes": 300}},
  "submission_criteria": [
    LEAD,
    {"code": "word_not_granted", "message": "Choose a granted word no install has used.", "all": [{"exists": "$owner_word"}, {"eq": ["$owner_word.status", "granted"]}, {"none": [{"linked": {"from": "$owner_word", "link": "word_installs"}}]}]},
    {"code": "word_other_act", "message": "The word is for another act class.", "all": [{"eq": ["$owner_word.act_class", "$act_class"]}]},
    {"code": "in_store_act", "message": "A hold is lifted by lift_hold with its word.", "all": [{"ne": ["$act_class", "hold_lift"]}]},
    {"code": "word_other_target", "message": "The word names another target.", "all": [{"present": "$owner_word.target"}, {"eq": ["$owner_word.target", "$target"]}]}],
  "rules": [{"modify_object": "owner_word", "set": {"status": "used", "used_at": "$now"}}]}

lh = at["lift_hold"]
lh["parameters"]["owner_word"] = {"type": {"ref": "owner_word"}, "required": True, "description": "The owner's word for this lift (grant_owner_word)."}
lh["submission_criteria"] += [
  {"code": "word_not_granted", "message": "Lifting a hold needs the owner's word: ap request the owner's message, grant_owner_word, then lift_hold with it.", "all": [{"exists": "$owner_word"}, {"eq": ["$owner_word.status", "granted"]}]},
  {"code": "word_other_act", "message": "The word is for another act class.", "all": [{"eq": ["$owner_word.act_class", "hold_lift"]}]},
  {"code": "word_other_hold", "message": "The word names another hold.", "all": [{"present": "$owner_word.hold"}, {"eq": ["$owner_word.hold", "$hold"]}]}]
lh["rules"] = [{"modify_object": "hold", "set": {"status": "lifted", "lift_reason": "$reason", "lift_word": "$owner_word", "lifted_at": "$now"}},
               {"modify_object": "owner_word", "set": {"status": "used", "used_at": "$now"}}]

si = at["start_install"]
si["parameters"]["owner_word"] = {"type": {"ref": "owner_word"}, "required": False, "description": "The owner's word, when the install is not ap deliver's (role deliver)."}
si["submission_criteria"].append(
  {"code": "install_needs_word", "message": "An install outside ap deliver needs the owner's word (act_class host_install, granted).",
   "any": [{"actor": {"role": "deliver"}}, {"all": [{"present": "$owner_word"}, {"exists": "$owner_word"}, {"eq": ["$owner_word.status", "granted"]}, {"eq": ["$owner_word.act_class", "host_install"]}, {"present": "$owner_word.artifact"}, {"eq": ["$owner_word.artifact", "$target"]}, {"none": [{"linked": {"from": "$owner_word", "link": "word_installs"}}]}]}]})
si["rules"][0]["set"]["owner_word"] = "$owner_word"
# A modify rule on the optional word refuses the deliver path (invalid_parameter, proof/wave-2/PROOF.md): the word of an
# install is consumed by the link install.owner_word (criterion word_installs above), not by a status change.

at["supersede_request"]["submission_criteria"].append({"code": "request_grounds_word", "message": "This request grounds an owner's word: revoke the word first (revoke_owner_word), or leave the request as it is.", "none": [{"linked": {"from": "$request", "link": "request_owner_words", "where": {"all": [{"ne": ["status", "revoked"]}]}}}]})

# ---- W: review families, check_run writer, timeouts ----
ot["run"]["properties"]["duration_seconds"] = {"type": "integer", "required": False, "description": "Whole seconds from the run record's start to its end, written by close_run's caller (version 33): native SQL cannot subtract two UTC texts."}
ot["run"]["properties"]["end_state"] = {"type": "string", "required": False, "max_bytes": 40, "description": "The end state of the stage record a measured run (state session) was read from: ok, timeout, cut, killed... (version 33)."}
rs = at["record_session"]
rs["parameters"]["end_state"] = {"type": "string", "required": False, "max_bytes": 40}
rs["parameters"]["duration_seconds"] = {"type": "integer", "required": False}
rs["rules"][0]["set"]["end_state"] = "$end_state"
rs["rules"][0]["set"]["duration_seconds"] = "$duration_seconds"
ot["unit"]["properties"]["merged_at"] = {"type": {"value_type": "utc_time"}, "required": False, "description": "When merge_unit applied; complete_unit leaves it (version 33)."}
at["merge_unit"]["rules"][0]["set"]["merged_at"] = "$now"
at["close_run"]["parameters"]["duration_seconds"] = {"type": "integer", "required": False}
at["close_run"]["rules"][0]["set"]["duration_seconds"] = "$duration_seconds"
vt["model_family"] = {"base": "string", "enum": ["anthropic", "google", "openai"]}
rv = ot["review"]["properties"]
rv["runtime"] = {"type": "string", "required": False, "max_bytes": 40, "description": "The CLI of the reviewer (version 33)."}
rv["family"] = {"type": {"value_type": "model_family"}, "required": False, "description": "The reviewer's model family (version 33)."}
rv["author_run"] = {"type": {"ref": "run"}, "required": False, "description": "The run that wrote the head under review, when ap unit run knows it (version 33)."}
rv["author_family"] = {"type": {"value_type": "model_family"}, "required": False, "description": "The author's model family (version 33)."}
lt["review_author_run"] = {"from": "review", "via": "author_run", "to": "run", "cardinality": "many_to_one", "names": {"forward": "review_author_run", "reverse": "run_reviews"}}
sr = at["start_unit_review"]
for k, t in [("runtime", {"type": "string", "required": False, "max_bytes": 40}), ("family", {"type": {"value_type": "model_family"}, "required": False}),
             ("author_run", {"type": {"ref": "run"}, "required": False}), ("author_family", {"type": {"value_type": "model_family"}, "required": False})]:
    sr["parameters"][k] = t
    sr["rules"][0]["set"][k] = "$" + k

cr = ot["check_run"]["properties"]
cr["exit_code"]["required"] = False
cr["exit_code"]["description"] = "Process exit status (124 on timeout); absent when the check did not run to an exit (version 33)."
cr["reason"] = {"type": "string", "required": False, "max_bytes": 100, "description": "Why the check ran on this host instead of the pc (checks.jsonl reason), version 33."}
cr["reported_by"] = {"type": "string", "required": False, "max_bytes": 40, "description": "Who reported the check (checks.jsonl reported_by), version 33."}
rc = at["record_check_run"]
rc["description"] = "Record one repository check execution on a host; the ingest of checks.jsonl in the hourly measure pass (role measure) is its operational writer."
rc["parameters"]["exit_code"]["required"] = False
rc["parameters"]["ended_at"] = {"type": {"value_type": "utc_time"}, "required": True}
rc["parameters"]["reason"] = {"type": "string", "required": False, "max_bytes": 100}
rc["parameters"]["reported_by"] = {"type": "string", "required": False, "max_bytes": 40}
rc["submission_criteria"].append({"code": "unknown_host", "message": "Name a declared host (declare_host).", "none": [{"all": [{"present": "$host"}, {"none": [{"exists": "$host"}]}]}]})
rc["rules"][0]["set"].update({"ended_at": "$ended_at", "reason": "$reason", "reported_by": "$reported_by"})

WASTE_SQL = open(sys.argv[3]).read() if len(sys.argv) > 3 else None
fn["sql_waste"] = {"kind": "sql", "description": "The waste measures of a window of UTC times [since, until): timeout, cut and killed runs and their seconds, reviews by family pair, checks by host and fallback (version 33).",
  "parameters": {"since": {"type": "string", "required": True}, "until": {"type": "string", "required": True}, "intent": {"type": "string", "required": False}},
  "returns": {"array": {"struct": {"measure": "string", "key": "string", "count": "integer", "seconds": "integer"}}},
  "sql": WASTE_SQL, "answer_bytes": 65536}
fn["sql_owner_words"] = {"kind": "sql", "description": "Owner's words of a window: granted, used, revoked, and High acts applied in the store with and without a word (version 33).",
  "parameters": {"since": {"type": "string", "required": True}, "until": {"type": "string", "required": True}},
  "returns": {"array": {"struct": {"measure": "string", "key": "string", "count": "integer"}}},
  "sql": open(sys.argv[4]).read() if len(sys.argv) > 4 else None, "answer_bytes": 65536}
fn["sql_relevels"] = {"kind": "sql", "description": "For units merged in a window: packet reviews and carried accepts per merged unit (row L's measure, lower bound) (version 33).",
  "parameters": {"since": {"type": "string", "required": True}, "until": {"type": "string", "required": True}},
  "returns": {"struct": {"merged_units": "integer", "packet_reviews": "integer", "carried_reviews": "integer"}},
  "sql": open(sys.argv[5]).read() if len(sys.argv) > 5 else None, "answer_bytes": 4096}

for g in s["grants"]:
    if "check_run" in g["read"]: g["read"].append("owner_word")
    if "check_run" in g["derive"]: g["derive"].append("owner_word")
    if g.get("role") == "lead":
        g["actions"] += ["grant_owner_word", "revoke_owner_word", "use_owner_word"]
        g["functions"] += ["sql_waste", "sql_owner_words", "sql_relevels"]
    if g.get("role") in ("dispatch", "deliver", "watch", "measure"):
        g["functions"] += ["share", "cost"]
    if g.get("role") == "measure":
        g["actions"].append("record_check_run")
        g["functions"] += ["sql_waste", "sql_relevels"]
    for k in ("actions", "functions", "read", "derive"):
        g[k] = sorted(set(g[k]))
json.dump(s, open(sys.argv[2], "w"), indent=2, ensure_ascii=False)
open(sys.argv[2], "a").write("\n")
