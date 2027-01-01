#!/usr/bin/env bash
# Rehearses the behaviour of ontology/work.schema.json on a new directory store of the engine: every case below
# installs the schema file as it is. An earlier version is never rebuilt here; what a change does to the live data
# is what ontology/try shows.
# Usage: bash ontology/rehearsal.sh /path/to/ont
set -euo pipefail
[[ $# == 1 ]] || { echo 'usage: rehearsal.sh /path/to/ont' >&2; exit 2; }
ont_bin=$(realpath -- "$1")
repo_root=$(cd -- "$(dirname -- "$(realpath "$0")")/.." && pwd -P)
rehearsal_root=$(mktemp -d)
trap 'rm -rf -- "$rehearsal_root"' EXIT
store="$rehearsal_root/store"
mkdir -m 0700 "$store"
unset ONT_AGENT ONT_ROLE

exec python3 -I -B - "$ont_bin" "$repo_root" "$store" <<'PY'
import datetime, hashlib, json, os, subprocess, sys
from pathlib import Path

ONT, REPO, STORE = sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3])
SCHEMA = REPO / "ontology" / "work.schema.json"
ROLES_SRC = REPO / "deploy" / "roles.json"
BASE_ENV = {k: v for k, v in os.environ.items() if k not in ("ONT_AGENT", "ONT_ROLE")}
NOW = 1796000000


def tick(step=10):
    global NOW
    NOW += step
    return NOW


def utc(ts=None):
    return datetime.datetime.fromtimestamp(NOW if ts is None else ts, datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def ont_raw(args, body=None, now=None, role_env=None):
    cmd = [ONT, "--store", str(STORE)] + (["--now", str(now)] if now is not None else []) + args
    env = dict(BASE_ENV, **({"ONT_ROLE": role_env} if role_env is not None else {}))
    p = subprocess.run(cmd, input="" if body is None else json.dumps(body), text=True, capture_output=True, env=env, timeout=60)
    try:
        return p.returncode, json.loads(p.stdout)
    except ValueError as err:
        raise AssertionError(f"ont {args} rc={p.returncode} out={p.stdout!r} err={p.stderr!r}") from err


def ok(args, body=None, now=None, role_env=None):
    rc, out = ont_raw(args, body=body, now=now, role_env=role_env)
    assert rc == 0 and out.get("status") == "ok", f"expected ok {args}: rc={rc} out={out}"
    return out


def fn(name, params, role_env):
    rc, out = ont_raw(["fn", name], body={"parameters": params}, role_env=role_env)
    assert rc == 0 and out.get("function") == name, f"expected fn {name}: rc={rc} out={out}"
    return out["answer"]


def refused(args, code, body=None, now=None, role_env=None, failed=None):
    rc, out = ont_raw(args, body=body, now=now, role_env=role_env)
    assert rc == 2 and out.get("status") == "refused", f"expected refusal {code} {args}: rc={rc} out={out}"
    got = out.get("code") or (out.get("result") or {}).get("code")
    assert got == code, f"expected {code}, got {got} in {out}"
    if failed is not None:
        got_failed = out.get("failed") or (out.get("result") or {}).get("failed") or []
        assert failed in got_failed, f"expected failed {failed}, got {got_failed} in {out}"


def apply(action, rid, params, role="lead", expect="applied"):
    body = {"action_type": action, "request_id": rid, "agent": "rehearsal", "session": "rehearsal-lead", "role": role, "parameters": params}
    res = ok(["action", "apply", "--client", "rehearsal"], body=body, now=tick())["result"]
    assert res["outcome"] == expect, f"{action}/{rid}: {res}"
    return res


def created(res, kind):
    return next(e["id"] for e in res["edits"] if e["id"]["object_type"] == kind and e["change"] == "initial")


# 1. Seed roles.json from deploy/roles.json and install the schema into the fresh directory store.
roles_doc = json.loads(ROLES_SRC.read_text(encoding="utf-8"))["principals"]
assert roles_doc["uid:970"] == ["rule"] and "rule" not in roles_doc["uid:0"], roles_doc
all_roles = sorted(set(roles_doc["uid:0"]) | {"rule"})
principals = {"uid:0": all_roles}
if os.geteuid() != 0:
    principals[f"uid:{os.geteuid()}"] = all_roles
(STORE / "roles.json").write_text(json.dumps({"principals": principals}) + "\n", encoding="utf-8")
(STORE / "roles.json").chmod(0o644)

schema = json.loads(SCHEMA.read_text(encoding="utf-8"))
VERSION = schema["version"]
inst = ok(["schema", "install", str(SCHEMA)])
assert inst["result"]["domain"] == "work" and inst["result"]["version"] == VERSION and (STORE / "work.sqlite").is_file(), inst

desc = ok(["describe"])
assert desc["schema"]["work"]["version"] == VERSION
assert len(desc["result"]["object_types"]) == len(schema["object_types"])
assert len(desc["result"]["action_types"]) == len(schema["action_types"])

plan = ok(["schema", "plan", str(SCHEMA)])
assert plan["breaking"] is False and plan["changes"] == [], plan

# 2. Core request, intent, unit, run, and host lifecycle + idempotency & parameter/criterion refusals.
req_p = {"words": "Rehearse work v30 on ont-sql.", "words_verified": True, "reading": "Verify work@30.",
         "kind": "order", "topic": "rehearsal/v30", "said_at": utc(NOW)}
req_id = created(apply("record_request", "req-1", req_p), "request")
NS = req_id["namespace"]
oid = lambda kind, key: {"object_type": kind, "namespace": NS, "native_key": key}

apply("record_request", "req-1", req_p, expect="already_applied")
refused(["action", "apply", "--client", "rehearsal"], "request_id_reused", now=tick(),
        body={"action_type": "record_request", "request_id": "req-1", "agent": "rehearsal", "session": "rehearsal-lead",
              "role": "lead", "parameters": dict(req_p, topic="other")})
refused(["action", "apply", "--client", "rehearsal"], "invalid_parameter", now=tick(),
        body={"action_type": "record_request", "request_id": "req-bad", "agent": "rehearsal", "session": "rehearsal-lead",
              "role": "lead", "parameters": dict(req_p, kind="not_a_kind")})

intent_id = oid("intent", "rehearsal-v30")
apply("draft_intent", "intent-1", {"intent": intent_id, "origin": req_id, "outcome": "Work v30 rehearsal passes.", "first_user": "Rehearsal."})
apply("add_criterion", "crit-1", {"intent": intent_id, "statement": "All SQL functions answer.", "check": "bash ontology/rehearsal.sh /usr/local/bin/ont"})
yes_id = created(apply("record_request", "req-yes", dict(req_p, kind="answer", words="Confirmed.", said_at=utc(NOW + 5))), "request")
apply("route_request", "route-yes", {"request": yes_id, "subject": intent_id})
apply("confirm_intent", "confirm-1", {"intent": intent_id, "by": yes_id})
host_id = oid("host", "pc")
apply("declare_host", "host-pc", {"host": host_id, "node": "pc-tailnet", "machine": "linux-x86_64"})
eval_p = {"suite": "intake", "target_model": "fixture-model", "effort": "high",
          "passed": 10, "failed": 0, "stopped": 0, "score_bps": 10000, "cost_usd_micros": 150000}
apply("record_eval_run", "eval-1", eval_p, role="measure")

# 4. Role grant & missing-object refusals.
if os.geteuid() == 0:
    refused(["action", "apply", "--client", "rehearsal"], "not_granted", now=tick(),
            body={"action_type": "record_eval_run", "request_id": "eval-denied", "agent": "rehearsal", "session": "rehearsal-watch", "role": "watch",
                  "parameters": eval_p})
    refused(["action", "apply", "--client", "rehearsal"], "role_not_admitted", now=tick(),
            body={"action_type": "record_request", "request_id": "req-unlisted", "agent": "rehearsal", "session": "rehearsal-x", "role": "nobody", "parameters": req_p})
else:
    with open(os.environ.get("CHECK_SKIPS") or os.devnull, "a", encoding="utf-8") as skips: skips.write("rehearsal-actor-role\n")

# 5. View: intents_open.
v_intents = ok(["render"], body={"view": "intents_open", "args": {}})
v_intents = v_intents.get("result", v_intents)
assert v_intents["rows"] == 1 and "rehearsal-v30" in v_intents["markdown"], v_intents
fn_host = fn("sql_check_host", {"host": "pc"}, "deliver")
assert fn_host == {"host": "pc", "declared": True, "answers": False, "free": False, "active_holds": 0, "admitted": True}, fn_host
apply("set_hold", "hold-pc", {"subject": host_id, "effect": "dispatch", "until": "rehearsal complete"})
fn_host_held = fn("sql_check_host", {"host": "pc"}, "deliver")
assert fn_host_held["active_holds"] == 1 and fn_host_held["admitted"] is False, fn_host_held

def owing_intent(key):
    i = oid("intent", key)
    apply("draft_intent", key + "-draft", {"intent": i, "origin": req_id, "outcome": "An intent of the rehearsal.", "first_user": "Rehearsal."})
    crit = created(apply("add_criterion", key + "-crit", {"intent": i, "statement": "Its unit was used.", "check": "bash ontology/rehearsal.sh /usr/local/bin/ont"}), "criterion")
    yes = created(apply("record_request", key + "-yes", dict(req_p, kind="answer", words="Confirmed.", said_at=utc(NOW + 6))), "request")
    apply("route_request", key + "-route", {"request": yes, "subject": i})
    apply("confirm_intent", key + "-confirm", {"intent": i, "by": yes})
    return i, crit

def fields(id_):
    head = ok(["get"], body={"id": id_})["result"]["objects"][0]["observations"][-1]["fields"]
    return {k: v.get("value") for k, v in head.items()}

fields_of = fields

def lead_refused(action, rid, params, failed):
    refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed=failed,
            body={"action_type": action, "request_id": rid, "agent": "rehearsal", "session": "rehearsal-lead",
                  "role": "lead", "parameters": params})

def as_role(role, action, rid, params, code, failed=None):
    refused(["action", "apply", "--client", "rehearsal"], code, now=tick(), failed=failed,
            body={"action_type": action, "request_id": rid, "agent": "rehearsal", "session": "rehearsal-" + role,
                  "role": role, "parameters": params})

def fn_at(name, params, role_env, ts):
    rc, out_ = ont_raw(["fn", name], body={"parameters": params}, now=ts, role_env=role_env)
    assert rc == 0 and out_.get("function") == name, f"expected fn {name}: rc={rc} out={out_}"
    return out_["answer"]

# 15. work@39: record_host_readings (dispatch) creates a host it does not find with its declaration and readings;
# a strictly older reading is refused older_reading and a changed declaration declaration_changed.
hr_id = oid("host", "rehearsal-readings")
hr_at = utc(NOW)
hr_p = {"host": hr_id, "node": "readings-node", "machine": "readings-machine", "declared_at": hr_at,
        "cpus": 8, "load_x100": 125, "available_mb": 4096, "observed_at": hr_at}
assert created(apply("record_host_readings", "hr-new", hr_p, role="dispatch"), "host") == hr_id
hr_obs = ok(["get"], body={"id": hr_id})["result"]["objects"][0]["observations"][-1]["fields"]
assert {k: v.get("value") for k, v in hr_obs.items() if k in hr_p} == {k: v for k, v in hr_p.items() if k != "host"}, hr_obs


def hr_refused(rid, code, **changed):
    refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed=code,
            body={"action_type": "record_host_readings", "request_id": rid, "agent": "rehearsal", "session": "rehearsal-dispatch",
                  "role": "dispatch", "parameters": dict(hr_p, **changed)})


hr_refused("hr-older", "older_reading", observed_at=utc(NOW - 3600), load_x100=50)
hr_refused("hr-machine", "declaration_changed", machine="another-machine", observed_at=utc(NOW + 60))

# 10. work@34 additions (kept actions): trunk, merge lifecycle, merge_queue view, and sql_merge_flow.
trunk_id = oid("trunk", "owner/repo:main")
base_sha, pr_head_sha, cand_sha, tree_sha = "1" * 40, "2" * 40, "3" * 40, "4" * 40
apply("declare_trunk", "trunk-1", {"trunk": trunk_id, "repository": "owner/repo", "branch": "main", "tip": base_sha})
merge_rev = created(apply("start_unit_review", "mrev-1", {
    "kind": "packet", "repository": "owner/repo", "pull_request": 42, "head": pr_head_sha,
    "model": "fixture-model", "effort": "high", "prompt": "/tmp/pm.md", "prompt_sha256": "d" * 64,
    "intent": intent_id, "round": 1, "family": "openai", "author_family": "anthropic",
}, role="dispatch"), "review")
apply("close_unit_review", "mrev-1-close", {
    "review": merge_rev, "verdict": "accept", "report": "/tmp/rm.md", "report_sha256": "e" * 64,
    "session": "rehearsal-reviewer",
}, role="dispatch")
merge_id = created(apply("request_merge", "mreq-1", {
    "trunk": trunk_id, "repository": "owner/repo", "pull_request": 42, "head": pr_head_sha,
    "review": merge_rev, "head_branch": "feat/rehearsal", "requested_by": "rehearsal-lead",
}), "merge")

v_queue = ok(["render"], body={"view": "merge_queue", "args": {}})
v_queue = v_queue.get("result", v_queue)
assert v_queue["rows"] == 1 and "owner/repo" in v_queue["markdown"], v_queue

apply("start_merge", "mstart-1", {
    "merge": merge_id, "trunk": trunk_id, "review": merge_rev, "mode": "machine_merge",
    "base": base_sha, "candidate": cand_sha, "candidate_tree": tree_sha,
    "overlap_files": 0, "overlap_guarded": False, "relevels": 0, "queued_seconds": 10,
}, role="train")
apply("permit_landing", "mperm-1", {"merge": merge_id, "trunk": trunk_id, "review": merge_rev}, role="train")
apply("close_merge", "mclose-1", {
    "merge": merge_id, "trunk": trunk_id, "outcome": "landed", "merged_commit": cand_sha,
    "check_conclusion": "success", "check_seconds": 20, "landing_seconds": 30,
}, role="train")
apply("mark_merge_installed", "minst-1", {"merge": merge_id, "install_seconds": 40}, role="deliver")

merge_flow = fn("sql_merge_flow", {"since": "2026-01-01T00:00:00Z", "until": "2027-01-01T00:00:00Z"}, "train")
assert {"count": 1, "key": "landed/machine_merge", "measure": "merges", "seconds": 30} in merge_flow, merge_flow
assert {"count": 1, "key": "within_15_min", "measure": "install_seconds", "seconds": 40} in merge_flow, merge_flow

import sqlite3


def ins_head(db, ot, key, fields):
    wrapped = json.dumps({k: {"kind": "value", "value": v} for k, v in fields.items()})
    cur = db.execute(
        "INSERT INTO history(type, key, revision, source_revision, observed_at, fresh_until, change, coverage, fields, lineage, ingested_at, schema_version) "
        "VALUES (?, ?, 'r1', 'r1', ?, ?, 'initial', 'complete', ?, ?, ?, ?)",
        (ot, key, NOW, NOW + 86400, wrapped, json.dumps({"artifact_sha256": "0" * 64, "pointer": "/edits/0"}), NOW, VERSION),
    )
    db.execute(
        "INSERT OR REPLACE INTO heads(type, key, fields, revision, sequence, scope, retracted) VALUES (?, ?, ?, 'r1', ?, ?, 0)",
        (ot, key, wrapped, cur.lastrowid, json.dumps({"namespace": NS, "domain": "work", "keys": {}})),
    )


# 11. Role-less fn cost and action apply refusals (kept from v64 lines 389 and 393-395).
refused(["fn", "cost"], "invalid_parameter", body={}, role_env=None)
if os.geteuid() == 0:
    refused(["action", "apply", "--client", "rehearsal"], "not_granted", now=tick(),
            body={"action_type": "record_request", "request_id": "req-roleless", "agent": "rehearsal", "session": "rehearsal-x", "parameters": req_p})
else:
    with open(os.environ.get("CHECK_SKIPS") or os.devnull, "a", encoding="utf-8") as skips: skips.write("rehearsal-actor-role\n")

# 18. work@42 (kept actions): questions (ask_question, answer_question, withdraw_question), record_decision,
# set_hold on a wave, intent priority, and credit_pool pacing and floors.
intent_w, _ = owing_intent("rehearsal-v42")
wave = oid("wave", "rehearsal-3a")
w_u1 = oid("unit", "w-u1")
wave_p1 = oid("wave", "rehearsal-p1")
w_db = sqlite3.connect(str(STORE / "work.sqlite"))
ins_head(w_db, "wave", "rehearsal-3a", {
    "intent": intent_w, "number": 3, "priority": 1, "design_path": "docs/designs/rehearsal.md",
    "design_heading": "Wave 3a", "design_digest": "a" * 64, "state": "running",
    "limits": "Three units, one hour.", "opened_by": req_id, "opened_at": utc(NOW),
    "selector": "rehearsal-3a", "mode": "standing", "line": "platform",
})
ins_head(w_db, "unit", "w-u1", {
    "lane": "objective", "class": "plain", "intent": intent_w, "objective": "A unit of wave 3a.",
    "state": "draft", "added_at": utc(NOW), "amended_at": utc(NOW), "rounds": 0, "writers": [],
    "wave": 3,
})
ins_head(w_db, "wave", "rehearsal-p1", {
    "intent": intent_w, "number": 50, "priority": 1, "design_path": "docs/designs/rehearsal.md",
    "design_heading": "Wave p1", "design_digest": "a" * 64, "state": "running",
    "limits": "Rehearsal.", "opened_by": req_id, "opened_at": utc(NOW),
    "selector": "rehearsal-p1", "mode": "standing", "line": "platform",
})
w_db.commit()
w_db.close()
q_user, q_lead, q_gone, q_parked = oid("question", "w-q-user"), oid("question", "w-q-lead"), oid("question", "w-q-gone"), oid("question", "w-q-parked-ok")
apply("ask_question", "w-ask-user", {"question": q_user, "intent": intent_w, "wave": wave, "from": "rehearsal-lead", "to": "user",
                                     "class": "decision", "text": "Ship today?", "default_answer": "No.", "due_at": utc(NOW + 600)})
apply("ask_question", "w-ask-lead", {"question": q_lead, "wave": wave, "unit": w_u1, "from": "rehearsal-lead",
                                     "to": "design_lead", "class": "clarification", "text": "Which heading binds?"})
apply("ask_question", "w-ask-gone", {"question": q_gone, "wave": wave, "from": "rehearsal-lead", "to": "design_lead", "class": "clarification",
                                     "text": "Lift the hold?"})
apply("ask_question", "w-ask-parked-ok", {"question": q_parked, "wave": wave, "from": "rehearsal-lead", "to": "user", "class": "parked_act",
                                          "text": "Lift the hold?", "command": "ap run < req.json", "readback": "ap status", "undo": "ap status"})
lead_refused("ask_question", "w-ask-parked", {"question": oid("question", "w-q-parked"), "from": "rehearsal-lead", "to": "user",
                                              "class": "parked_act", "text": "Run it?"}, "parked_act_unnamed")
lead_refused("ask_question", "w-ask-nowave", {"question": oid("question", "w-q-nowave"), "wave": oid("wave", "absent"),
                                              "from": "rehearsal-lead", "to": "user", "class": "reminder", "text": "Remember."}, "wave_unknown")
qs = fn("sql_open_questions", {}, None)
assert [r["question"] for r in qs] == ["w-q-user", "w-q-lead", "w-q-gone", "w-q-parked-ok"], qs
assert qs[0]["to"] == "user" and qs[0]["from"] == "rehearsal-lead" and qs[0]["wave_key"] == "rehearsal-3a", qs
assert [r["question"] for r in fn("sql_open_questions", {"to": "design_lead"}, "dispatch")] == ["w-q-lead", "w-q-gone"]
assert fn("sql_open_questions", {"wave": "absent"}, None) == []

lead_refused("withdraw_question", "w-withdraw-user", {"question": q_user, "reason": "Try withdraw.", "session": "rehearsal-lead"}, "user_question_cannot_be_withdrawn")
lead_refused("answer_question", "w-answer-noword", {"question": q_user, "answer": "Yes."}, "by_not_the_users_word")
yes_word = created(apply("record_request", "w-yes", dict(req_p, kind="answer", words="Yes, ship it.")), "request")
apply("answer_question", "w-answer-user", {"question": q_user, "answer": "Yes.", "by": yes_word})
apply("answer_question", "w-answer-parked-ok", {"question": q_parked, "answer": "Yes.", "by": yes_word})
lead_refused("answer_question", "w-answer-nosession", {"question": q_lead, "answer": "The second."}, "session_missing")
apply("answer_question", "w-answer-lead", {"question": q_lead, "answer": "The second.", "session": "rehearsal-design"})
apply("withdraw_question", "w-withdraw", {"question": q_gone, "reason": "No hold any more.", "session": "rehearsal-lead"})
lead_refused("withdraw_question", "w-withdraw-again", {"question": q_gone, "reason": "Again.", "session": "rehearsal-lead"}, "question_not_open")
assert fn("sql_open_questions", {}, None) == []
assert fields(q_user)["state"] == "answered" and fields(q_gone)["state"] == "withdrawn"

apply("record_decision", "w-decide", {"decision": oid("decision", "w-d1"), "wave": wave, "unit": w_u1,
                                      "kind": "choice_where_silent", "statement": "Take the second heading.",
                                      "reason": "The design Lead answered.", "basis": "question w-q-lead", "session": "rehearsal-lead"})
apply("set_hold", "w-hold", {"subject": wave, "effect": "dispatch", "until": "the answer"})
apply("amend_intent_metadata", "w-priority", {"intent": intent_w, "priority": 2})
assert fields(intent_w)["priority"] == 2
apply("upsert_credit_pool", "w-pool", {"credit_pool": oid("credit_pool", "rehearsal-v42"), "provider": "provider-v42",
                                       "pool_kind": "rolling_5h", "priority": 9, "soft_used_pct": 70, "hard_used_pct": 90,
                                       "reserve_floor_pct": 10, "budget_floor_usd_micros": 5000000}, role="watch")
pool = fields(oid("credit_pool", "rehearsal-v42"))
assert (pool["soft_used_pct"], pool["hard_used_pct"], pool["reserve_floor_pct"], pool["budget_floor_usd_micros"]) == (70, 90, 10, 5000000), pool

# 26. work@50 (kept action): record_decision names a wave or an intent, and as design_lead records only a
# departure or a choice where the design is silent.
dec = {"kind": "choice_where_silent", "statement": "Take the second heading.", "reason": "The design is silent.",
       "basis": "the design", "session": "rehearsal-design"}
lead_refused("record_decision", "dec-both", dict(dec, decision=oid("decision", "dec-both"), wave=wave_p1, intent=intent_w), "wave_or_intent")
lead_refused("record_decision", "dec-none", dict(dec, decision=oid("decision", "dec-none")), "wave_or_intent")
lead_refused("record_decision", "dec-intent-absent", dict(dec, decision=oid("decision", "dec-ia"), intent=oid("intent", "absent")), "intent_unknown")
lead_refused("record_decision", "dec-wave-absent", dict(dec, decision=oid("decision", "dec-wa"), wave=oid("wave", "absent")), "wave_unknown")
apply("record_decision", "dec-intent", dict(dec, decision=oid("decision", "dec-intent"), intent=intent_w))
got = fields_of(oid("decision", "dec-intent"))
assert got["intent"]["native_key"] == "rehearsal-v42" and "wave" not in got, got
for kind in ("waive", "scope_split", "approval_with_reason"):
    as_role("design_lead", "record_decision", "dec-dl-" + kind, dict(dec, decision=oid("decision", "dec-dl-" + kind), wave=wave_p1, kind=kind),
            "submission_criteria", "kind_not_for_design_lead")
for kind in ("departure", "choice_where_silent"):
    apply("record_decision", "dec-dl-ok-" + kind, dict(dec, decision=oid("decision", "dec-dl-ok-" + kind), intent=intent_w, kind=kind), role="design_lead")
apply("record_decision", "dec-lead-waive", dict(dec, decision=oid("decision", "dec-lead-waive"), wave=wave_p1, kind="waive"))
apply("ask_question", "dl-ask", {"question": oid("question", "dl-q"), "wave": wave_p1, "from": "rehearsal-design", "to": "user",
                                 "class": "clarification", "text": "Which line?"}, role="design_lead")
apply("record_decision", "dmo2-am-0", {"decision": oid("decision", "dmo2-am-0"), "wave": wave_p1,
                                       "kind": "departure", "statement": "Amend 0 " + ("x" * 240),
                                       "reason": "Rehearsal.", "basis": "r", "session": "rehearsal-design"}, role="design_lead")
apply("record_decision", "dmo2-req-reuse", {"kind": "approval_with_reason", "statement": "Reuse request.", "reason": "Allowed.", "basis": "r",
                                            "session": "rehearsal-lead", "intent": intent_w, "decision": oid("decision", "dmo2-req-reuse"), "request": req_id})
if os.geteuid() == 0:
    as_role("design_lead", "name_lead", "dl-name_lead", {"intent": intent_w, "session": "rehearsal-design", "by": req_id}, "not_granted")
else:
    with open(os.environ.get("CHECK_SKIPS") or os.devnull, "a", encoding="utf-8") as skips: skips.write("rehearsal-actor-role\n")

# 20. work@44: nine properties carry restricted (engine specs/ont/schema-language.md R36). A search or get with
# export: true answers none of the nine (engine specs/ont/read-sql.md R44) while one without it answers them as before;
# a where on one of them under export and a log with export are refused.
# Those of question stand in its definition, whose table ontology/contract/build.ts writes.
TABLE = json.loads((REPO / "content/skills/interview/assets/fields.json").read_text(encoding="utf-8"))["fields"]
RESTRICTED = {"request": ["reading", "words"], "hold": ["effect", "lift_reason"], "question": sorted({r["property"] for r in TABLE if r.get("restricted")}),
              "unit": ["notes", "stop_detail"], "intent": ["notes"]}
marked = {t: sorted(p for p, d in o["properties"].items() if d.get("restricted") is True)
          for t, o in schema["object_types"].items()}
assert {t: ps for t, ps in marked.items() if ps} == RESTRICTED, marked

# spec: specs/ap/interview.md#R25
# work@66: settle_question and settle_question_again, by which an item of an interview round is kept (the program that calls them:
# ci/test_interview_settle.py). One row holds every restricted property of the definition, for the reads below.
item = lambda key: oid("question", "rehearsal-v42-r1-" + key)
settled = {"intent": intent_w, "from": "interview", "asked_at": utc(NOW), "text": "An item?", "round": 1, "item_kind": "question",
           "answered_by_request": yes_word}
rq_unverified = created(apply("record_request", "i-unverified", dict(req_p, kind="answer", words="So they say.", words_verified=False)), "request")
pressed = dict(settled, state="answered", pressed="yes", choice=["one"])
q_full = item("full")
every = {r["property"]: ["x"] if r["list"] else "x" for r in TABLE if r.get("restricted")}
apply("settle_question", "i-full", dict(settled, **every, question=q_full, state="open", pressed="not_known"))
lead_refused("settle_question", "i-word", dict(pressed, question=item("a"), answered_by_request=rq_unverified), "by_not_the_users_word")
lead_refused("settle_question", "i-intent", dict(pressed, question=item("a"), intent=oid("intent", "absent")), "intent_unknown")
lead_refused("settle_question", "i-differs", dict(pressed, question=item("a"), differs="His words say no."), "differs_and_decided")
lead_refused("settle_question", "i-default", dict(pressed, question=item("a"), pressed="no"), "answer_not_his")
lead_refused("settle_question", "i-silent", dict(settled, question=item("a"), state="answered"), "answer_not_his")
lead_refused("settle_question", "i-state", dict(pressed, question=item("a"), state="replaced"), "state_not_settled")
lead_refused("settle_question", "i-drop", dict(pressed, question=item("a"), state="withdrawn", reason="No such thing."), "dropped_without_his_words")
lead_refused("settle_question", "i-drop-silent", dict(pressed, question=item("a"), state="withdrawn", reading="It is pointless."), "dropped_without_his_words")
lead_refused("settle_question", "i-asked", dict(pressed, question=q_user), "not_an_item_of_a_round")
lead_refused("settle_question", "i-early", dict(pressed, question=item("a"), again_of=q_full), "earlier_left_open")
lead_refused("settle_question_again", "i-none", dict(pressed, question=item("a")), "again_unknown")
lead_refused("settle_question_again", "i-open", dict(pressed, question=item("a"), state="open", again_of=q_full), "again_unknown")
lead_refused("settle_question_again", "i-self", dict(pressed, question=q_full, again_of=q_full), "again_unknown")
lead_refused("settle_question_again", "i-other", dict(pressed, question=item("a"), again_of=q_user), "again_unknown")
lead_refused("settle_question_again", "i-unseen", dict(settled, question=item("a"), state="assumed", pressed="not_seen", again_of=q_full), "again_unknown")
lead_refused("settle_question", "i-left", dict(settled, question=item("a"), state="assumed", pressed="no", again_of=q_full), "earlier_left_open")
lead_refused("answer_question", "i-pane", {"question": q_full, "answer": "Another.", "by": yes_word}, "item_of_a_round")
lead_refused("withdraw_question", "i-withdraw", {"question": q_full, "reason": "Nobody asks.", "session": "s-1"}, "user_question_cannot_be_withdrawn")
lead_refused("settle_question", "i-other-text", dict(settled, text="Another item?", question=q_full, state="open"), "another_question")
lead_refused("settle_question", "i-typed-unread", dict(pressed, question=item("a"), pressed="typed", reason="One."), "typed_without_a_reading")
apply("settle_question", "i-typed", dict(pressed, question=item("typed"), pressed="typed", reading="He means one."))
assert fields(item("typed"))["answered_at"] == fields(yes_word)["said_at"]
apply("settle_question", "i-unseen-kept", dict(settled, question=item("unseen"), state="assumed", pressed="not_seen", choice=["one"]))
apply("settle_question", "i-dropped", dict(settled, question=item("dropped"), state="withdrawn", pressed="no", reason="No such thing.", reading="It is pointless."))
assert "rehearsal-v42-r1-dropped" not in [r["question"] for r in fn("sql_open_questions", {"to": "user"}, None)]
apply("settle_question", "i-assumed", dict(settled, question=item("left"), state="assumed", pressed="no", choice=["one"]))
apply("settle_question", "i-words", dict(pressed, question=item("words"), pressed="no", reason="Yes, that one."))
apply("settle_question", "i-old", dict(settled, question=item("old"), state="open"))
assert "rehearsal-v42-r1-old" in [r["question"] for r in fn("sql_open_questions", {"to": "user"}, None)]
assert {r["subject"]: r["recommended_action"] for r in fn("sql_decisions_due", {"kind": "question_due"}, "lead")}.get("rehearsal-v42-r1-old") == "action:settle_question"
apply("settle_question_again", "i-again", dict(pressed, question=item("new"), round=2, again_of=item("old")))
assert (fields(item("old"))["state"], fields(item("new"))["state"]) == ("replaced", "answered")
assert "rehearsal-v42-r1-old" not in [r["question"] for r in fn("sql_open_questions", {"to": "user"}, None)]
# Our default, left alone, closes nothing that he decided: the earlier item stays, and no criterion rests on the default.
left = dict(settled, state="assumed", pressed="no", choice=["two"], round=2, again_of=item("typed"))
lead_refused("settle_question_again", "i-over", dict(left, question=item("over")), "his_decision_stands")
apply("settle_question", "i-beside", dict(left, question=item("over")))
assert (fields(item("typed"))["state"], fields(item("over"))["again_of"]) == ("answered", item("typed"))
# What is expected of an answer: a decision that names it.
of_answer = {"kind": "owner_choice", "intent": intent_w, "statement": "His choice.", "reason": "He gave none.", "basis": "The question.", "session": "s-1", "expected": "3 of 5.", "due_at": utc(NOW + 100)}
for name, unfit in (("open", q_full), ("unseen", item("unseen")), ("dropped", item("dropped")), ("absent", item("nobody"))):
    lead_refused("record_decision", "i-expect-" + name, dict(of_answer, decision=oid("decision", "i-expect"), question=unfit), "question_not_decided")
lead_refused("record_decision", "i-expect-elsewhere", dict(of_answer, decision=oid("decision", "i-expect"), intent=intent_id, question=item("typed")), "question_not_decided")
lead_refused("record_decision", "i-expect-nothing", dict(of_answer, decision=oid("decision", "i-expect")), "owner_choice_without_question")
apply("record_decision", "i-expect", dict(of_answer, decision=oid("decision", "i-expect"), question=item("typed")))
assert fields(oid("decision", "i-expect"))["question"] == item("typed")
lead_refused("settle_question", "i-closed", dict(pressed, question=item("old")), "question_closed")
assert [g.get("role") for g in schema["grants"] for a in g["actions"] if a.startswith("settle_question")] == ["lead", "lead"]
of_item = {"intent": intent_w, "statement": "It is so.", "check": "Look.", "use_action": "work:set_hold"}
for name, unfit in (("open", q_full), ("gone", item("old")), ("unseen", item("unseen")), ("dropped", item("dropped")), ("default", item("over")), ("absent", item("nobody"))):
    lead_refused("add_criterion", "i-crit-" + name, dict(of_item, questions=[item("left"), unfit]), "question_not_decided")
rests = created(apply("add_criterion", "i-crit", dict(of_item, questions=[item("left")])), "criterion")
assert fields(rests)["questions"] == [item("left")]
lead_refused("add_criterion_questions", "i-crit-out", {"criterion": rests, "questions": [item("words")]}, "question_not_decided")
lead_refused("add_criterion_questions", "i-crit-more-open", {"criterion": rests, "questions": [item("left"), q_full]}, "question_not_decided")
kept = fields(rests)
apply("add_criterion_questions", "i-crit-more", {"criterion": rests, "questions": [item("left"), item("words")]})
assert fields(rests) == dict(kept, questions=[item("left"), item("words")])

hold_lifted = created(apply("set_hold", "hold-r20", {"subject": host_id, "effect": "rehearsal-r20", "until": "rehearsal"}), "hold")
lift_said = utc(tick())
lift_rq = created(apply("record_request", "lift-word-r20", dict(req_p, kind="answer", words="Lift the rehearsal hold.", record="rec-lift-r20", said_at=lift_said)), "request")
lift_ow = created(apply("grant_owner_word", "lift-gw-r20", {"request": lift_rq, "act_class": "hold_lift", "hold": hold_lifted}), "owner_word")
apply("lift_hold", "lift-r20", {"hold": hold_lifted, "reason": "Rehearsal hold lifted.", "owner_word": lift_ow})
apply("note_intent", "r-intent-notes", {"intent": intent_w, "notes": "Restricted notes of the intent."})


def search_all(object_type, export):
    body = {"object_type": object_type, "limit": 1000}
    if export is not None:
        body["export"] = export
    found = []
    while True:
        r = ok(["search"], body=body)["result"]
        found += [(o["id"]["native_key"], o["head"]["fields"]) for o in r["objects"]]
        if r.get("continuation") is None:
            return found
        body["continuation"] = r["continuation"]


for t, ps in {k: v for k, v in RESTRICTED.items() if k != "unit"}.items():
    plain, absent, exported = search_all(t, None), search_all(t, False), search_all(t, True)
    assert plain == absent, t
    assert [k for k, _ in plain] == [k for k, _ in exported] and plain, t
    for p in ps:
        assert any(p in f for _, f in plain), (t, p)
        assert not any(p in f for _, f in exported), (t, p)
    for (k, f), (_, g) in zip(plain, exported):
        assert g == {n: v for n, v in f.items() if n not in ps}, (t, k)


def fields_of_answer(value):
    if isinstance(value, dict):
        for k, v in value.items():
            if k == "fields" and isinstance(v, dict):
                yield v
            else:
                yield from fields_of_answer(v)
    elif isinstance(value, list):
        for v in value:
            yield from fields_of_answer(v)


for t, id_ in (("request", req_id), ("hold", hold_lifted), ("question", q_full), ("intent", intent_w)):
    plain = list(fields_of_answer(ok(["get"], body={"id": id_})["result"]))
    exported = list(fields_of_answer(ok(["get"], body={"id": id_, "export": True})["result"]))
    assert plain and exported, (t, id_)
    assert all(p in plain[-1] for p in RESTRICTED[t]), (t, plain[-1])
    assert not any(p in f for f in exported for p in RESTRICTED[t]), (t, exported)
refused(["search"], "restricted_property_in_export",
        body={"object_type": "hold", "where": {"eq": ["effect", "dispatch"]}, "export": True})
refused(["log"], "export_forbidden_on_log", body={"action_type": "set_hold", "parameters": True, "export": True})

# 21. work@45: lift_hold writes `role` from $actor.role with role_from `rule`; carry_hold_role refuses a hold
# that keeps a role and a hold not lifted.
lifted_fields = fields_of(hold_lifted)
assert lifted_fields["role"] == "lead" and lifted_fields["role_from"] == "rule", lifted_fields


def carry_refused(rid, params, failed):
    refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed=failed,
            body={"action_type": "carry_hold_role", "request_id": rid, "agent": "rehearsal", "session": "rehearsal-migrate",
                  "role": "deliver", "parameters": params})


carry_refused("carry-kept", {"hold": hold_lifted, "role": "watch"}, "role_kept")
hold_45 = created(apply("set_hold", "hold-45", {"subject": host_id, "effect": "rehearsal-45", "until": "rehearsal"}), "hold")
carry_refused("carry-active", {"hold": hold_45, "role": "lead"}, "hold_not_lifted")

STORE = STORE.parent / "store-waves"
STORE.mkdir(mode=0o700)
(STORE / "roles.json").write_text(json.dumps({"principals": principals}) + "\n", encoding="utf-8")
(STORE / "roles.json").chmod(0o644)
assert ok(["schema", "install", str(SCHEMA)])["result"]["version"] == VERSION
apply("declare_host", "m-host", {"host": host_id, "node": "pc-tailnet", "machine": "linux-x86_64"})


def migrate(before_v, after_v):
    p = subprocess.run([sys.executable, "-I", "-B", str(REPO / "ontology" / "migrate"), str(STORE), str(before_v), str(after_v)],
                       text=True, capture_output=True, env=dict(BASE_ENV, ONT_BIN=ONT), timeout=300)
    lines = p.stdout.strip().splitlines()
    assert lines, f"migrate {before_v} {after_v}: rc={p.returncode} err={p.stderr!r}"
    return p.returncode, json.loads(lines[-1]), p.stderr


# Delivery calls ontology/migrate after an install: it knows the version of this file, with nothing to carry in a new
# store, and no later one.
assert migrate(VERSION - 1, VERSION)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert migrate(VERSION, VERSION + 1)[:2] == (2, {"status": "unknown_pair"})
assert schema["value_types"]["model_family"]["enum"] == ["anthropic", "google", "openai", "dependabot"], schema["value_types"]["model_family"]
trunk_id = oid("trunk", "owner-repo-main")
base_sha = "0" * 40
apply("declare_trunk", "dep-trunk", {"trunk": trunk_id, "repository": "owner/repo", "branch": "main", "tip": base_sha})
for i, (family, author_family) in enumerate([("openai", "bot"), ("bot", "dependabot")]):
    refused(["action", "apply", "--client", "rehearsal"], "invalid_parameter", now=tick(),
            body={"action_type": "start_unit_review", "request_id": f"dep-bad-{i}", "agent": "rehearsal",
                  "session": "rehearsal-dispatch", "role": "dispatch",
                  "parameters": {"kind": "packet", "repository": "owner/repo", "pull_request": 495 + i,
                                 "head": f"{0xdeb100 + i:040x}", "model": "fixture-model", "effort": "high",
                                 "prompt": f"/tmp/dep-bad-{i}.md", "prompt_sha256": "d" * 64, "round": 1,
                                 "family": family, "author_family": author_family}})

# 28. work@52 (ohb-pass-schema): service_pass evidence, record_service_pass, sql_pass_outcome_of, sql_service_health.
watch_grant = next(g for g in schema["grants"] if g.get("role") == "watch")
assert "record_service_pass" in watch_grant["actions"] and "sql_service_health" in watch_grant["functions"], watch_grant
assert "sql_pass_outcome_of" not in watch_grant["functions"], watch_grant
assert "sql_pass_outcome_of" in schema["grants"][0]["functions"], schema["grants"][0]["functions"]

def sp_member(name, res, code="", detail=""):
    return {"member": name, "member_result": res, "reason_code": code, "detail": detail}

# sql_pass_outcome_of: ok (incl. skipped/expected_offline), degraded (failed+ok), failed (failed, no ok).
assert fn("sql_pass_outcome_of", {"members": [sp_member("a", "ok"), sp_member("b", "skipped")]}, None) == "ok"
assert fn("sql_pass_outcome_of", {"members": [sp_member("a", "expected_offline"), sp_member("b", "skipped")]}, None) == "ok"
assert fn("sql_pass_outcome_of", {"members": [sp_member("a", "ok"), sp_member("b", "failed", "r1")]}, None) == "degraded"
assert fn("sql_pass_outcome_of", {"members": [sp_member("a", "failed", "r1"), sp_member("b", "skipped")]}, None) == "failed"

# Ensure a host exists for record_service_pass.
sp_host = oid("host", "sp-vps")
apply("declare_host", "sp-host-1", {"host": sp_host, "node": "sp-vps", "machine": "linux-x86_64"})

def sp_body(service, started, ended, due, outcome, members, trigger="timer"):
    return {"service": service, "host": sp_host, "trigger": trigger,
            "started_at": utc(started), "ended_at": utc(ended), "next_due_by": utc(due),
            "outcome": outcome, "members": members}

# Refusals: empty members, ended_at < started_at, disagreeing outcome, bad service_unit, unauthorized role.
as_role("watch", "record_service_pass", "sp-ref-empty", sp_body("ap-deliver.service", NOW, NOW + 1, NOW + 300, "ok", []),
        "submission_criteria", "members_empty")
as_role("watch", "record_service_pass", "sp-ref-time", sp_body("ap-deliver.service", NOW + 10, NOW, NOW + 300, "ok", [sp_member("a", "ok")]),
        "submission_criteria", "ended_before_started")
as_role("watch", "record_service_pass", "sp-ref-out", sp_body("ap-deliver.service", NOW, NOW + 1, NOW + 300, "ok", [sp_member("a", "failed", "boom")]),
        "submission_criteria", "outcome_mismatch")
as_role("watch", "record_service_pass", "sp-ref-unit", sp_body("bad_unit", NOW, NOW + 1, NOW + 300, "ok", [sp_member("a", "ok")]),
        "invalid_parameter")
if os.geteuid() == 0:
    as_role("dispatch", "record_service_pass", "sp-ref-role", sp_body("ap-deliver.service", NOW, NOW + 1, NOW + 300, "ok", [sp_member("a", "ok")]),
            "not_granted")

sp_now = NOW
# Record passes: ok pass, then two degraded passes sharing r_rep (second adds r_new) and a silent service.
apply("record_service_pass", "sp-d-ok", sp_body("ap-deliver.service", sp_now - 600, sp_now - 590, sp_now - 300, "ok",
      [sp_member("config", "ok"), sp_member("lock", "skipped", "busy")]), role="watch")
apply("record_service_pass", "sp-d-f1", sp_body("ap-deliver.service", sp_now - 300, sp_now - 290, sp_now - 60, "degraded",
      [sp_member("config", "ok"), sp_member("pc", "failed", "r_rep"), sp_member("cloud", "failed", "r_once")]), role="watch")
apply("record_service_pass", "sp-d-f2", sp_body("ap-deliver.service", sp_now - 100, sp_now - 90, sp_now + 120, "degraded",
      [sp_member("config", "ok"), sp_member("pc", "failed", "r_rep"), sp_member("stage", "failed", "r_new")]), role="watch")
# Backup service: one failed pass whose next_due_by is 30 seconds before sp_now (sub-day silent check).
apply("record_service_pass", "sp-b-f1", sp_body("ont-backup.service", sp_now - 120, sp_now - 110, sp_now - 30, "failed",
      [sp_member("remote_copy", "failed", "copy_err"), sp_member("skip_m", "expected_offline")]), role="watch")

def health(params, now_ts):
    rc, out = ont_raw(["fn", "sql_service_health"], body={"parameters": params}, now=now_ts, role_env="watch")
    assert rc == 0 and out.get("function") == "sql_service_health", f"expected sql_service_health: rc={rc} out={out}"
    return out["answer"]

h_all = health({}, sp_now)
h_map = {r["service"]: r for r in h_all}
assert set(h_map) == {"ap-deliver.service", "ont-backup.service"}, h_map
d_h = h_map["ap-deliver.service"]
assert d_h["last_outcome"] == "degraded" and d_h["last_ok_at"] == utc(sp_now - 590) and d_h["silent"] is False, d_h
assert set(d_h["failed_reasons"].split(",")) == {"r_rep", "r_new"}, d_h
assert d_h["repeated_failed_reasons"] == "r_rep", d_h
b_h = h_map["ont-backup.service"]
assert b_h["last_outcome"] == "failed" and b_h["last_ok_at"] == "" and b_h["silent"] is True, b_h
assert b_h["failed_reasons"] == "copy_err" and b_h["repeated_failed_reasons"] == "", b_h
# Sub-day boundary: at sp_now - 45 (before next_due_by sp_now - 30), ont-backup.service is not silent.
assert health({"service": "ont-backup.service"}, sp_now - 45)[0]["silent"] is False
h_one = health({"service": "ont-backup.service"}, sp_now)
assert len(h_one) == 1 and h_one[0]["service"] == "ont-backup.service", h_one

print("v52 ont-sql rehearsal: ok")

# 29. work@53 (ais-rule-uid): `rule` grant and `dispatch` `sql_service_health`.
assert len(schema["grants"]) == 15, len(schema["grants"])
assert "orchestration_plan" not in schema["object_types"]
rule_grant = next(g for g in schema["grants"] if g.get("role") == "rule")
dispatch_grant = next(g for g in schema["grants"] if g.get("role") == "dispatch")
assert rule_grant["actions"] == [
    "ask_question",
    "end_suppression",
    "open_finding",
    "reopen_finding",
    "see_finding_again",
    "set_suppression",
], rule_grant
assert rule_grant["functions"] == sorted(schema["functions"].keys()), rule_grant["functions"]
assert "sql_service_health" in rule_grant["functions"] and "sql_service_health" in dispatch_grant["functions"]
assert "record_service_pass" not in rule_grant["actions"]
for role_chk in ("dispatch", "rule"):
    rc, out_ = ont_raw(["fn", "sql_service_health"], body={"parameters": {}}, now=sp_now, role_env=role_chk)
    assert rc == 0 and out_.get("function") == "sql_service_health", f"role={role_chk} rc={rc} out={out_}"
if os.geteuid() == 0:
    as_role("rule", "record_service_pass", "rule-ref-rsp", sp_body("ap-deliver.service", NOW, NOW + 1, NOW + 300, "ok", [sp_member("a", "ok")]), "not_granted")

print("v53 ont-sql rehearsal: ok")
# --- Version 56 rehearsal: pacing policy, suppressions, offload_archive ---
def expect_refused(action_type, req_id, params, code, role="lead"):
    rc, res = ont_raw(["action", "apply", "--client", "rehearsal"], body={
        "action_type": action_type,
        "request_id": req_id,
        "agent": "rehearsal",
        "session": "rehearsal-v56",
        "role": role,
        "parameters": params,
    }, now=tick(), role_env=role)
    assert res.get("status") == "refused", (action_type, req_id, rc, res)
    got_codes = list(res.get("failed") or []) if isinstance(res.get("failed"), list) and (not res.get("failed") or isinstance(res["failed"][0], str)) else [c.get("code") for c in (res.get("failed") or []) if isinstance(c, dict)]
    if res.get("code"):
        got_codes.append(res["code"])
    assert code in got_codes, (action_type, req_id, code, got_codes, res)

# 1. upsert_credit_pool: daily_cap_pct optional, 1..=100, priority >= 0
expect_refused("upsert_credit_pool", "w56-cp-neg", {
    "credit_pool": oid("credit_pool", "w56-pool-neg"),
    "provider": "rt-w56", "pool_kind": "rolling_5h", "priority": -1,
}, "credit_pool_priority_negative", role="watch")

rc_bad, res_bad = ont_raw(["action", "apply", "--client", "rehearsal"], body={
    "action_type": "upsert_credit_pool", "request_id": "w56-cp-cap0",
    "agent": "rehearsal", "session": "rehearsal-v56", "role": "watch",
    "parameters": {"credit_pool": oid("credit_pool", "w56-pool-cap"), "provider": "rt-w56",
                   "pool_kind": "monthly_credit", "priority": 2, "daily_cap_pct": 0},
}, now=tick(), role_env="watch")
assert res_bad.get("status") == "refused", res_bad

w56_pool = oid("credit_pool", "w56-pool-ok")
apply("upsert_credit_pool", "w56-cp-ok-omit", {
    "credit_pool": w56_pool, "provider": "rt-w56", "pool_kind": "monthly_credit",
    "priority": 2, "remaining_pct": 60, "soft_used_pct": 50, "hard_used_pct": 90,
    "reserve_floor_pct": 20,
}, role="watch")
apply("upsert_credit_pool", "w56-cp-ok-cap", {
    "credit_pool": w56_pool, "provider": "rt-w56", "pool_kind": "monthly_credit",
    "priority": 2, "remaining_pct": 60, "soft_used_pct": 50, "hard_used_pct": 90,
    "reserve_floor_pct": 20, "daily_cap_pct": 10,
}, role="watch")
assert fields_of(w56_pool)["daily_cap_pct"] == 10

# sql_pool_daily_share: daily_cap_pct=10 clamps spendable_pct=40/days_left=1=40 down to 10
ds_rows = fn("sql_pool_daily_share", {"provider": "rt-w56", "days_left": 1}, "lead")
assert len(ds_rows) == 1 and ds_rows[0]["spendable_pct"] == 40 and ds_rows[0]["daily_share_pct"] == 10, ds_rows
assert fn("sql_pool_daily_share", {"provider": "rt-w56"}, "rule") == fn("sql_pool_daily_share", {"provider": "rt-w56"}, "lead")

# 2. sql_pace: unknown pool, ok, reserve breach, soft breach, hard breach
unk = fn("sql_pace", {"pool": "no-such-pool"}, "dispatch")
assert len(unk) == 1 and unk[0]["start_allowed"] is False and unk[0]["reason"] == "unknown_pool", unk

# 3. set_suppression / end_suppression + refusal checks
expect_refused("set_suppression", "w56-sup-role", {
    "scope": "pool", "target": "w56-pool-ok", "starts_at": utc(NOW - 60),
    "until_at": utc(NOW + 3600), "reason": "bad role", "finishing": True,
}, "not_granted", role="dispatch")
expect_refused("set_suppression", "w56-sup-win", {
    "scope": "pool", "target": "w56-pool-ok", "starts_at": utc(NOW + 60),
    "until_at": utc(NOW + 60), "reason": "zero window", "finishing": True,
}, "suppression_window_invalid", role="rule")
expect_refused("set_suppression", "w56-sup-tgt", {
    "scope": "pool", "target": "", "starts_at": utc(NOW - 60),
    "until_at": utc(NOW + 3600), "reason": "empty target", "finishing": True,
}, "suppression_target_empty", role="lead")
expect_refused("set_suppression", "w56-sup-rsn", {
    "scope": "pool", "target": "w56-pool-ok", "starts_at": utc(NOW - 60),
    "until_at": utc(NOW + 3600), "reason": "", "finishing": True,
}, "suppression_reason_empty", role="lead")

sup_id = created(apply("set_suppression", "w56-sup-ok", {
    "scope": "pool", "target": "w56-pool-ok", "starts_at": utc(NOW - 60),
    "until_at": utc(NOW + 3600), "reason": "quota pause", "finishing": True,
}, role="rule"), "suppression")
assert fields_of(sup_id)["created_by"] == "rule"
p_sup = fn_at("sql_pace", {"pool": "w56-pool-ok", "priority": 1}, "dispatch", NOW)
assert len(p_sup) == 1 and p_sup[0]["start_allowed"] is False and p_sup[0]["reason"].startswith("suppressed:pool:"), p_sup

# End suppression + verify ended_by/ended_at + cannot re-end
expect_refused("end_suppression", "w56-end-rsn", {"suppression": sup_id, "end_reason": ""}, "suppression_end_reason_empty", role="lead")
expect_refused("end_suppression", "w56-end-role", {"suppression": sup_id, "end_reason": "no"}, "not_granted", role="watch")
apply("end_suppression", "w56-end-ok", {"suppression": sup_id, "end_reason": "quota recovered"}, role="lead")
assert fields_of(sup_id)["status"] == "ended" and fields_of(sup_id)["ended_by"] == "lead" and fields_of(sup_id)["ended_at"]
expect_refused("end_suppression", "w56-end-again", {"suppression": sup_id, "end_reason": "twice"}, "suppression_not_active", role="lead")

# Reserve floor breach check on sql_pace
w56_res_pool = oid("credit_pool", "w56-pool-reserve")
apply("upsert_credit_pool", "w56-cp-res", {
    "credit_pool": w56_res_pool, "provider": "rt-w56-res", "pool_kind": "rolling_5h",
    "priority": 1, "remaining_pct": 15, "reserve_floor_pct": 20, "hard_used_pct": 95,
}, role="watch")
p_res = fn_at("sql_pace", {"pool": "w56-pool-reserve", "priority": 1}, "dispatch", NOW)
assert p_res[0]["start_allowed"] is False and p_res[0]["reason"] == "reserve_floor_pct", p_res
# base_in_flight <= 0 never yields start_allowed=true with in_flight_max<=0.
p_zero = fn_at("sql_pace", {"pool": "w56-pool-ok", "priority": 1, "base_in_flight": 0}, "dispatch", NOW)
assert p_zero[0]["start_allowed"] is False and p_zero[0]["in_flight_max"] == 0 and p_zero[0]["reason"] == "base_in_flight_zero", p_zero

# 4. offload_archive: record (monotonic + SF-A + SF-D), prune, close
a_imp = oid("offload_archive", "rebuildable-older-3d-20261219T000000Z-deadbeef")
a_imp_wt = "ap-archive:rebuildable:rebuildable-older-3d-20261219T000000Z-deadbeef"
apply("record_offload_archive", "w56-rec-imp", {
    "archive": a_imp, "archive_class": "rebuildable", "state": "planned",
    "word_target": a_imp_wt, "dir_count": 2,
}, role="watch")
assert fields_of(a_imp)["dir_count"] == 2 and fields_of(a_imp)["word_target"] == a_imp_wt, fields_of(a_imp)

a_live = oid("offload_archive", "session-records-older-14d-20261219T000000Z-cafebabe")
a_live_wt = "ap-archive:session-records:session-records-older-14d-20261219T000000Z-cafebabe"
expect_refused("record_offload_archive", "w56-rec-pruned", {
    "archive": a_live, "archive_class": "session-records", "state": "pruned", "word_target": a_live_wt,
}, "archive_record_state_forbidden", role="watch")
expect_refused("record_offload_archive", "w56-rec-plan-bad", {
    "archive": a_live, "archive_class": "session-records", "state": "planned", "word_target": a_live_wt,
}, "archive_planned_non_rebuildable", role="watch")
apply("record_offload_archive", "w56-rec-up1", {
    "archive": a_live, "archive_class": "session-records", "state": "uploading", "word_target": a_live_wt,
    "sessions": 1, "files": 2, "bytes": 100,
}, role="watch")
apply("record_offload_archive", "w56-rec-up2", {
    "archive": a_live, "archive_class": "session-records", "state": "uploaded", "word_target": a_live_wt,
    "md5": "0" * 32, "remote_bytes": 50,
}, role="watch")
# SF-D: uploaded cannot transition to abandoned
expect_refused("record_offload_archive", "w56-rec-aband", {
    "archive": a_live, "archive_class": "session-records", "state": "abandoned", "word_target": a_live_wt,
}, "archive_record_monotonic_order", role="watch")
# SF-A: word_target immutable
expect_refused("record_offload_archive", "w56-rec-wt-chg", {
    "archive": a_live, "archive_class": "session-records", "state": "verified", "word_target": "ap-archive:other",
    "remote_id": "rid1", "md5": "0" * 32, "remote_bytes": 50,
}, "archive_record_monotonic_order", role="watch")
# Verified requires proof
expect_refused("record_offload_archive", "w56-rec-noproof", {
    "archive": a_live, "archive_class": "session-records", "state": "verified", "word_target": a_live_wt,
}, "archive_verified_proof_missing", role="watch")
apply("record_offload_archive", "w56-rec-ver", {
    "archive": a_live, "archive_class": "session-records", "state": "verified", "word_target": a_live_wt,
    "remote_id": "rid1", "md5": "0" * 32, "remote_bytes": 50,
}, role="watch")
apply("record_offload_archive", "w56-rec-rest", {
    "archive": a_live, "archive_class": "session-records", "state": "restorable", "word_target": a_live_wt,
    "remote_id": "rid1", "md5": "0" * 32, "remote_bytes": 50,
}, role="watch")

# Suppression scoped to unit (kept from v64 lines 1883 and 1890).
sup_u = created(apply("set_suppression", "w56-sup-unit", {
    "scope": "unit", "target": "n-w56-sup", "starts_at": utc(NOW - 60),
    "until_at": utc(NOW + 3600), "reason": "unit pause", "finishing": False,
}, role="lead"), "suppression")
apply("end_suppression", "w56-sup-unit-end", {"suppression": sup_u, "end_reason": "done"}, role="lead")
assert fields_of(sup_u)["status"] == "ended", fields_of(sup_u)

# sql_archives_pending_prune sees both a_imp (planned rebuildable) and a_live (restorable)
pend = {r["key"]: r for r in fn("sql_archives_pending_prune", {}, "watch")}
assert a_imp["native_key"] in pend and a_live["native_key"] in pend, pend
assert fn("sql_archives_pending_prune", {}, "rule") == fn("sql_archives_pending_prune", {}, "lead")
req_w56_wrong = created(apply("record_request", "w56-del-req-w", dict(req_p, words="Delete w56 wrong archive.", record="/tmp/rehearsal.jsonl", said_at=utc(NOW - 1))), "request")
req_w56_right = created(apply("record_request", "w56-del-req-r", dict(req_p, words="Delete w56 right archive.", record="/tmp/rehearsal.jsonl", said_at=utc(NOW))), "request")
w_wrong = created(apply("grant_owner_word", "w56-del-word-wrong", {"request": req_w56_wrong, "act_class": "deletion", "target": a_imp_wt}), "owner_word")
w_right = created(apply("grant_owner_word", "w56-del-word-right", {"request": req_w56_right, "act_class": "deletion", "target": a_live_wt}), "owner_word")
expect_refused("prune_offload_archive", "w56-prune-wrong", {
    "archive": a_live, "owner_word": w_wrong, "deleted": 2, "bytes_freed": 100,
}, "archive_prune_owner_word", role="lead")
expect_refused("prune_offload_archive", "w56-prune-role", {
    "archive": a_live, "owner_word": w_right, "deleted": 2, "bytes_freed": 100,
}, "not_granted", role="watch")
apply("prune_offload_archive", "w56-prune-ok", {
    "archive": a_live, "owner_word": w_right, "deleted": 2, "bytes_freed": 100, "client": "ap-archive", "agent": "rehearsal",
}, role="lead")
assert fields_of(a_live)["state"] == "pruned" and fields_of(w_right)["status"] == "used"
expect_refused("record_offload_archive", "w56-rec-term", {
    "archive": a_live, "archive_class": "session-records", "state": "restorable", "word_target": a_live_wt,
    "remote_id": "rid1", "md5": "0" * 32, "remote_bytes": 50,
}, "archive_record_terminal_immutable", role="watch")
expect_refused("close_offload_archive", "w56-close-wrong-word", {
    "archive": a_live, "owner_word": w_wrong,
}, "archive_close_owner_word", role="lead")
apply("close_offload_archive", "w56-close-ok", {
    "archive": a_live, "owner_word": w_right,
}, role="lead")
assert fields_of(a_live)["state"] == "closed"

print("v56 ont-sql rehearsal: ok")

def ont_at(st, args, body=None, now=None, role_env="lead"):
    cmd = [ONT, "--sql-store", str(st)]
    if now is not None:
        cmd += ["--now", str(now)]
    cmd += args
    env = dict(os.environ, ONT_ROLE=role_env) if role_env else dict(os.environ)
    p = subprocess.run(cmd, input=(json.dumps(body) if body is not None else None), text=True, capture_output=True, env=env)
    return p.returncode, json.loads(p.stdout)


# 32e. FX-3 + FX-4 + FX-7: D5 sql_decisions_due (205 Korean drain, fail-closed no-kind, escaping byte cap, future suppression)
d5_store = STORE.parent / "store-w57-d5"
d5_store.mkdir(parents=True, exist_ok=True)
(d5_store / "roles.json").write_bytes((STORE / "roles.json").read_bytes())
rc, out = ont_at(d5_store, ["schema", "install", str(SCHEMA)])
assert rc == 0 and out["result"]["version"] == VERSION, out
d5_db = sqlite3.connect(str(d5_store / "work.sqlite"))
ko_text = "가나다라마바사아자차카타파하" * 10
for i in range(205):
    k = f"q-{i:03d}"
    # Deliberately reverse due_at order relative to subject order so F1 catches any page-1 vs continuation mismatch.
    ins_head(d5_db, "question", k, {"state": "open", "due_at": utc(NOW - 3600 - i), "asked_at": utc(NOW - 7200), "text": ko_text})
# FX-7: future-starting suppression whose entire window ends within 24h -> expiring_24h, priority 3 (NOT expired_active)
ins_head(d5_db, "suppression", "sp-future-24h", {"status": "active", "scope": "host", "target": "h1", "starts_at": utc(NOW + 3600), "until_at": utc(NOW + 7200), "reason": "short future"})
d5_db.commit()
d5_db.close()

# FX-3: fail-closed when after_subject is passed without kind
rc, fc = ont_at(d5_store, ["fn", "sql_decisions_due"], {"parameters": {"after_subject": "q-050"}}, now=NOW, role_env="lead")
assert rc == 0 and fc["answer"] == [], fc

# FX-3 + F1: full drain starting WITHOUT after_subject (page 1 omits cursor, pages 2+ pass last subject)
seen = []
cursor = None
sizes = []
while True:
    params = {"kind": "question_due"} if cursor is None else {"kind": "question_due", "after_subject": cursor}
    rc, pg = ont_at(d5_store, ["fn", "sql_decisions_due"], {"parameters": params}, now=NOW, role_env="lead")
    assert rc == 0 and len(json.dumps(pg["answer"], ensure_ascii=False).encode("utf-8")) <= 65536, (rc, len(pg.get("answer", [])))
    rows = pg["answer"]
    sizes.append(len(rows))
    seen.extend(r["subject"] for r in rows)
    if len(rows) < 80:
        break
    cursor = rows[-1]["subject"]
assert sizes == [80, 80, 45], sizes
assert len(seen) == 205 and set(seen) == {f"q-{i:03d}" for i in range(205)}, (len(seen), len(set(seen)))

# FX-7 assertion
rc, sp_res = ont_at(d5_store, ["fn", "sql_decisions_due"], {"parameters": {"kind": "suppression_review"}}, now=NOW, role_env="lead")
assert rc == 0 and len(sp_res["answer"]) == 1, sp_res
sp_row = sp_res["answer"][0]
assert sp_row["priority"] == 3 and sp_row["severity"] == "info" and sp_row["detail"].startswith("expiring_24h "), sp_row

# FX-4: adversarial escaping fixture (80 rows with quotes, newlines, C0 control chars, 4-byte emoji, 100-byte subjects -> bytes <= 65,536)
adv_store = STORE.parent / "store-w57-adv"
adv_store.mkdir(parents=True, exist_ok=True)
(adv_store / "roles.json").write_bytes((STORE / "roles.json").read_bytes())
rc, out = ont_at(adv_store, ["schema", "install", str(SCHEMA)])
assert rc == 0, out
adv_db = sqlite3.connect(str(adv_store / "work.sqlite"))
adv_text = '"\n\x01\x02\x03\x1f🚀' * 20
for i in range(80):
    subj = f"adv-{i:03d}-" + ("x" * 92)
    assert len(subj.encode("utf-8")) == 100
    ins_head(adv_db, "question", subj, {"state": "open", "due_at": utc(NOW - 3600), "asked_at": utc(NOW - 7200), "text": adv_text})
adv_db.commit()
adv_db.close()
rc, adv_out = ont_at(adv_store, ["fn", "sql_decisions_due"], {"parameters": {"kind": "question_due"}}, now=NOW, role_env="lead")
assert rc == 0 and len(adv_out["answer"]) == 80, adv_out
adv_bytes = len(json.dumps(adv_out["answer"], ensure_ascii=False).encode("utf-8"))
assert adv_bytes <= 65536, f"FX-4 byte cap exceeded: {adv_bytes}"
adv_ascii_bytes = len(json.dumps(adv_out["answer"], ensure_ascii=True).encode("utf-8"))
assert adv_ascii_bytes <= 65536, f"FX-4 ASCII-escaped byte cap exceeded: {adv_ascii_bytes}"
print(f"FX-4 adversarial 80-row byte size: utf8={adv_bytes} B, ascii_escaped={adv_ascii_bytes} B (<= 65536 B)")
# 33. Wave 19B (work@59): standing_prune_policy, restore_attestation, split V1/V2 Gate 2, legacy rules, least privilege
w59_store = STORE.parent / "store-w59"
w59_store.mkdir(parents=True, exist_ok=True)
(w59_store / "roles.json").write_bytes((STORE / "roles.json").read_bytes())
rc, out = ont_at(w59_store, ["schema", "install", str(SCHEMA)])
assert rc == 0 and out["result"]["version"] == VERSION, out

def w59_apply(action, rid, params, role="lead", now=NOW):
    body = {
        "action_type": action,
        "request_id": rid,
        "agent": "rehearsal-w59",
        "session": "rehearsal-w59",
        "role": role,
        "parameters": params,
    }
    return ont_at(w59_store, ["action", "apply"], body, now=now, role_env=None)

def w59_must_ok(action, rid, params, role="lead", now=NOW):
    rc, ans = w59_apply(action, rid, params, role=role, now=now)
    assert rc == 0 and ans.get("status") == "ok", (action, rid, rc, ans)
    return ans["result"]

def w59_must_refuse(action, rid, params, role="lead", now=NOW, want_failed=None, want_code=None):
    rc, ans = w59_apply(action, rid, params, role=role, now=now)
    assert rc == 2 and ans.get("status") == "refused", (action, rid, rc, ans)
    if want_code is not None:
        assert ans.get("code") == want_code, (action, rid, want_code, ans)
    if want_failed is not None:
        assert want_failed in (ans.get("failed") or []), (action, rid, want_failed, ans)
    return ans

def w59_make_word(tag, act_class, target, now=NOW):
    rec = w59_must_ok("record_request", f"w59-rq-{tag}", {
        "words": f"owner approves {tag}",
        "words_verified": True,
        "record": f"rec-{tag}",
        "reading": f"reading {tag}",
        "kind": "order",
        "topic": "w59",
        "said_at": utc(now),
    }, role="lead", now=now)
    req_id = next(e["id"] for e in rec["edits"] if e["id"]["object_type"] == "request")
    gw = w59_must_ok("grant_owner_word", f"w59-gw-{tag}", {
        "request": req_id,
        "act_class": act_class,
        "target": target,
    }, role="lead", now=now)
    return next(e["id"] for e in gw["edits"] if e["id"]["object_type"] == "owner_word")

import hashlib
def w59_sha(s):
    return hashlib.sha256(s.encode("utf-8")).hexdigest()

w59_host = oid("host", "local")
w59_must_ok("declare_host", "w59-dh", {"host": w59_host, "machine": "local-vps", "node": "local"})

SHA_M1 = "a" * 64
SHA_CT1 = "b" * 64
PIPE_1 = "c" * 64
KID_1 = "0123456789ABCDEF"
MD5_1 = "d" * 32
NONCE_1 = "e" * 64
SCOPE_V1 = w59_sha("v1-scope-1")
POLICY_V1_ID = "pol-v1-evals"
POLICY_V1 = oid("standing_prune_policy", POLICY_V1_ID)

# Grant negative checks
w_bad_scope = w59_make_word("bad-scope", "standing_policy_grant", f"ap-archive:policy:pol-bad:{SCOPE_V1}")
# Class-A with V1 refused
w59_must_refuse("grant_standing_prune_policy", "w59-pol-classa-v1", {
    "policy": oid("standing_prune_policy", "pol-bad"), "policy_id": "pol-bad",
    "classes": ["ont-v2-frozen"], "verification_profile": "v1_ciphertext_proof",
    "grace_days": 7, "max_bytes_per_cycle": 1024, "max_bytes_per_day": 2048,
    "max_files_per_cycle": 100, "canary_max_age_days": 30,
    "allowed_recipient_keyids": [KID_1], "scope_digest": SCOPE_V1,
    "min_dry_run_passes": 2, "expires_at": utc(NOW + 30 * 86400), "owner_word": w_bad_scope,
}, want_failed="policy_scope_invalid")
# V1 grace < 7 refused
w59_must_refuse("grant_standing_prune_policy", "w59-pol-grace", {
    "policy": oid("standing_prune_policy", "pol-bad"), "policy_id": "pol-bad",
    "classes": ["evals-gt7d"], "verification_profile": "v1_ciphertext_proof",
    "grace_days": 6, "max_bytes_per_cycle": 1024, "max_bytes_per_day": 2048,
    "max_files_per_cycle": 100, "canary_max_age_days": 30,
    "allowed_recipient_keyids": [KID_1], "scope_digest": SCOPE_V1,
    "min_dry_run_passes": 2, "expires_at": utc(NOW + 30 * 86400), "owner_word": w_bad_scope,
}, want_failed="policy_scope_invalid")
# Wildcard keyid refused
w59_must_refuse("grant_standing_prune_policy", "w59-pol-wild", {
    "policy": oid("standing_prune_policy", "pol-bad"), "policy_id": "pol-bad",
    "classes": ["evals-gt7d"], "verification_profile": "v1_ciphertext_proof",
    "grace_days": 7, "max_bytes_per_cycle": 1024, "max_bytes_per_day": 2048,
    "max_files_per_cycle": 100, "canary_max_age_days": 30,
    "allowed_recipient_keyids": ["0000000000000000"], "scope_digest": SCOPE_V1,
    "min_dry_run_passes": 2, "expires_at": utc(NOW + 30 * 86400), "owner_word": w_bad_scope,
}, want_failed="policy_scope_invalid")
# Expiry > 90d refused
w59_must_refuse("grant_standing_prune_policy", "w59-pol-exp", {
    "policy": oid("standing_prune_policy", "pol-bad"), "policy_id": "pol-bad",
    "classes": ["evals-gt7d"], "verification_profile": "v1_ciphertext_proof",
    "grace_days": 7, "max_bytes_per_cycle": 1024, "max_bytes_per_day": 2048,
    "max_files_per_cycle": 100, "canary_max_age_days": 30,
    "allowed_recipient_keyids": [KID_1], "scope_digest": SCOPE_V1,
    "min_dry_run_passes": 2, "expires_at": utc(NOW + 91 * 86400), "owner_word": w_bad_scope,
}, want_failed="policy_expiry_out_of_bounds")
# Non-lead denied
w59_must_refuse("grant_standing_prune_policy", "w59-pol-role", {
    "policy": oid("standing_prune_policy", "pol-bad"), "policy_id": "pol-bad",
    "classes": ["evals-gt7d"], "verification_profile": "v1_ciphertext_proof",
    "grace_days": 7, "max_bytes_per_cycle": 1024, "max_bytes_per_day": 2048,
    "max_files_per_cycle": 100, "canary_max_age_days": 30,
    "allowed_recipient_keyids": [KID_1], "scope_digest": SCOPE_V1,
    "min_dry_run_passes": 2, "expires_at": utc(NOW + 30 * 86400), "owner_word": w_bad_scope,
}, role="watch", want_code="not_granted")

# Grant valid V1 policy in dry_run using store-verified canonical policy target!
def w59_pol_target(pid, classes, profile, grace, cyc, day, files, canary, min_p, exp, kids, phase):
    base = (
        f"ap-archive:policy:{pid}:{profile}:{grace}:{cyc}:{day}:{files}:{canary}:{min_p}:{exp}:"
        f"{','.join(sorted(classes))}:{','.join(sorted(k.upper() for k in kids))}"
    )
    return base + (":v1-r25-ack" if phase == "enforce" and profile == "v1_ciphertext_proof" else "")

T_POL_EXP = utc(NOW + 30 * 86400)
w_grant_v1 = w59_make_word(
    "grant-v1",
    "standing_policy_grant",
    w59_pol_target(POLICY_V1_ID, ["evals-gt7d"], "v1_ciphertext_proof", 7, 1048576, 2097152, 1000, 30, 2, T_POL_EXP, [KID_1], "grant"),
)
# Mutating a single policy parameter (max_bytes_per_cycle) MUST be refused by store-computed target!
w59_must_refuse("grant_standing_prune_policy", "w59-pol-tampered", {
    "policy": POLICY_V1, "policy_id": POLICY_V1_ID,
    "classes": ["evals-gt7d"], "verification_profile": "v1_ciphertext_proof",
    "grace_days": 7, "max_bytes_per_cycle": 2097152, "max_bytes_per_day": 2097152,
    "max_files_per_cycle": 1000, "canary_max_age_days": 30,
    "allowed_recipient_keyids": [KID_1], "scope_digest": SCOPE_V1,
    "min_dry_run_passes": 2, "expires_at": T_POL_EXP, "owner_word": w_grant_v1,
}, want_failed="policy_grant_word_invalid")
w59_must_ok("grant_standing_prune_policy", "w59-pol-ok", {
    "policy": POLICY_V1, "policy_id": POLICY_V1_ID,
    "classes": ["evals-gt7d"], "verification_profile": "v1_ciphertext_proof",
    "grace_days": 7, "max_bytes_per_cycle": 1048576, "max_bytes_per_day": 2097152,
    "max_files_per_cycle": 1000, "canary_max_age_days": 30,
    "allowed_recipient_keyids": [KID_1], "scope_digest": SCOPE_V1,
    "min_dry_run_passes": 2, "expires_at": T_POL_EXP, "owner_word": w_grant_v1,
})

# Promote without :v1-r25-ack or before 72h refused
w_enf_noack = w59_make_word(
    "enf-noack",
    "standing_policy_enforce",
    w59_pol_target(POLICY_V1_ID, ["evals-gt7d"], "v1_ciphertext_proof", 7, 1048576, 2097152, 1000, 30, 2, T_POL_EXP, [KID_1], "grant"),
)
w59_must_refuse("promote_standing_prune_policy", "w59-prom-early", {
    "policy": POLICY_V1, "policy_id": POLICY_V1_ID, "owner_word": w_enf_noack,
}, now=NOW + 3600, want_failed="policy_burnin_not_met")

# Record 2 clean policy-scoped dry-run service passes for ap-disk-auto-prune.service
for idx in (1, 2):
    w59_must_ok("record_service_pass", f"w59-sp-{idx}", {
        "service": "ap-disk-auto-prune.service", "host": w59_host, "trigger": "manual",
        "started_at": utc(NOW + idx * 3600), "ended_at": utc(NOW + idx * 3600 + 5),
        "next_due_by": utc(NOW + idx * 3600 + 21600), "outcome": "ok",
        "members": [{"member": POLICY_V1_ID, "member_result": "ok", "reason_code": "dry_run_eligible", "detail": "ok"}],
    }, role="prune_runner", now=NOW + idx * 3600 + 5)

# After 72h, missing :v1-r25-ack MUST still be refused!
T_PROM = NOW + 72 * 3600 + 60
w59_must_refuse("promote_standing_prune_policy", "w59-prom-noack", {
    "policy": POLICY_V1, "policy_id": POLICY_V1_ID, "owner_word": w_enf_noack,
}, now=T_PROM, want_failed="policy_enforce_word_invalid")

# Promote with :v1-r25-ack succeeds!
w_enf_ack = w59_make_word(
    "enf-ack",
    "standing_policy_enforce",
    w59_pol_target(POLICY_V1_ID, ["evals-gt7d"], "v1_ciphertext_proof", 7, 1048576, 2097152, 1000, 30, 2, T_POL_EXP, [KID_1], "enforce"),
    now=T_PROM,
)
w59_must_ok("promote_standing_prune_policy", "w59-prom-ok", {
    "policy": POLICY_V1, "policy_id": POLICY_V1_ID, "owner_word": w_enf_ack,
}, now=T_PROM)

# Legacy archive (no ciphertext_sha256/recipient_keyid/pipeline_digest) + new 19A archive
A_LEGACY = oid("offload_archive", "evals-gt7d-legacy-01")
w59_must_ok("record_offload_archive", "w59-leg-rec", {
    "archive": A_LEGACY, "archive_class": "evals-gt7d", "state": "verified",
    "word_target": "ap-archive:evals-gt7d:evals-gt7d-legacy-01",
    "remote_id": "rem-leg", "md5": MD5_1, "remote_bytes": 1000, "sha256": SHA_M1,
}, role="watch", now=T_PROM)

A_NEW = oid("offload_archive", "evals-gt7d-new-01")
w59_must_ok("record_offload_archive", "w59-new-rec", {
    "archive": A_NEW, "archive_class": "evals-gt7d", "state": "verified",
    "word_target": "ap-archive:evals-gt7d:evals-gt7d-new-01",
    "remote_id": "rem-new", "md5": MD5_1, "remote_bytes": 1000, "sha256": SHA_M1,
    "ciphertext_sha256": SHA_CT1, "recipient_keyid": KID_1, "pipeline_digest": PIPE_1,
}, role="watch", now=T_PROM)

w59_must_refuse("auto_prune_offload_archive", "w59-ap-watch", {
    "archive": A_NEW, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="watch", now=T_PROM, want_code="not_granted")

T_PRUNE = T_PROM + 8 * 86400

# Restored v64 V1 branch checks (sql_auto_prune_gate_ok + auto_prune_offload_archive).
# stamp_offload_verified_at, record_key_canary, and record_restore_attestation were removed in work@65,
# so verified_at on the archives and the restore_attestation rows are seeded directly via ins_head.
def w59_gate(wt, bf=512, now=T_PRUNE):
    rc, ans = ont_at(w59_store, ["fn", "sql_auto_prune_gate_ok"], {
        "parameters": {"policy_key": POLICY_V1_ID, "archive_word_target": wt, "bytes_freed": bf},
    }, now=now, role_env="prune_runner")
    assert rc == 0 and ans.get("function") == "sql_auto_prune_gate_ok", (rc, ans)
    return ans["answer"]

def w59_seed_verified(aid, wt, extra):
    fields = {"archive_class": "evals-gt7d", "state": "verified", "word_target": wt,
              "remote_id": "rem-leg" if aid == "evals-gt7d-legacy-01" else "rem-new",
              "md5": MD5_1, "remote_bytes": 1000, "sha256": SHA_M1,
              "verified_at": utc(T_PROM), "updated_at": utc(T_PROM), **extra}
    w59_db = sqlite3.connect(str(w59_store / "work.sqlite"))
    wrapped = json.dumps({k: {"kind": "value", "value": v} for k, v in fields.items()})
    assert w59_db.execute("UPDATE history SET fields=? WHERE type='offload_archive' AND key=?", (wrapped, aid)).rowcount == 1, aid
    assert w59_db.execute("UPDATE heads SET fields=? WHERE type='offload_archive' AND key=?", (wrapped, aid)).rowcount == 1, aid
    w59_db.commit()
    w59_db.close()

w59_seed_verified("evals-gt7d-legacy-01", "ap-archive:evals-gt7d:evals-gt7d-legacy-01", {})
w59_seed_verified("evals-gt7d-new-01", "ap-archive:evals-gt7d:evals-gt7d-new-01", {
    "ciphertext_sha256": SHA_CT1, "recipient_keyid": KID_1, "pipeline_digest": PIPE_1,
})

# Key canary alone must NOT satisfy pipeline proof!
w59_db = sqlite3.connect(str(w59_store / "work.sqlite"))
ins_head(w59_db, "restore_attestation", "att-can-1", {
    "kind": "key_canary", "archive_class": "evals-gt7d", "pipeline_digest": PIPE_1,
    "manifest_sha256": SHA_M1, "ciphertext_sha256": SHA_CT1, "recipient_keyid": KID_1,
    "verifier_host": "pc", "verifier_key_id": "k1", "nonce_sha256": NONCE_1,
    "signature": "sig", "verified_at": utc(T_PRUNE), "recorded_at": utc(T_PRUNE),
})
w59_db.commit()
w59_db.close()
assert w59_gate("ap-archive:evals-gt7d:evals-gt7d-new-01") == "pipeline_digest_unverified"
w59_must_refuse("auto_prune_offload_archive", "w59-ap-nocanary-pipe", {
    "archive": A_NEW, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="prune_runner", now=T_PRUNE, want_failed="auto_prune_gate_refused")

# Legacy archive refused under V1.
assert w59_gate("ap-archive:evals-gt7d:evals-gt7d-legacy-01") == "legacy_requires_v2"
w59_must_refuse("auto_prune_offload_archive", "w59-ap-legacy-v1", {
    "archive": A_LEGACY, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="prune_runner", now=T_PRUNE, want_failed="auto_prune_gate_refused")

# Legacy archive_v2 attestation (legacy_source=True) must NOT satisfy V1 pipeline proof!
w59_db = sqlite3.connect(str(w59_store / "work.sqlite"))
ins_head(w59_db, "restore_attestation", "att-v2-leg", {
    "kind": "archive_v2", "legacy_source": True, "archive": A_LEGACY,
    "archive_class": "evals-gt7d", "pipeline_digest": PIPE_1,
    "manifest_sha256": SHA_M1, "ciphertext_sha256": SHA_CT1, "recipient_keyid": KID_1,
    "verifier_host": "pc", "verifier_key_id": "k1", "nonce_sha256": NONCE_1,
    "signature": "sig-v2", "verified_at": utc(T_PRUNE), "recorded_at": utc(T_PRUNE),
})
w59_db.commit()
w59_db.close()
assert w59_gate("ap-archive:evals-gt7d:evals-gt7d-new-01") == "pipeline_digest_unverified"
w59_must_refuse("auto_prune_offload_archive", "w59-ap-only-legacy-pipe", {
    "archive": A_NEW, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="prune_runner", now=T_PRUNE, want_failed="auto_prune_gate_refused")

# Non-legacy archive_v2 attestation (legacy_source=False): grace check then full V1 success!
w59_db = sqlite3.connect(str(w59_store / "work.sqlite"))
ins_head(w59_db, "restore_attestation", "att-v2-new", {
    "kind": "archive_v2", "legacy_source": False, "archive": A_NEW,
    "archive_class": "evals-gt7d", "pipeline_digest": PIPE_1,
    "manifest_sha256": SHA_M1, "ciphertext_sha256": SHA_CT1, "recipient_keyid": KID_1,
    "verifier_host": "pc", "verifier_key_id": "k1", "nonce_sha256": NONCE_1,
    "signature": "sig-v2-new", "verified_at": utc(T_PRUNE), "recorded_at": utc(T_PRUNE),
})
w59_db.commit()
w59_db.close()
assert w59_gate("ap-archive:evals-gt7d:evals-gt7d-new-01", now=T_PROM + 6 * 86400) == "grace_not_elapsed"
w59_must_refuse("auto_prune_offload_archive", "w59-ap-early", {
    "archive": A_NEW, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="prune_runner", now=T_PROM + 6 * 86400, want_failed="auto_prune_gate_refused")
assert w59_gate("ap-archive:evals-gt7d:evals-gt7d-new-01", now=T_PRUNE) == "ok"
w59_must_ok("auto_prune_offload_archive", "w59-ap-ok", {
    "archive": A_NEW, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="prune_runner", now=T_PRUNE)
w59_must_ok("close_offload_archive", "w59-cl-ok", {
    "archive": A_NEW, "prune_policy_id": POLICY_V1_ID,
}, role="prune_runner", now=T_PRUNE)

w59_must_ok("revoke_standing_prune_policy", "w59-rev-ok", {
    "policy": POLICY_V1, "revoke_reason": "drill revoke",
}, role="prune_runner", now=T_PRUNE)
w59_must_refuse("auto_prune_offload_archive", "w59-ap-revoked", {
    "archive": A_LEGACY, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="prune_runner", now=T_PRUNE, want_failed="auto_prune_gate_refused")

# 34. work@60: what do I do next (sql_front_door), decisions that are judged, and the third design round. A store of its own.
STORE = STORE.parent / "store-w60"
STORE.mkdir(mode=0o700)
(STORE / "roles.json").write_bytes((STORE.parent / "store" / "roles.json").read_bytes())
ok(["schema", "install", str(SCHEMA)])
assert fn_at("sql_front_door", {}, None, tick()) == [], "an empty store has no row"
req_id = created(apply("record_request", "w60-req", dict(req_p, said_at=utc(NOW), reading="Order the w60 rehearsal.")), "request")


def front(section=None, **params):
    rows = fn_at("sql_front_door", params, None, NOW)
    assert all(len(r["text"].encode()) <= 200 and "\n" not in r["text"] for r in rows), rows
    places = [("intent", "owner", "broken", "hold", "more").index(r["section"]) for r in rows]
    assert places == sorted(places), rows
    return [r for r in rows if section in (None, r["section"])]


def note(intent, notes):
    apply("note_intent", "w60-note-%d" % NOW, {"intent": intent, "notes": notes})


# Intents: confirmed and assumed, the newest activity first; the next step is a line of the notes; drafts are counted.
i_next, crit_next = owing_intent("w60-next")
i_parked, _ = owing_intent("w60-parked")
i_long = oid("intent", "w60-long")
apply("draft_intent", "w60-long-draft", {"intent": i_long, "origin": req_id, "outcome": "A long next step.", "first_user": "Rehearsal."})
assert front("more") == [{"section": "more", "key": "draft", "text": "1 not shown", "at": "", "rank": 5}], front("more")
apply("assume_intent", "w60-long-assume", {"intent": i_long, "reason": "The Lead goes on."})
assert [(r["key"], r["text"]) for r in front("intent")] == [
    ("w60-long", "no next step recorded (criteria: 0 open, 0 passed)"), ("w60-parked", "no next step recorded (criteria: 1 open, 0 passed)"),
    ("w60-next", "no next step recorded (criteria: 1 open, 0 passed)")], front("intent")
note(i_long, "next: " + "\uac00" * 300)
note(i_parked, "Wave 1 is done.\nPARKED until the user's word.")
note(i_next, "DONE wave 1; the next one is planned.\r\nNEXT: run wave 2.\nnext: never reached.")
assert fields(i_next)["noted_at"] == utc(), fields(i_next)
apply("check_criterion", "w60-crit", {"criterion": crit_next, "state": "pass", "evidence": "read"})
rows = front("intent")
assert [r["key"] for r in rows] == ["w60-next", "w60-parked", "w60-long"] and [r["rank"] for r in rows] == [1, 2, 3], rows
assert rows[0]["text"] == "run wave 2. (criteria: 0 open, 1 passed)" and rows[0]["at"] == utc(), rows
assert rows[1]["text"] == "PARKED until the user's word. (criteria: 1 open, 0 passed)", rows
assert rows[2]["text"].startswith("\uac00" * 40) and rows[2]["text"].endswith("... (criteria: 0 open, 0 passed)"), rows
# The intents of the caller's directory come first, also from below it; a name that only begins like it is another one.
apply("amend_intent_metadata", "w60-dir", {"intent": i_long, "directory": "/work/w60"})
for directory, first in (("/work/w60", "w60-long"), ("/work/w60/wt/x", "w60-long"), ("/work/w60-other", "w60-next"), ("/work", "w60-next")):
    assert front("intent", directory=directory)[0]["key"] == first, directory
# What the limit leaves out is counted by section.
assert [(r["section"], r["key"], r["text"]) for r in front(limit=1)] == [
    ("intent", "w60-next", "run wave 2. (criteria: 0 open, 1 passed)"), ("more", "intent", "2 not shown")], front(limit=1)

# The owner: open questions to the user at once, then a request that nobody routed after an hour, equal readings once, the oldest first.
waiting = [created(apply("record_request", "w60-waiting-%d" % n, dict(req_p, words="w", reading=reading, said_at=utc(NOW))), "request")["native_key"]
           for n, reading in enumerate(["Move the timer.", "Recorded by the hook.", "Recorded by the hook."])]
for to in ("user", "design_lead"):
    apply("ask_question", "w60-ask-" + to, {"question": oid("question", "w60-q-" + to), "from": "rehearsal-lead", "to": to,
                                            "class": "clarification", "text": "Which\nroom?"})
apply("route_request", "w60-route", {"request": req_id, "subject": i_next})
assert [(r["key"], r["text"]) for r in front("owner")] == [("w60-q-user", "question: Which room?")], front("owner")
tick(3600)
owner = front("owner")
assert [(r["key"], r["text"]) for r in owner] == [("w60-q-user", "question: Which room?"), (waiting[0], "order not routed: Move the timer."),
                                                  (min(waiting[1:]), "order not routed: Recorded by the hook. (2 such requests)")], owner
assert owner[1]["at"] < owner[2]["at"], owner

# Broken: what a watch finding says fails now, repeated ones once; a pull request that did not land; a failed last install.
for key, kind, detector, severity, summary in (
        ("a", "incident", "watch:services", "act", "timer ap-x: did not fire"), ("b", "incident", "watch:services", "act", "timer ap-x: did not fire again"),
        ("c", "incident", "watch:storage", "act", "disk full"), ("d", "incident", "ap-unit", "act", "flaky check: t"),
        ("e", "security", "watch:bypass-audit", "act", "bypass of main"), ("f", "incident", "watch:host", "info", "idle"),
        ("g", "security", "a-reader", "urgent", "a key is public")):
    apply("open_finding", "w60-f-" + key, {"finding": oid("finding", "w60-f-" + key), "kind": kind, "detector": detector, "severity": severity, "summary": summary})
db = sqlite3.connect(str(STORE / "work.sqlite"))
merged = lambda pr, ago, outcome, **more: ins_head(db, "merge", "w60-m-%d-%d" % (pr, ago), dict(
    {"repository": "o/r", "pull_request": pr, "status": "closed", "outcome": outcome, "queued_at": utc(NOW - ago), "closed_at": utc(NOW - ago + 5)}, **more))
merged(1, 90, "conflict"), merged(1, 60, "landed")
merged(2, 90, "landed"), merged(2, 60, "failed", detail="pull_request_rule")
merged(3, 60, "withdrawn"), merged(4, 4 * 86400, "conflict")
merged(5, 90, "conflict"), ins_head(db, "merge", "w60-m-5-now", {"repository": "o/r", "pull_request": 5, "status": "started", "outcome": "pending", "queued_at": utc()})
installed = lambda name, ago, outcome, **more: ins_head(db, "install", "w60-i-%s-%d" % (name, ago), dict(
    {"target": oid("installed_artifact", "/bin/" + name), "status": "closed", "outcome": outcome, "started_at": utc(NOW - ago), "closed_at": utc(NOW - ago + 5)}, **more))
installed("ap", 50, "installed"), installed("ap", 40, "failed", code="pg_ddl_failed")
installed("ont", 50, "failed"), installed("ont", 40, "installed")
db.commit()
db.close()
broken = front("broken")
assert [(r["key"], r["text"]) for r in broken] == [
    ("w60-f-g", "a key is public"), ("w60-i-ap-40", "last install of /bin/ap ended failed (pg_ddl_failed)"),
    ("w60-m-2-60", "pull request 2 of o/r did not land: failed (pull_request_rule)"),
    ("w60-f-c", "disk full"), ("w60-f-a", "timer ap-x: did not fire (2 such findings)")], broken
assert {r["key"]: r["text"] for r in front("more")}["finding"].startswith("3 not shown, 2 of them to act on"), front("more")
apply("set_hold", "w60-hold", {"subject": i_next, "effect": "deliver " * 30, "until": "the answer"})
assert len(front("hold")) == 1 and len(front("hold")[0]["text"]) <= 120, front("hold")
assert [r["text"] for r in front("more", limit=0)][:4] == ["3 not shown", "3 not shown", "5 not shown", "1 not shown"], front(limit=0)


# Decisions: what one promises and when to judge it; a due one leads sql_decisions_due and is judged by the Lead once.
old, new = oid("decision", "w60-old"), oid("decision", "w60-new")
said = {"intent": i_next, "kind": "choice_where_silent", "statement": "Install from the merge record.", "reason": "It is checked.",
        "basis": "a design", "session": "rehearsal-lead"}
lead_refused("record_decision", "w60-d-bare", dict(said, decision=new, due_at=utc(NOW + 100)), "due_without_expected")
apply("record_decision", "w60-d-new", dict(said, decision=new, expected="No late delivery in 20 landings.", undo="Revert it.", due_at=utc(NOW + 100)))
apply("record_decision", "w60-d-old", dict(said, decision=old))
due = lambda: fn_at("sql_decisions_due", {}, "lead", NOW)
assert due()[0]["kind"] == "finding_open" and all(r["kind"] != "judge_decision" for r in due()), due()
tick(100)
assert (due()[0]["kind"], due()[0]["subject"], due()[0]["detail"]) == ("judge_decision", "w60-new", "No late delivery in 20 landings."), due()
assert {r["key"] for r in front("more")} == {"decision", "finding"}, front("more")
judged = {"decision": new, "outcome": "held", "note": "0 late in 20 landings: ap status."}
lead_refused("judge_decision", "w60-j-none", dict(judged, decision=oid("decision", "w60-none")), "decision_unknown")
refused(["action", "apply", "--client", "rehearsal"], "not_granted", now=tick(),
        body={"action_type": "judge_decision", "request_id": "w60-j-role", "agent": "rehearsal", "role": "design_lead", "parameters": judged})
apply("judge_decision", "w60-j-1", judged)
assert fields(new)["outcome"] == "held" and fields(new)["outcome_at"] == utc() and due()[0]["kind"] == "finding_open", fields(new)
lead_refused("judge_decision", "w60-j-2", dict(judged, outcome="failed"), "decision_judged")
apply("judge_decision", "w60-j-3", dict(judged, outcome="failed", reason="Two were late: the count had left them out."))
assert fields(new)["outcome"] == "failed", fields(new)
# A decision recorded before version 60 gets its promise by an action, once.
promise = {"decision": old, "expected": "No fallback in a week.", "undo": "Revert it.", "due_at": utc(NOW + 50)}
refused(["action", "apply", "--client", "rehearsal"], "not_granted", now=tick(),
        body={"action_type": "set_decision_expectation", "request_id": "w60-e-role", "agent": "rehearsal", "role": "design_lead", "parameters": promise})
apply("set_decision_expectation", "w60-e-1", promise)
assert (fields(old)["expected"], fields(old)["due_at"], fields(old)["statement"]) == (promise["expected"], promise["due_at"], said["statement"]), fields(old)
lead_refused("set_decision_expectation", "w60-e-2", dict(promise, expected="Something easier."), "expectation_closed")
lead_refused("set_decision_expectation", "w60-e-3", dict(promise, decision=oid("decision", "w60-none")), "decision_unknown")

# A third round: two reviewed versions of an intent's plan or design are the limit until it is amended or a decision allows one more.
round_p = lambda kind, version: {"kind": kind, "head": version * 40, "model": "fixture-model", "effort": "high", "prompt": "/tmp/p.md",
                                 "prompt_sha256": "d" * 64, "intent": i_parked}


def round_of(kind, version, verdict="repair"):
    rid = "w60-r-%d" % NOW
    review = created(apply("start_unit_review", rid, round_p(kind, version), role="dispatch"), "review")
    apply("close_unit_review", rid + "-close", {"review": review, "verdict": verdict, "report": "/tmp/r.md", "report_sha256": "e" * 64,
                                                "session": "rehearsal-reviewer"}, role="dispatch")


def allow(kind, rid):
    apply("record_decision", rid, dict(said, decision=oid("decision", rid), kind=kind, intent=i_parked))


round_of("plan", "1")
round_of("plan", "1", "accept")  # a second reader of the same version is no second round
round_of("design", "2", "abandoned")  # nor is a look that was given up
round_of("design", "3")
lead_refused("start_unit_review", "w60-r-third", round_p("plan", "4"), "design_rounds_spent")
lead_refused("start_unit_review", "w60-r-third-design", round_p("design", "4"), "design_rounds_spent")
# A second reader of round 2 is still allowed, and its close after a decision for round 3 does not block round 3.
assert fn_at("sql_design_rounds_spent", {"intent": i_parked, "head": "3" * 40}, None, NOW) == 0
assert fn_at("sql_design_rounds_spent", {"intent": i_parked, "head": "4" * 40}, None, NOW) == 1
assert fn_at("sql_design_rounds_spent", {"intent": i_parked}, None, NOW) == 1
r2_second = created(apply("start_unit_review", "w60-r2-second", round_p("design", "3"), role="dispatch"), "review")
round_of("packet", "4", "accept")  # a review of a pull request's diff has its own limits
allow("departure", "w60-allow-other")
lead_refused("start_unit_review", "w60-r-other", round_p("plan", "4"), "design_rounds_spent")
allow("approval_with_reason", "w60-allow")
apply("close_unit_review", "w60-r2-second-close", {"review": r2_second, "verdict": "accept", "report": "/tmp/r.md", "report_sha256": "e" * 64,
                                                   "session": "rehearsal-reviewer"}, role="dispatch")
round_of("plan", "4")
round_of("plan", "4", "accept")  # a second reader of an approved round 3 is no fourth round
lead_refused("start_unit_review", "w60-r-fourth", round_p("plan", "5"), "design_rounds_spent")
apply("amend_intent", "w60-amend", {"intent": i_parked, "constraints": "A smaller design."})
round_of("plan", "5")
assert fn_at("sql_design_rounds_spent", {"intent": i_parked}, None, NOW) == 0

# 35. work@61: an intent with a planned finding cannot end until the finding is moved, closed or dismissed.
i_open, _ = owing_intent("w61-open")
i_move, c_move = owing_intent("w61-move")
i_close, c_close = owing_intent("w61-close")
i_dismiss, _ = owing_intent("w61-dismiss")


def open_f(key, **more):
    f = oid("finding", key)
    p = {"finding": f, "kind": "drift", "detector": "rehearsal", "severity": "act", "summary": "Finding " + key + "."}
    p.update(more)
    apply("open_finding", key + "-open", p)
    return f


f_move = open_f("w61-f-move")
f_move_seen = fields(f_move)["first_seen_at"]
apply("plan_finding_as_intent", "w61-plan-move", {"finding": f_move, "intent": i_move})
# An open finding whose subject is the intent does not block its ending.
f_subj = open_f("w61-f-subj", subject=i_move)
apply("check_criterion", "w61-c-move", {"criterion": c_move, "state": "pass", "evidence": "Rehearsal."})
lead_refused("close_intent", "w61-close-blocked", {"intent": i_move, "reason": "Met."}, "findings_planned")
lead_refused("retire_intent", "w61-retire-blocked", {"intent": i_move, "reason": "Retired."}, "findings_planned")
tick(10)
apply("plan_finding_as_intent", "w61-move-to-open", {"finding": f_move, "intent": i_open})
assert fields(f_move)["intent"] == i_open and fields(f_move)["first_seen_at"] == f_move_seen, fields(f_move)
apply("close_intent", "w61-close-after-move", {"intent": i_move, "reason": "Met after moving the finding."})
assert fields(i_move)["status"] == "met", fields(i_move)

# An open criterion alone holds a confirmed intent back from met: the first use that `ap intent draft` adds
# (specs/ap/intent.md R30) is such a one. It does not hold it back from retired (R31).
i_first, c_first = owing_intent("w61-first-use")
lead_refused("close_intent", "w61-close-open-criterion", {"intent": i_first, "reason": "Met."}, "criterion_not_passed")
apply("check_criterion", "w61-c-first", {"criterion": c_first, "state": "pass", "evidence": "Rehearsal."})
apply("close_intent", "w61-close-first-use", {"intent": i_first, "reason": "Met after its first use."})
assert fields(i_first)["status"] == "met", fields(i_first)
i_unused, c_unused = owing_intent("w61-unused")
apply("retire_intent", "w61-retire-unused", {"intent": i_unused, "reason": "Retired before its first use."})
assert (fields(i_unused)["status"], fields(c_unused)["state"]) == ("retired", "open"), fields(i_unused)

# Closing the planned finding lets the intent close.
f_close = open_f("w61-f-close")
apply("plan_finding_as_intent", "w61-plan-close", {"finding": f_close, "intent": i_close})
apply("check_criterion", "w61-c-close", {"criterion": c_close, "state": "pass", "evidence": "Rehearsal."})
lead_refused("close_intent", "w61-close-blocked-2", {"intent": i_close, "reason": "Met."}, "findings_planned")
apply("close_finding", "w61-close-f", {"finding": f_close, "reason": "Fixed in the rehearsal."})
apply("close_intent", "w61-close-after-close", {"intent": i_close, "reason": "Met after closing the finding."})
assert fields(i_close)["status"] == "met", fields(i_close)

# Dismissing the planned finding lets the intent retire, even with an open subject finding.
f_dismiss = open_f("w61-f-dismiss")
apply("plan_finding_as_intent", "w61-plan-dismiss", {"finding": f_dismiss, "intent": i_dismiss})
open_f("w61-f-subj-ret", subject=i_dismiss)
lead_refused("retire_intent", "w61-retire-blocked-2", {"intent": i_dismiss, "reason": "Retired."}, "findings_planned")
apply("dismiss_finding", "w61-dismiss-f", {"finding": f_dismiss, "reason": "Not needed in the rehearsal."})
apply("retire_intent", "w61-retire-after-dismiss", {"intent": i_dismiss, "reason": "Retired after dismissing the finding."})
assert fields(i_dismiss)["status"] == "retired", fields(i_dismiss)

# Moving a finding planned on a unit into an open intent keeps first_seen_at and clears unit.
u_move = oid("unit", "w61-u-move")
f_unit = oid("finding", "w61-f-unit")
f_unit_seen = utc(NOW)
w61_db = sqlite3.connect(str(STORE / "work.sqlite"))
ins_head(w61_db, "unit", "w61-u-move", {"lane": "objective", "state": "running", "intent": i_open, "use": "rehearsal", "objective": "Hold a finding before it moves."})
ins_head(w61_db, "finding", "w61-f-unit", {"kind": "drift", "detector": "rehearsal", "severity": "act", "summary": "Finding w61-f-unit.", "state": "planned", "unit": u_move, "first_seen_at": f_unit_seen, "last_seen_at": f_unit_seen})
w61_db.commit()
w61_db.close()
tick(10)
apply("plan_finding_as_intent", "w61-move-from-unit", {"finding": f_unit, "intent": i_open}, role="design_lead")
assert fields(f_unit)["state"] == "planned" and fields(f_unit)["intent"] == i_open, fields(f_unit)
assert fields(f_unit)["first_seen_at"] == f_unit_seen and fields(f_unit).get("unit") is None, fields(f_unit)

# Planning into an ended or unknown intent, or planning a closed or dismissed finding, is refused.
lead_refused("plan_finding_as_intent", "w61-plan-retired", {"finding": f_subj, "intent": i_dismiss}, "intent_closed")
lead_refused("plan_finding_as_intent", "w61-plan-met", {"finding": f_subj, "intent": i_move}, "intent_closed")
lead_refused("plan_finding_as_intent", "w61-plan-unknown", {"finding": f_subj, "intent": oid("intent", "w61-none")}, "unknown_intent")
lead_refused("plan_finding_as_intent", "w61-plan-closed", {"finding": f_close, "intent": i_open}, "finding_not_live")
lead_refused("plan_finding_as_intent", "w61-plan-dismissed", {"finding": f_dismiss, "intent": i_open}, "finding_not_live")

# 36. work@62: v3_host_restore standing_prune_policy, claude-homes, disregarded_holds, burn-in without 72h, target <= 300B.
w62_store = STORE.parent / "store-w62"
w62_store.mkdir(parents=True, exist_ok=True)
(w62_store / "roles.json").write_bytes((STORE.parent / "store" / "roles.json").read_bytes())
rc, out = ont_at(w62_store, ["schema", "install", str(SCHEMA)])
assert rc == 0 and out["result"]["version"] == VERSION, out

def w62_apply(action, rid, params, role="lead", now=NOW):
    return ont_at(w62_store, ["action", "apply"], {
        "action_type": action, "request_id": rid, "agent": "rehearsal-w62",
        "session": "rehearsal-w62", "role": role, "parameters": params,
    }, now=now, role_env=None)

def w62_ok(action, rid, params, role="lead", now=NOW):
    rc, ans = w62_apply(action, rid, params, role=role, now=now)
    assert rc == 0 and ans.get("status") == "ok", (action, rid, rc, ans)
    return ans["result"]

def w62_refuse(action, rid, params, role="lead", now=NOW, want_failed=None, want_code=None):
    rc, ans = w62_apply(action, rid, params, role=role, now=now)
    assert rc == 2 and ans.get("status") == "refused", (action, rid, rc, ans)
    if want_code is not None:
        assert ans.get("code") == want_code, (action, rid, want_code, ans)
    if want_failed is not None:
        assert want_failed in (ans.get("failed") or []), (action, rid, want_failed, ans)
    return ans

def w62_fn(name, params, role="lead", now=NOW):
    rc, ans = ont_at(w62_store, ["fn", name], {"parameters": params}, now=now, role_env=role)
    assert rc == 0 and "answer" in ans, (name, params, rc, ans)
    return ans["answer"]

def w62_fn_refuse(name, params, role="lead", now=NOW, want_code=None):
    rc, ans = ont_at(w62_store, ["fn", name], {"parameters": params}, now=now, role_env=role)
    assert rc == 2 and ans.get("status") == "refused", (name, params, rc, ans)
    if want_code is not None:
        assert ans.get("code") == want_code, (name, want_code, ans)
    return ans

def w62_make_word(tag, act_class, target, now=NOW):
    rec = w62_ok("record_request", f"w62-rq-{tag}", {
        "words": f"owner approves {tag}", "words_verified": True, "record": f"rec-{tag}",
        "reading": f"reading {tag}", "kind": "order", "topic": "w62", "said_at": utc(now),
    }, role="lead", now=now)
    req_id = next(e["id"] for e in rec["edits"] if e["id"]["object_type"] == "request")
    gw = w62_ok("grant_owner_word", f"w62-gw-{tag}", {
        "request": req_id, "act_class": act_class, "target": target,
    }, role="lead", now=now)
    return next(e["id"] for e in gw["edits"] if e["id"]["object_type"] == "owner_word")

def w62_make_hold(tag, now, subject=None):
    p = {"effect": f"effect {tag}", "until": f"until {tag}"}
    if subject is not None:
        p["subject"] = subject
    res = w62_ok("set_hold", f"w62-hd-{tag}", p, role="lead", now=now)
    return next(e["id"] for e in res["edits"] if e["id"]["object_type"] == "hold")

def w62_target(pid, classes, profile, grace, cyc, day, files, canary, min_p, exp, kids, phase, holds=None):
    base = (
        f"ap-archive:policy:{pid}:{profile}:{grace}:{cyc}:{day}:{files}:{canary}:{min_p}:{exp}:"
        f"{','.join(sorted(classes))}:{','.join(sorted(k.upper() for k in kids))}"
    )
    if phase == "enforce" and profile == "v1_ciphertext_proof":
        return base + ":v1-r25-ack"
    if profile == "v3_host_restore":
        hk = ",".join(sorted(set(h["native_key"] for h in (holds or []))))
        return base + ":" + hk
    return base

W62_T0 = NOW
W62_EXP = utc(W62_T0 + 30 * 86400)
W62_KID = "0123456789ABCDEF"
W62_SCOPE = w59_sha("w62-scope")
W62_HOST = oid("host", "local")
w62_ok("declare_host", "w62-dh", {"host": W62_HOST, "machine": "local-vps", "node": "local"}, now=W62_T0)
W62_CLASSES = ["session-records", "agy-sessions", "claude-homes", "task-dirs", "evals-gt7d", "corpus-releases-old"]

# Point 4: sql_policy_scope_valid for v3_host_restore, v1 and v2.
def w62_scope(profile, classes, grace=1, cyc=1024, day=2048, files=10, canary=30, kids=None):
    return w62_fn("sql_policy_scope_valid", {
        "classes": classes, "verification_profile": profile, "grace_days": grace,
        "max_bytes_per_cycle": cyc, "max_bytes_per_day": day,
        "max_files_per_cycle": files, "canary_max_age_days": canary,
        "allowed_recipient_keyids": [W62_KID] if kids is None else kids,
    }, now=W62_T0)

assert w62_scope("v3_host_restore", W62_CLASSES, grace=1) == "ok"
assert w62_scope("v3_host_restore", W62_CLASSES, grace=0) == "v3_grace_too_short"
assert w62_scope("v3_host_restore", ["rebuildable"], grace=1) == "class_not_allowed_for_v3"
assert w62_scope("v3_host_restore", ["ont-v2-frozen"], grace=1) == "class_not_allowed_for_v3"
assert w62_scope("v3_host_restore", ["codex-homes"], grace=1) == "upload_only_class"
assert w62_scope("v3_host_restore", ["claude-homes"], grace=1, canary=0) == "canary_age_out_of_bounds"
assert w62_scope("v3_host_restore", ["claude-homes"], grace=1, kids=[]) == "empty_keyids"
assert w62_scope("v1_ciphertext_proof", ["claude-homes"], grace=7) == "class_requires_v3"
assert w62_scope("v2_pc_decrypt_attest", ["claude-homes"], grace=7) == "class_requires_v3"
assert w62_scope("v1_ciphertext_proof", ["evals-gt7d"], grace=7) == "ok"
assert w62_scope("v1_ciphertext_proof", ["task-dirs"], grace=7) == "class_a_requires_v2"
assert w62_scope("v2_pc_decrypt_attest", ["task-dirs"], grace=0) == "ok"

# Point 7: word target exact parity for v1/v2, and <= 300B proof + refusal (not cut) for v3_host_restore.
for prof, ph in (("v1_ciphertext_proof", "grant"), ("v1_ciphertext_proof", "enforce"), ("v2_pc_decrypt_attest", "grant"), ("v2_pc_decrypt_attest", "enforce")):
    got = w62_fn("sql_policy_word_target", {
        "policy_id": "pol-61", "classes": ["evals-gt7d"], "verification_profile": prof,
        "grace_days": 7, "max_bytes_per_cycle": 1024, "max_bytes_per_day": 2048,
        "max_files_per_cycle": 10, "canary_max_age_days": 30, "allowed_recipient_keyids": [W62_KID],
        "min_dry_run_passes": 1, "expires_at": W62_EXP, "phase": ph,
    }, now=W62_T0)
    want = w59_pol_target("pol-61", ["evals-gt7d"], prof, 7, 1024, 2048, 10, 30, 1, W62_EXP, [W62_KID], ph)
    assert got == want, (prof, ph, got, want)

w62_h39_a = oid("hold", "act-hd-" + "a" * 32)
w62_h39_b = oid("hold", "act-hd-" + "b" * 32)
assert len(w62_h39_a["native_key"]) == 39 and len(w62_h39_b["native_key"]) == 39
t_max_ok = w62_fn("sql_policy_word_target", {
    "policy_id": "p" * 8, "classes": W62_CLASSES, "verification_profile": "v3_host_restore",
    "grace_days": 1, "max_bytes_per_cycle": 5368709120, "max_bytes_per_day": 10737418240,
    "max_files_per_cycle": 50000, "canary_max_age_days": 30, "allowed_recipient_keyids": [W62_KID],
    "min_dry_run_passes": 1, "expires_at": W62_EXP, "phase": "grant",
    "disregarded_holds": [w62_h39_b, w62_h39_a],
}, now=W62_T0)
want_max_ok = w62_target("p" * 8, W62_CLASSES, "v3_host_restore", 1, 5368709120, 10737418240, 50000, 30, 1, W62_EXP, [W62_KID], "grant", [w62_h39_b, w62_h39_a])
assert t_max_ok == want_max_ok and len(t_max_ok.encode("utf-8")) <= 300, (len(t_max_ok.encode("utf-8")), t_max_ok)
w62_fn_refuse("sql_policy_word_target", {
    "policy_id": "p" * 40, "classes": W62_CLASSES, "verification_profile": "v3_host_restore",
    "grace_days": 1, "max_bytes_per_cycle": 5368709120, "max_bytes_per_day": 10737418240,
    "max_files_per_cycle": 50000, "canary_max_age_days": 30, "allowed_recipient_keyids": [W62_KID],
    "min_dry_run_passes": 1, "expires_at": W62_EXP, "phase": "grant",
    "disregarded_holds": [w62_h39_a, w62_h39_b],
}, now=W62_T0, want_code="function_answer_too_large")

# Create holds: h1, h2 before grant word (T0+10), h_lifted lifted before grant, h_after set at T0+10 (not strictly before).
W62_T_GRANT = W62_T0 + 10
h1 = w62_make_hold("h1", W62_T0, subject=W62_HOST)
h2 = w62_make_hold("h2", W62_T0 + 1, subject=W62_HOST)
h_lifted = w62_make_hold("h-lifted", W62_T0, subject=W62_HOST)
rec_lift = w62_ok("record_request", "w62-rq-lift", {
    "words": "lift h-lifted", "words_verified": True, "record": "rec-lift",
    "reading": "lift h-lifted", "kind": "order", "topic": "w62", "said_at": utc(W62_T0 + 2),
}, now=W62_T0 + 2)
rq_lift = next(e["id"] for e in rec_lift["edits"] if e["id"]["object_type"] == "request")
gw_lift = w62_ok("grant_owner_word", "w62-gw-lift", {"request": rq_lift, "act_class": "hold_lift", "hold": h_lifted}, now=W62_T0 + 2)
ow_lift = next(e["id"] for e in gw_lift["edits"] if e["id"]["object_type"] == "owner_word")
w62_ok("lift_hold", "w62-lift-hl", {"hold": h_lifted, "reason": "done", "owner_word": ow_lift}, now=W62_T0 + 3)
h_after = w62_make_hold("h-after", W62_T_GRANT, subject=W62_HOST)

# Grant v3 policy WITHOUT disregarded_holds
P_NOHOLD_ID = "polv3no"
P_NOHOLD = oid("standing_prune_policy", P_NOHOLD_ID)
w_nohold = w62_make_word("g-nohold", "standing_policy_grant", w62_target(P_NOHOLD_ID, W62_CLASSES, "v3_host_restore", 1, 1000, 1500, 10, 30, 1, W62_EXP, [W62_KID], "grant"), now=W62_T_GRANT)
w62_refuse("grant_standing_prune_policy", "w62-g-bad-class", {
    "policy": oid("standing_prune_policy", "polbadc"), "policy_id": "polbadc",
    "classes": ["rebuildable"], "verification_profile": "v3_host_restore",
    "grace_days": 1, "max_bytes_per_cycle": 1000, "max_bytes_per_day": 1500,
    "max_files_per_cycle": 10, "canary_max_age_days": 30, "allowed_recipient_keyids": [W62_KID],
    "scope_digest": W62_SCOPE, "min_dry_run_passes": 1, "expires_at": W62_EXP, "owner_word": w_nohold,
}, now=W62_T_GRANT, want_failed="policy_scope_invalid")
w62_refuse("grant_standing_prune_policy", "w62-g-grace0", {
    "policy": oid("standing_prune_policy", "polbadg"), "policy_id": "polbadg",
    "classes": ["claude-homes"], "verification_profile": "v3_host_restore",
    "grace_days": 0, "max_bytes_per_cycle": 1000, "max_bytes_per_day": 1500,
    "max_files_per_cycle": 10, "canary_max_age_days": 30, "allowed_recipient_keyids": [W62_KID],
    "scope_digest": W62_SCOPE, "min_dry_run_passes": 1, "expires_at": W62_EXP, "owner_word": w_nohold,
}, now=W62_T_GRANT, want_failed="policy_scope_invalid")
w62_refuse("grant_standing_prune_policy", "w62-g-wrong-word", {
    "policy": P_NOHOLD, "policy_id": P_NOHOLD_ID,
    "classes": ["claude-homes"], "verification_profile": "v3_host_restore",
    "grace_days": 1, "max_bytes_per_cycle": 1000, "max_bytes_per_day": 1500,
    "max_files_per_cycle": 10, "canary_max_age_days": 30, "allowed_recipient_keyids": [W62_KID],
    "scope_digest": W62_SCOPE, "min_dry_run_passes": 1, "expires_at": W62_EXP, "owner_word": w_nohold,
}, now=W62_T_GRANT, want_failed="policy_grant_word_invalid")
w62_ok("grant_standing_prune_policy", "w62-g-nohold-ok", {
    "policy": P_NOHOLD, "policy_id": P_NOHOLD_ID,
    "classes": W62_CLASSES, "verification_profile": "v3_host_restore",
    "grace_days": 1, "max_bytes_per_cycle": 1000, "max_bytes_per_day": 1500,
    "max_files_per_cycle": 10, "canary_max_age_days": 30, "allowed_recipient_keyids": [W62_KID],
    "scope_digest": W62_SCOPE, "min_dry_run_passes": 1, "expires_at": W62_EXP, "owner_word": w_nohold,
}, now=W62_T_GRANT)

# Grant v3 policy WITH 2 disregarded holds; test invalid hold sets first.
P_V3_ID = "polv3h2"
P_V3 = oid("standing_prune_policy", P_V3_ID)
for tag, bad_holds in (
    ("3holds", [h1, h2, h_after]),
    ("lifted", [h1, h_lifted]),
    ("after", [h1, h_after]),
    ("missing", [oid("hold", "w62-no-such-hold")]),
):
    w_bad = w62_make_word(f"g-{tag}", "standing_policy_grant", w62_target("polbadh", ["claude-homes"], "v3_host_restore", 1, 1000, 1500, 10, 30, 1, W62_EXP, [W62_KID], "grant", bad_holds), now=W62_T_GRANT)
    w62_refuse("grant_standing_prune_policy", f"w62-g-{tag}", {
        "policy": oid("standing_prune_policy", "polbadh"), "policy_id": "polbadh",
        "classes": ["claude-homes"], "verification_profile": "v3_host_restore",
        "grace_days": 1, "max_bytes_per_cycle": 1000, "max_bytes_per_day": 1500,
        "max_files_per_cycle": 10, "canary_max_age_days": 30, "allowed_recipient_keyids": [W62_KID],
        "scope_digest": W62_SCOPE, "min_dry_run_passes": 1, "expires_at": W62_EXP, "owner_word": w_bad,
        "disregarded_holds": bad_holds,
    }, now=W62_T_GRANT, want_failed="policy_disregarded_holds_invalid")

# v1 policy must refuse disregarded_holds
w_v1_dh = w62_make_word("g-v1dh", "standing_policy_grant", w62_target("polv1dh", ["evals-gt7d"], "v1_ciphertext_proof", 7, 1000, 1500, 10, 30, 1, W62_EXP, [W62_KID], "grant"), now=W62_T_GRANT)
w62_refuse("grant_standing_prune_policy", "w62-g-v1dh", {
    "policy": oid("standing_prune_policy", "polv1dh"), "policy_id": "polv1dh",
    "classes": ["evals-gt7d"], "verification_profile": "v1_ciphertext_proof",
    "grace_days": 7, "max_bytes_per_cycle": 1000, "max_bytes_per_day": 1500,
    "max_files_per_cycle": 10, "canary_max_age_days": 30, "allowed_recipient_keyids": [W62_KID],
    "scope_digest": W62_SCOPE, "min_dry_run_passes": 1, "expires_at": W62_EXP, "owner_word": w_v1_dh,
    "disregarded_holds": [h1],
}, now=W62_T_GRANT, want_failed="policy_disregarded_holds_invalid")

# Grant v3 policy with valid 2 disregarded holds [h2, h1] (unsorted input -> canonical sorted target)
w_v3 = w62_make_word("g-v3", "standing_policy_grant", w62_target(P_V3_ID, W62_CLASSES, "v3_host_restore", 1, 1000, 1500, 10, 30, 1, W62_EXP, [W62_KID], "grant", [h2, h1]), now=W62_T_GRANT)
w62_ok("grant_standing_prune_policy", "w62-g-v3-ok", {
    "policy": P_V3, "policy_id": P_V3_ID,
    "classes": W62_CLASSES, "verification_profile": "v3_host_restore",
    "grace_days": 1, "max_bytes_per_cycle": 1000, "max_bytes_per_day": 1500,
    "max_files_per_cycle": 10, "canary_max_age_days": 30, "allowed_recipient_keyids": [W62_KID],
    "scope_digest": W62_SCOPE, "min_dry_run_passes": 1, "expires_at": W62_EXP, "owner_word": w_v3,
    "disregarded_holds": [h2, h1],
}, now=W62_T_GRANT)

# Promotion: without pass -> refused; after degraded newest pass -> refused; after 1 clean pass (even after degraded, no 72h wait!) -> ok!
w_v3_enf = w62_make_word("e-v3", "standing_policy_enforce", w62_target(P_V3_ID, W62_CLASSES, "v3_host_restore", 1, 1000, 1500, 10, 30, 1, W62_EXP, [W62_KID], "enforce", [h1, h2]), now=W62_T_GRANT + 60)
w62_refuse("promote_standing_prune_policy", "w62-p-nopass", {"policy": P_V3, "policy_id": P_V3_ID, "owner_word": w_v3_enf}, now=W62_T_GRANT + 60, want_failed="policy_burnin_not_met")
# Clean pass then degraded newest pass -> refused
w62_ok("record_service_pass", "w62-sp-clean1", {
    "service": "ap-disk-auto-prune.service", "host": W62_HOST, "trigger": "manual",
    "started_at": utc(W62_T_GRANT + 10), "ended_at": utc(W62_T_GRANT + 15),
    "next_due_by": utc(W62_T_GRANT + 3600), "outcome": "ok",
    "members": [{"member": P_V3_ID, "member_result": "ok", "reason_code": "dry_run_eligible", "detail": "ok"}],
}, role="prune_runner", now=W62_T_GRANT + 15)
w62_ok("record_service_pass", "w62-sp-deg", {
    "service": "ap-disk-auto-prune.service", "host": W62_HOST, "trigger": "manual",
    "started_at": utc(W62_T_GRANT + 20), "ended_at": utc(W62_T_GRANT + 25),
    "next_due_by": utc(W62_T_GRANT + 3600), "outcome": "degraded",
    "members": [
        {"member": P_V3_ID, "member_result": "failed", "reason_code": "err", "detail": "bad"},
        {"member": "other-pol", "member_result": "ok", "reason_code": "ok", "detail": "ok"},
    ],
}, role="prune_runner", now=W62_T_GRANT + 25)
w62_refuse("promote_standing_prune_policy", "w62-p-deg", {"policy": P_V3, "policy_id": P_V3_ID, "owner_word": w_v3_enf}, now=W62_T_GRANT + 30, want_failed="policy_burnin_not_met")
# Another clean pass makes newest pass clean -> promotes immediately without 72h wait!
w62_ok("record_service_pass", "w62-sp-clean2", {
    "service": "ap-disk-auto-prune.service", "host": W62_HOST, "trigger": "manual",
    "started_at": utc(W62_T_GRANT + 35), "ended_at": utc(W62_T_GRANT + 40),
    "next_due_by": utc(W62_T_GRANT + 3600), "outcome": "ok",
    "members": [{"member": P_V3_ID, "member_result": "ok", "reason_code": "dry_run_eligible", "detail": "ok"}],
}, role="prune_runner", now=W62_T_GRANT + 40)
w62_ok("promote_standing_prune_policy", "w62-p-ok", {"policy": P_V3, "policy_id": P_V3_ID, "owner_word": w_v3_enf}, now=W62_T_GRANT + 45)

# v1 and v2 policies still wait 72h even with a clean pass!
for pid, prof, cls in (("polv1w", "v1_ciphertext_proof", ["evals-gt7d"]), ("polv2w", "v2_pc_decrypt_attest", ["task-dirs"])):
    pol = oid("standing_prune_policy", pid)
    wg = w62_make_word(f"g-{pid}", "standing_policy_grant", w62_target(pid, cls, prof, 7, 1000, 1500, 10, 30, 1, W62_EXP, [W62_KID], "grant"), now=W62_T_GRANT)
    w62_ok("grant_standing_prune_policy", f"w62-g-{pid}", {
        "policy": pol, "policy_id": pid, "classes": cls, "verification_profile": prof,
        "grace_days": 7, "max_bytes_per_cycle": 1000, "max_bytes_per_day": 1500,
        "max_files_per_cycle": 10, "canary_max_age_days": 30, "allowed_recipient_keyids": [W62_KID],
        "scope_digest": W62_SCOPE, "min_dry_run_passes": 1, "expires_at": W62_EXP, "owner_word": wg,
    }, now=W62_T_GRANT)
    w62_ok("record_service_pass", f"w62-sp-{pid}", {
        "service": "ap-disk-auto-prune.service", "host": W62_HOST, "trigger": "manual",
        "started_at": utc(W62_T_GRANT + 50), "ended_at": utc(W62_T_GRANT + 55),
        "next_due_by": utc(W62_T_GRANT + 3600), "outcome": "ok",
        "members": [{"member": pid, "member_result": "ok", "reason_code": "dry_run_eligible", "detail": "ok"}],
    }, role="prune_runner", now=W62_T_GRANT + 55)
    we = w62_make_word(f"e-{pid}", "standing_policy_enforce", w62_target(pid, cls, prof, 7, 1000, 1500, 10, 30, 1, W62_EXP, [W62_KID], "enforce"), now=W62_T_GRANT + 60)
    w62_refuse("promote_standing_prune_policy", f"w62-p-{pid}-early", {"policy": pol, "policy_id": pid, "owner_word": we}, now=W62_T_GRANT + 3600, want_failed="policy_burnin_not_met")

# Gate checks (sql_auto_prune_gate_ok) for v3_host_restore!
# Only h1 and h2 are active (and disregarded by P_V3); h_after was lifted in thought? No, lift h_after now so we can test ok, then add 3rd hold & no-subject hold.
rec_la = w62_ok("record_request", "w62-rq-la", {
    "words": "lift h-after", "words_verified": True, "record": "rec-la",
    "reading": "lift h-after", "kind": "order", "topic": "w62", "said_at": utc(W62_T_GRANT + 100),
}, now=W62_T_GRANT + 100)
rq_la = next(e["id"] for e in rec_la["edits"] if e["id"]["object_type"] == "request")
gw_la = w62_ok("grant_owner_word", "w62-gw-la", {"request": rq_la, "act_class": "hold_lift", "hold": h_after}, now=W62_T_GRANT + 100)
ow_la = next(e["id"] for e in gw_la["edits"] if e["id"]["object_type"] == "owner_word")
w62_ok("lift_hold", "w62-lift-ha", {"hold": h_after, "reason": "done", "owner_word": ow_la}, now=W62_T_GRANT + 101)

# Active holds on an intent and on a unit must NOT block v3_host_restore gate!
i_w62 = oid("intent", "w62-intent")
w62_ok("draft_intent", "w62-di", {"intent": i_w62, "origin": rq_la, "outcome": "Hold target.", "first_user": "Rehearsal."}, now=W62_T_GRANT + 101)
w62_ok("assume_intent", "w62-ai", {"intent": i_w62, "reason": "Rehearsal."}, now=W62_T_GRANT + 101)
u_w62 = oid("unit", "w62-unit")
w62_db = sqlite3.connect(str(w62_store / "work.sqlite"))
ins_head(w62_db, "unit", "w62-unit", {"lane": "objective", "state": "draft", "intent": i_w62, "use": "rehearsal", "objective": "Hold target."})
w62_db.commit()
w62_db.close()
w62_make_hold("h-intent", W62_T_GRANT + 102, subject=i_w62)
w62_make_hold("h-unit", W62_T_GRANT + 102, subject=u_w62)

W62_T_ARCH = W62_T_GRANT + 200
W62_T_GATE = W62_T_ARCH + 86400 + 10  # > 1 day later

def w62_rec_arch(aid, cls="claude-homes", state="restorable", now=W62_T_ARCH, bytes_=600, files=5, sha=SHA_M1, rem="rem-1", md5=MD5_1, rbytes=700):
    p = {"archive": oid("offload_archive", aid), "archive_class": cls, "state": state, "word_target": f"ap-archive:{cls}:{aid}"}
    if bytes_ is not None: p["bytes"] = bytes_
    if files is not None: p["files"] = files
    if sha is not None: p["sha256"] = sha
    if rem is not None: p["remote_id"] = rem
    if md5 is not None: p["md5"] = md5
    if rbytes is not None: p["remote_bytes"] = rbytes
    w62_ok("record_offload_archive", f"w62-ra-{aid}", p, role="watch", now=now)
    return f"ap-archive:{cls}:{aid}"

def w62_gate(wt, bf=600, now=W62_T_GATE, pk=P_V3_ID):
    return w62_fn("sql_auto_prune_gate_ok", {"policy_key": pk, "archive_word_target": wt, "bytes_freed": bf}, now=now)

# Good archive (NO verified_at, NO attestation, NO keyid, NO canary!) with h1 & h2 disregarded + intent/unit holds active -> ok!
wt_ok = w62_rec_arch("ch-ok")
assert w62_gate(wt_ok) == "ok"
# Less than 1 day restorable -> grace_not_elapsed
assert w62_gate(wt_ok, now=W62_T_ARCH + 86400 - 1) == "grace_not_elapsed"
# Only verified (not restorable) -> archive_state_invalid
wt_ver = w62_rec_arch("ch-ver", state="verified")
assert w62_gate(wt_ver) == "archive_state_invalid"
# Missing proof fields: sha256 & remote_bytes refused by gate; remote_id & md5 also refused at write time by record_offload_archive.
assert w62_gate(w62_rec_arch("ch-nosh", sha=None)) == "archive_proof_incomplete"
w62_db = sqlite3.connect(str(w62_store / "work.sqlite"))
ins_head(w62_db, "offload_archive", "ch-norb", {"archive_class": "claude-homes", "state": "restorable", "word_target": "ap-archive:claude-homes:ch-norb", "bytes": 600, "files": 5, "sha256": SHA_M1, "remote_id": "rem-1", "md5": MD5_1, "updated_at": utc(W62_T_ARCH)})
w62_db.commit()
w62_db.close()
assert w62_gate("ap-archive:claude-homes:ch-norb") == "archive_proof_incomplete"
for tag, extra in (("norem", {"md5": MD5_1, "remote_bytes": 700}), ("nomd5", {"remote_id": "rem-1", "remote_bytes": 700})):
    w62_refuse("record_offload_archive", f"w62-ra-ch-{tag}", {
        "archive": oid("offload_archive", f"ch-{tag}"), "archive_class": "claude-homes", "state": "restorable",
        "word_target": f"ap-archive:claude-homes:ch-{tag}", "bytes": 600, "files": 5, "sha256": SHA_M1, **extra,
    }, role="watch", now=W62_T_ARCH, want_failed="archive_verified_proof_missing")
# Missing / exceeded bounds
assert w62_gate(w62_rec_arch("ch-noby", bytes_=None)) == "archive_bytes_missing"
assert w62_gate(w62_rec_arch("ch-nofi", files=None)) == "archive_files_missing"
assert w62_gate(wt_ok, bf=601) == "bytes_freed_exceeds_archive"
assert w62_gate(w62_rec_arch("ch-bigb", bytes_=1001), bf=100) == "bytes_cycle_exceeded"
assert w62_gate(w62_rec_arch("ch-bigf", files=11), bf=100) == "files_cycle_exceeded"
# Policy still in dry_run -> policy_not_enforced
assert w62_gate(wt_ok, pk=P_NOHOLD_ID) == "policy_not_enforced"
# Expired policy -> policy_expired
assert w62_gate(wt_ok, now=W62_T0 + 31 * 86400) == "policy_expired"
# Third active hold on host -> active_hold_blocks_prune
h3 = w62_make_hold("h3-host", W62_T_GATE - 5, subject=W62_HOST)
assert w62_gate(wt_ok) == "active_hold_blocks_prune"
rec_l3 = w62_ok("record_request", "w62-rq-l3", {
    "words": "lift h3", "words_verified": True, "record": "rec-l3",
    "reading": "lift h3", "kind": "order", "topic": "w62", "said_at": utc(W62_T_GATE - 3),
}, now=W62_T_GATE - 3)
rq_l3 = next(e["id"] for e in rec_l3["edits"] if e["id"]["object_type"] == "request")
gw_l3 = w62_ok("grant_owner_word", "w62-gw-l3", {"request": rq_l3, "act_class": "hold_lift", "hold": h3}, now=W62_T_GATE - 3)
ow_l3 = next(e["id"] for e in gw_l3["edits"] if e["id"]["object_type"] == "owner_word")
w62_ok("lift_hold", "w62-lift-h3", {"hold": h3, "reason": "done", "owner_word": ow_l3}, now=W62_T_GATE - 2)
# Legacy active hold without subject (cannot be created by set_hold) -> active_hold_blocks_prune
w62_db = sqlite3.connect(str(w62_store / "work.sqlite"))
ins_head(w62_db, "hold", "w62-h-nosub", {"status": "active", "effect": "legacy", "until": "done", "set_at": utc(W62_T0)})
w62_db.commit()
w62_db.close()
assert w62_gate(wt_ok) == "active_hold_blocks_prune"
w62_db = sqlite3.connect(str(w62_store / "work.sqlite"))
w62_db.execute("DELETE FROM heads WHERE type = 'hold' AND key = 'w62-h-nosub'")
w62_db.commit()
w62_db.close()

# Auto-prune + close WITHOUT owner_word succeeds, and 24h ceiling then refuses a second 1000-byte archive!
w62_ok("auto_prune_offload_archive", "w62-ap-ok", {
    "archive": oid("offload_archive", "ch-ok"), "policy": P_V3, "policy_key": P_V3_ID, "deleted": 5, "bytes_freed": 600,
}, role="prune_runner", now=W62_T_GATE)
w62_ok("close_offload_archive", "w62-cl-ok", {
    "archive": oid("offload_archive", "ch-ok"), "prune_policy_id": P_V3_ID,
}, role="prune_runner", now=W62_T_GATE)
wt_day = w62_rec_arch("ch-day", bytes_=950, now=W62_T_ARCH)
assert w62_gate(wt_day, bf=950) == "bytes_day_exceeded"  # 600 + 950 = 1550 > 1500

# Revoked policy refuses
w62_ok("revoke_standing_prune_policy", "w62-rev-v3", {"policy": P_V3, "revoke_reason": "done"}, role="prune_runner", now=W62_T_GATE)
assert w62_gate(wt_day, bf=500) == "policy_not_active"

# 37. work@63: sql_builder_outcomes.
w63_store = STORE.parent / "store-w63"
w63_store.mkdir(parents=True, exist_ok=True)
(w63_store / "roles.json").write_bytes((STORE.parent / "store" / "roles.json").read_bytes())
rc, out = ont_at(w63_store, ["schema", "install", str(SCHEMA)])
assert rc == 0 and out.get("status") == "ok", f"w63 install: rc={rc} out={out}"


def w63_fn(since, role="watch"):
    rc, ans = ont_at(w63_store, ["fn", "sql_builder_outcomes"], {"parameters": {"since": since}}, now=NOW, role_env=role)
    assert rc == 0 and ans.get("function") == "sql_builder_outcomes", f"w63 fn: rc={rc} ans={ans}"
    return ans["answer"]


assert w63_fn("2026-11-01T00:00:00Z") == []
w63_db = sqlite3.connect(str(w63_store / "work.sqlite"))
w63_ref = lambda t, k: oid(t, k)
w63_sha = lambda tag: hashlib.sha256(tag.encode()).hexdigest()
# Runs: alias `opus` + full name `claude-opus-4-6` (both high), sonnet alias, gemini-helium-high, run without effort.
ins_head(w63_db, "run", "w63-r-opus-alias", {"role": "implementer", "runtime": "claude", "model": "opus", "effort": "high", "status": "closed", "state": "done", "started_at": "2026-11-01T10:00:00Z"})
ins_head(w63_db, "run", "w63-r-opus-full", {"role": "implementer", "runtime": "claude", "model": "claude-opus-4-6", "effort": "high", "status": "closed", "state": "done", "started_at": "2026-11-02T10:00:00Z"})
ins_head(w63_db, "run", "w63-r-sonnet", {"role": "implementer", "runtime": "claude", "model": "claude-sonnet-4-6", "effort": "medium", "status": "closed", "state": "done", "started_at": "2026-11-03T10:00:00Z"})
ins_head(w63_db, "run", "w63-r-gemini", {"role": "implementer", "runtime": "agy", "model": "gemini-helium-high", "status": "closed", "state": "done", "started_at": "2026-11-04T10:00:00Z"})
# Unit u1: first look repair (opus alias), then accept (opus full) -> 1 first look, 1 repair, 0 accepted; 2 merges with merged_commit -> landed 1.
ins_head(w63_db, "review", "w63-rv-u1-1", {"kind": "packet", "unit": w63_ref("unit", "u1"), "author_run": w63_ref("run", "w63-r-opus-alias"), "status": "closed", "verdict": "repair", "started_at": "2026-11-10T10:00:00Z"})
ins_head(w63_db, "review", "w63-rv-u1-2", {"kind": "packet", "unit": w63_ref("unit", "u1"), "author_run": w63_ref("run", "w63-r-opus-full"), "status": "closed", "verdict": "accept", "started_at": "2026-11-10T12:00:00Z"})
ins_head(w63_db, "merge", "w63-m-u1-a", {"repository": "o/r", "pull_request": 101, "unit": w63_ref("unit", "u1"), "status": "closed", "outcome": "landed", "merged_commit": w63_sha("m1")[:40]})
ins_head(w63_db, "merge", "w63-m-u1-b", {"repository": "o/r", "pull_request": 101, "unit": w63_ref("unit", "u1"), "status": "closed", "outcome": "landed", "merged_commit": w63_sha("m2")[:40]})
# PR-only subject (no unit): earlier review without author_run IS the first look, so later accept (claude-opus-4-6) is not counted.
ins_head(w63_db, "review", "w63-rv-pr1-noauth", {"kind": "packet", "repository": "o/r", "pull_request": 202, "status": "closed", "verdict": "repair", "started_at": "2026-11-09T10:00:00Z"})
ins_head(w63_db, "review", "w63-rv-pr1-auth", {"kind": "packet", "repository": "o/r", "pull_request": 202, "author_run": w63_ref("run", "w63-r-opus-full"), "status": "closed", "verdict": "accept", "started_at": "2026-11-11T10:00:00Z"})
# PR-only subject (no unit): first look has full model name (claude-opus-4-6), joins alias row; not landed.
ins_head(w63_db, "review", "w63-rv-pr2-auth", {"kind": "packet", "repository": "o/r", "pull_request": 203, "author_run": w63_ref("run", "w63-r-opus-full"), "status": "closed", "verdict": "accept", "started_at": "2026-11-11T12:00:00Z"})
# Unit u2: first look before :since (repair), second look after :since (accept) -> excluded entirely when :since = 2026-11-10T00:00:00Z.
ins_head(w63_db, "review", "w63-rv-u2-early", {"kind": "packet", "unit": w63_ref("unit", "u2"), "author_run": w63_ref("run", "w63-r-sonnet"), "status": "closed", "verdict": "repair", "started_at": "2026-11-05T10:00:00Z"})
ins_head(w63_db, "review", "w63-rv-u2-late", {"kind": "packet", "unit": w63_ref("unit", "u2"), "author_run": w63_ref("run", "w63-r-sonnet"), "status": "closed", "verdict": "accept", "started_at": "2026-11-12T10:00:00Z"})
# Unit u3: absent effort derives trailing -high, carried_from review ignored.
ins_head(w63_db, "review", "w63-rv-u3-carried", {"kind": "packet", "unit": w63_ref("unit", "u3"), "author_run": w63_ref("run", "w63-r-gemini"), "carried_from": w63_ref("review", "w63-rv-u1-2"), "status": "closed", "verdict": "repair", "started_at": "2026-11-10T08:00:00Z"})
ins_head(w63_db, "review", "w63-rv-u3-first", {"kind": "packet", "unit": w63_ref("unit", "u3"), "author_run": w63_ref("run", "w63-r-gemini"), "status": "closed", "verdict": "accept", "started_at": "2026-11-10T09:00:00Z"})
w63_db.commit()
w63_db.close()

w63_rows = w63_fn("2026-11-10T00:00:00Z", role="watch")
assert w63_rows == [
    {"model": "opus", "effort": "high", "first_looks": 2, "accepted": 1, "repair": 1, "landed": 1},
    {"model": "gemini-helium", "effort": "high", "first_looks": 1, "accepted": 1, "repair": 0, "landed": 0},
], w63_rows
# Default grant (no role), lead, and rule can also call it.
for r in (None, "lead", "rule"):
    assert w63_fn("2026-11-10T00:00:00Z", role=r) == w63_rows, r
# Including the early review brings u2 (sonnet) in.
w63_all = w63_fn("2026-11-01T00:00:00Z", role="watch")
assert len(w63_all) == 3 and w63_all[2] == {"model": "sonnet", "effort": "medium", "first_looks": 1, "accepted": 0, "repair": 1, "landed": 0}, w63_all

# Extra key/tie/landing checks: look-alike unit key vs PR key, same started_at tie-break, unit review landed by PR-only merge.
w63_db = sqlite3.connect(str(w63_store / "work.sqlite"))
# Look-alike unit key ("o/r:303") and PR-only review (o/r #303) must stay distinct.
ins_head(w63_db, "review", "w63-rv-like-u", {"kind": "packet", "unit": w63_ref("unit", "o/r:303"), "author_run": w63_ref("run", "w63-r-sonnet"), "status": "closed", "verdict": "repair", "started_at": "2026-11-20T10:00:00Z"})
ins_head(w63_db, "review", "w63-rv-like-pr", {"kind": "packet", "repository": "o/r", "pull_request": 303, "author_run": w63_ref("run", "w63-r-gemini"), "status": "closed", "verdict": "accept", "started_at": "2026-11-20T11:00:00Z"})
# Unit key with ASCII unit separator ("o/r\x1f304") and PR-only review (o/r #304) must stay distinct.
ins_head(w63_db, "review", "w63-rv-sep-u", {"kind": "packet", "unit": w63_ref("unit", "o/r\x1f304"), "author_run": w63_ref("run", "w63-r-sonnet"), "status": "closed", "verdict": "repair", "started_at": "2026-11-20T10:10:00Z"})
ins_head(w63_db, "review", "w63-rv-sep-pr", {"kind": "packet", "repository": "o/r", "pull_request": 304, "author_run": w63_ref("run", "w63-r-gemini"), "status": "closed", "verdict": "accept", "started_at": "2026-11-20T11:10:00Z"})
# Same started_at tie-break by _key ASC picks w63-rv-u4-a (gemini, repair) over w63-rv-u4-b (sonnet, accept).
ins_head(w63_db, "review", "w63-rv-u4-a", {"kind": "packet", "unit": w63_ref("unit", "u4"), "author_run": w63_ref("run", "w63-r-gemini"), "status": "closed", "verdict": "repair", "started_at": "2026-11-20T12:00:00Z"})
ins_head(w63_db, "review", "w63-rv-u4-b", {"kind": "packet", "unit": w63_ref("unit", "u4"), "author_run": w63_ref("run", "w63-r-sonnet"), "status": "closed", "verdict": "accept", "started_at": "2026-11-20T12:00:00Z"})
# Review with unit + repo/pr landed by merge with only repo/pr (no unit).
ins_head(w63_db, "review", "w63-rv-u5-1", {"kind": "packet", "unit": w63_ref("unit", "u5"), "repository": "o/r", "pull_request": 505, "author_run": w63_ref("run", "w63-r-opus-full"), "status": "closed", "verdict": "accept", "started_at": "2026-11-20T13:00:00Z"})
ins_head(w63_db, "merge", "w63-m-u5-pronly", {"repository": "o/r", "pull_request": 505, "status": "closed", "outcome": "landed", "merged_commit": w63_sha("m5")[:40]})
w63_db.commit()
w63_db.close()

w63_edge = w63_fn("2026-11-20T00:00:00Z", role="watch")
assert w63_edge == [
    {"model": "gemini-helium", "effort": "high", "first_looks": 3, "accepted": 2, "repair": 1, "landed": 0},
    {"model": "sonnet", "effort": "medium", "first_looks": 2, "accepted": 0, "repair": 2, "landed": 0},
    {"model": "opus", "effort": "high", "first_looks": 1, "accepted": 1, "repair": 0, "landed": 1},
], w63_edge

# work@63 policy classes through the engine: v3_host_restore accepts units-closed-gt7d and deliver-reviews-gt7d;
# v1_ciphertext_proof still refuses deliver-reviews-gt7d.
def w63_apply(action, rid, params, role="lead", now=NOW):
    return ont_at(w63_store, ["action", "apply"], {
        "action_type": action, "request_id": rid, "agent": "rehearsal-w63",
        "session": "rehearsal-w63", "role": role, "parameters": params,
    }, now=now, role_env=None)

def w63_ok(action, rid, params, role="lead", now=NOW):
    rc, ans = w63_apply(action, rid, params, role=role, now=now)
    assert rc == 0 and ans.get("status") == "ok", (action, rid, rc, ans)
    return ans["result"]

def w63_refuse(action, rid, params, role="lead", now=NOW, want_failed=None):
    rc, ans = w63_apply(action, rid, params, role=role, now=now)
    assert rc == 2 and ans.get("status") == "refused", (action, rid, rc, ans)
    if want_failed is not None:
        assert want_failed in (ans.get("failed") or []), (action, rid, want_failed, ans)
    return ans

def w63_make_word(tag, act_class, target, now=NOW):
    rec = w63_ok("record_request", f"w63-rq-{tag}", {
        "words": f"owner approves {tag}", "words_verified": True, "record": f"rec-{tag}",
        "reading": f"reading {tag}", "kind": "order", "topic": "w63", "said_at": utc(now),
    }, role="lead", now=now)
    req_id = next(e["id"] for e in rec["edits"] if e["id"]["object_type"] == "request")
    gw = w63_ok("grant_owner_word", f"w63-gw-{tag}", {
        "request": req_id, "act_class": act_class, "target": target,
    }, role="lead", now=now)
    return next(e["id"] for e in gw["edits"] if e["id"]["object_type"] == "owner_word")

def w63_gate(pk, wt, bf=400, now=NOW):
    rc, ans = ont_at(w63_store, ["fn", "sql_auto_prune_gate_ok"], {
        "parameters": {"policy_key": pk, "archive_word_target": wt, "bytes_freed": bf},
    }, now=now, role_env="lead")
    assert rc == 0 and "answer" in ans, (pk, wt, rc, ans)
    return ans["answer"]

W63_T0 = NOW
W63_EXP = utc(W63_T0 + 30 * 86400)
W63_HOST = oid("host", "local")
W63_CLASSES = ["units-closed-gt7d", "deliver-reviews-gt7d"]
w63_ok("declare_host", "w63-dh", {"host": W63_HOST, "machine": "local-vps", "node": "local"}, now=W63_T0)

# v1_ciphertext_proof still refuses deliver-reviews-gt7d through the engine.
w63_v1_word = w63_make_word("g-v1dr", "standing_policy_grant", w62_target("polv1dr", ["deliver-reviews-gt7d"], "v1_ciphertext_proof", 7, 1000, 1500, 10, 30, 1, W63_EXP, [W62_KID], "grant"), now=W63_T0)
w63_refuse("grant_standing_prune_policy", "w63-g-v1dr", {
    "policy": oid("standing_prune_policy", "polv1dr"), "policy_id": "polv1dr",
    "classes": ["deliver-reviews-gt7d"], "verification_profile": "v1_ciphertext_proof",
    "grace_days": 7, "max_bytes_per_cycle": 1000, "max_bytes_per_day": 1500,
    "max_files_per_cycle": 10, "canary_max_age_days": 30, "allowed_recipient_keyids": [W62_KID],
    "scope_digest": W62_SCOPE, "min_dry_run_passes": 1, "expires_at": W63_EXP, "owner_word": w63_v1_word,
}, now=W63_T0, want_failed="policy_scope_invalid")

# Grant and promote v3_host_restore naming units-closed-gt7d and deliver-reviews-gt7d.
P_W63_ID = "polv3w63"
P_W63 = oid("standing_prune_policy", P_W63_ID)
w63_g_word = w63_make_word("g-v3w63", "standing_policy_grant", w62_target(P_W63_ID, W63_CLASSES, "v3_host_restore", 1, 1000, 1500, 10, 30, 1, W63_EXP, [W62_KID], "grant"), now=W63_T0 + 10)
w63_ok("grant_standing_prune_policy", "w63-g-v3w63", {
    "policy": P_W63, "policy_id": P_W63_ID,
    "classes": W63_CLASSES, "verification_profile": "v3_host_restore",
    "grace_days": 1, "max_bytes_per_cycle": 1000, "max_bytes_per_day": 1500,
    "max_files_per_cycle": 10, "canary_max_age_days": 30, "allowed_recipient_keyids": [W62_KID],
    "scope_digest": W62_SCOPE, "min_dry_run_passes": 1, "expires_at": W63_EXP, "owner_word": w63_g_word,
}, now=W63_T0 + 10)
w63_ok("record_service_pass", "w63-sp-clean", {
    "service": "ap-disk-auto-prune.service", "host": W63_HOST, "trigger": "manual",
    "started_at": utc(W63_T0 + 20), "ended_at": utc(W63_T0 + 25),
    "next_due_by": utc(W63_T0 + 3600), "outcome": "ok",
    "members": [{"member": P_W63_ID, "member_result": "ok", "reason_code": "dry_run_eligible", "detail": "ok"}],
}, role="prune_runner", now=W63_T0 + 25)
w63_e_word = w63_make_word("e-v3w63", "standing_policy_enforce", w62_target(P_W63_ID, W63_CLASSES, "v3_host_restore", 1, 1000, 1500, 10, 30, 1, W63_EXP, [W62_KID], "enforce"), now=W63_T0 + 30)
w63_ok("promote_standing_prune_policy", "w63-p-v3w63", {"policy": P_W63, "policy_id": P_W63_ID, "owner_word": w63_e_word}, now=W63_T0 + 35)

# auto_prune_offload_archive: refused with one proof missing, admitted only with every proof in place.
W63_T_ARCH = W63_T0 + 200
W63_T_GATE = W63_T_ARCH + 86400 + 10
w63_ok("record_offload_archive", "w63-ra-dr-nosha", {
    "archive": oid("offload_archive", "dr-nosha"), "archive_class": "deliver-reviews-gt7d", "state": "restorable",
    "word_target": "ap-archive:deliver-reviews-gt7d:dr-nosha", "bytes": 400, "files": 3,
    "remote_id": "rem-1", "md5": MD5_1, "remote_bytes": 500,
}, role="watch", now=W63_T_ARCH)
assert w63_gate(P_W63_ID, "ap-archive:deliver-reviews-gt7d:dr-nosha", bf=400, now=W63_T_GATE) == "archive_proof_incomplete"
w63_refuse("auto_prune_offload_archive", "w63-ap-dr-nosha", {
    "archive": oid("offload_archive", "dr-nosha"), "policy": P_W63, "policy_key": P_W63_ID, "deleted": 3, "bytes_freed": 400,
}, role="prune_runner", now=W63_T_GATE, want_failed="auto_prune_gate_refused")
for aid, cls in (("dr-ok", "deliver-reviews-gt7d"), ("uc-ok", "units-closed-gt7d")):
    w63_ok("record_offload_archive", f"w63-ra-{aid}", {
        "archive": oid("offload_archive", aid), "archive_class": cls, "state": "restorable",
        "word_target": f"ap-archive:{cls}:{aid}", "bytes": 400, "files": 3,
        "sha256": SHA_M1, "remote_id": "rem-1", "md5": MD5_1, "remote_bytes": 500,
    }, role="watch", now=W63_T_ARCH)
    w63_ok("auto_prune_offload_archive", f"w63-ap-{aid}", {
        "archive": oid("offload_archive", aid), "policy": P_W63, "policy_key": P_W63_ID, "deleted": 3, "bytes_freed": 400,
    }, role="prune_runner", now=W63_T_GATE)

# 38. work@64: see_finding_again and reopen_finding refresh optional summary.
def w64_get(fid):
    rc, ans = ont_raw(["get"], body={"id": fid})
    assert rc == 0 and ans.get("status") == "ok", (fid, rc, ans)
    fields = ans["result"]["objects"][0]["observations"][-1]["fields"]
    return {k: v.get("value") for k, v in fields.items()}

w64_f = oid("finding", "w64-refresh")
apply("open_finding", "w64-open", {
    "finding": w64_f, "kind": "incident", "detector": "watch:checks",
    "severity": "act", "summary": "dependabot o/r: 1 open, highest medium",
    "evidence": "open alerts: 1, highest severity: medium",
}, role="watch")
got = w64_get(w64_f)
assert got["summary"] == "dependabot o/r: 1 open, highest medium", got
assert got["evidence"] == "open alerts: 1, highest severity: medium", got

# Omitting summary on see_finding_again leaves the stored summary unchanged.
apply("see_finding_again", "w64-see-omit", {
    "finding": w64_f, "evidence": "open alerts: 2, highest severity: high",
}, role="watch")
got = w64_get(w64_f)
assert got["summary"] == "dependabot o/r: 1 open, highest medium", got
assert got["evidence"] == "open alerts: 2, highest severity: high", got

# Supplying summary on see_finding_again refreshes summary and evidence together.
apply("see_finding_again", "w64-see-set", {
    "finding": w64_f, "summary": "dependabot o/r: 2 open, highest high",
    "evidence": "open alerts: 2, highest severity: high",
}, role="watch")
got = w64_get(w64_f)
assert got["summary"] == "dependabot o/r: 2 open, highest high", got
assert got["evidence"] == "open alerts: 2, highest severity: high", got

# Summary empty string or over 600 bytes is refused invalid_parameter.
refused(["action", "apply", "--client", "rehearsal"], "invalid_parameter", now=tick(),
        role_env="watch",
        body={"action_type": "see_finding_again", "request_id": "w64-see-empty",
              "agent": "rehearsal", "session": "rehearsal-watch", "role": "watch",
              "parameters": {"finding": w64_f, "summary": "", "evidence": "e"}})
refused(["action", "apply", "--client", "rehearsal"], "invalid_parameter", now=tick(),
        role_env="watch",
        body={"action_type": "see_finding_again", "request_id": "w64-see-long",
              "agent": "rehearsal", "session": "rehearsal-watch", "role": "watch",
              "parameters": {"finding": w64_f, "summary": "x" * 601, "evidence": "e"}})

# Close, then reopen WITHOUT summary leaves stored summary unchanged.
apply("close_finding", "w64-close-1", {"finding": w64_f, "reason": "cleared"}, role="watch")
apply("reopen_finding", "w64-reopen-omit", {
    "finding": w64_f, "evidence": "open alerts: 3, highest severity: critical",
}, role="watch")
got = w64_get(w64_f)
assert got["state"] == "open", got
assert got["summary"] == "dependabot o/r: 2 open, highest high", got
assert got["evidence"] == "open alerts: 3, highest severity: critical", got

# Close, then verify empty string or over-600-byte summary is refused on reopen_finding.
apply("close_finding", "w64-close-2", {"finding": w64_f, "reason": "cleared"}, role="watch")
refused(["action", "apply", "--client", "rehearsal"], "invalid_parameter", now=tick(),
        role_env="watch",
        body={"action_type": "reopen_finding", "request_id": "w64-reopen-empty",
              "agent": "rehearsal", "session": "rehearsal-watch", "role": "watch",
              "parameters": {"finding": w64_f, "summary": "", "evidence": "e"}})
refused(["action", "apply", "--client", "rehearsal"], "invalid_parameter", now=tick(),
        role_env="watch",
        body={"action_type": "reopen_finding", "request_id": "w64-reopen-long",
              "agent": "rehearsal", "session": "rehearsal-watch", "role": "watch",
              "parameters": {"finding": w64_f, "summary": "y" * 601, "evidence": "e"}})

# Reopen WITH summary refreshes summary and evidence together.
apply("reopen_finding", "w64-reopen-set", {
    "finding": w64_f, "summary": "dependabot o/r: 3 open, highest critical",
    "evidence": "open alerts: 3, highest severity: critical",
}, role="watch")
got = w64_get(w64_f)
assert got["state"] == "open", got
assert got["summary"] == "dependabot o/r: 3 open, highest critical", got
assert got["evidence"] == "open alerts: 3, highest severity: critical", got

print("work schema rehearsal: ok")

# 39. work@65: removed actions refuse unknown_action; record_decision refuses kind depth with depth_retired
# and accepts approval_with_reason with a request.
STORE = STORE.parent / "store-w65"
STORE.mkdir(mode=0o700)
(STORE / "roles.json").write_bytes((STORE.parent / "store" / "roles.json").read_bytes())
ok(["schema", "install", str(SCHEMA)])
refused(["action", "apply", "--client", "rehearsal"], "unknown_action", now=tick(),
        body={"action_type": "add_unit", "request_id": "w65-add-unit", "agent": "rehearsal",
              "session": "rehearsal-lead", "role": "lead", "parameters": {}})
w65_req = created(apply("record_request", "w65-req", dict(req_p, words="Approve under v65.", said_at=utc(NOW))), "request")
w65_intent = oid("intent", "w65-intent")
apply("draft_intent", "w65-draft", {"intent": w65_intent, "origin": w65_req, "outcome": "Verify v65.", "first_user": "Rehearsal."})
w65_dec = {"intent": w65_intent, "statement": "Choice recorded under v65.", "reason": "Checking depth_retired.",
           "basis": "version 65 rehearsal", "session": "rehearsal-lead", "request": w65_req}
lead_refused("record_decision", "w65-depth", dict(w65_dec, decision=oid("decision", "w65-depth"), kind="depth"), "depth_retired")
apply("record_decision", "w65-awr", dict(w65_dec, decision=oid("decision", "w65-awr"), kind="approval_with_reason"))
assert fields(oid("decision", "w65-awr"))["kind"] == "approval_with_reason"
print("v65 ont-sql rehearsal: ok")

# 40. Restored v64 checks for definitions kept in work@65 (isolated stores).
STORE = STORE.parent / "store-v64-restored"
STORE.mkdir(mode=0o700)
(STORE / "roles.json").write_bytes((STORE.parent / "store" / "roles.json").read_bytes())
ok(["schema", "install", str(SCHEMA)])

r64_p = {"words": "Rehearse kept v64 rules.", "words_verified": True, "reading": "Verify kept rules.",
         "kind": "order", "topic": "rehearsal/v64-kept", "said_at": utc(NOW)}
r64_req = created(apply("record_request", "r64-req-1", r64_p), "request")
r64_intent = oid("intent", "rehearsal-v64-kept")
apply("draft_intent", "r64-intent-1", {"intent": r64_intent, "origin": r64_req, "outcome": "Kept v64 checks pass.", "first_user": "Rehearsal."})
apply("add_criterion", "r64-crit-1", {"intent": r64_intent, "statement": "Kept rules hold.", "check": "bash ontology/rehearsal.sh /usr/local/bin/ont"})
r64_yes = created(apply("record_request", "r64-req-yes", dict(r64_p, kind="answer", words="Confirmed.", said_at=utc(NOW + 5))), "request")
apply("route_request", "r64-route-yes", {"request": r64_yes, "subject": r64_intent})
apply("confirm_intent", "r64-confirm-1", {"intent": r64_intent, "by": r64_yes})
r64_host = oid("host", "pc")
apply("declare_host", "r64-host-pc", {"host": r64_host, "node": "pc-tailnet", "machine": "linux-x86_64"})
r64_trunk = oid("trunk", "owner/repo:main")
r64_base = "1" * 40
apply("declare_trunk", "r64-trunk-1", {"trunk": r64_trunk, "repository": "owner/repo", "branch": "main", "tip": r64_base})

# 40a. Views credit_pools and eval_runs, and sql_route_model (pool order, 15% fallback, recommended tier).
pool_5h = oid("credit_pool", "agy-ultra-5h")
pool_monthly = oid("credit_pool", "gcp-genai-monthly")
pool_gpu = oid("credit_pool", "colab-gpu-monthly")
apply("upsert_credit_pool", "r64-pool-1", {"credit_pool": pool_5h, "provider": "provider-a", "pool_kind": "rolling_5h",
                                           "remaining_pct": 80, "remaining_units": "80pct", "resets_at": "2026-12-08T15:00:00Z", "priority": 10}, role="watch")
apply("upsert_credit_pool", "r64-pool-2", {"credit_pool": pool_monthly, "provider": "provider-b", "pool_kind": "monthly_credit",
                                           "remaining_pct": 65, "remaining_units": "100usd", "expires_at": "2026-12-12T00:00:00Z", "priority": 20}, role="measure")
apply("upsert_credit_pool", "r64-pool-3", {"credit_pool": pool_gpu, "provider": "provider-c", "pool_kind": "gpu_unit",
                                           "remaining_pct": 90, "remaining_units": "400u", "priority": 30}, role="lead")
v_pools = ok(["render"], body={"view": "credit_pools", "args": {}})
v_pools = v_pools.get("result", v_pools)
assert v_pools["rows"] == 3 and "agy-ultra-5h" in v_pools["markdown"] and "gcp-genai-monthly" in v_pools["markdown"], v_pools

fn_route_high = fn("sql_route_model", {"risk_tier": "high"}, "dispatch")
assert len(fn_route_high) == 3 and fn_route_high[0]["pool_key"] == "agy-ultra-5h" and fn_route_high[0]["tier_rank"] == 1, fn_route_high
assert fn_route_high[0]["recommended_tier"] == "frontier_high" and fn_route_high[1]["pool_key"] == "gcp-genai-monthly", fn_route_high

apply("upsert_credit_pool", "r64-pool-1-low", {"credit_pool": pool_5h, "provider": "provider-a", "pool_kind": "rolling_5h",
                                               "remaining_pct": 10, "remaining_units": "10pct", "resets_at": "2026-12-08T15:00:00Z", "priority": 10}, role="watch")
fn_route_fallback = fn("sql_route_model", {"risk_tier": "low"}, "measure")
assert fn_route_fallback[0]["pool_key"] == "gcp-genai-monthly" and fn_route_fallback[0]["recommended_tier"] == "fast_low", fn_route_fallback
assert fn_route_fallback[-1]["pool_key"] == "agy-ultra-5h" and fn_route_fallback[-1]["route_reason"] == "depleted_fallback", fn_route_fallback

apply("record_eval_run", "r64-eval-1", {
    "suite": "intake", "target_model": "fixture-model", "effort": "high",
    "passed": 10, "failed": 0, "stopped": 0, "score_bps": 10000, "cost_usd_micros": 150000,
}, role="measure")
v_evals = ok(["render"], body={"view": "eval_runs", "args": {}})
v_evals = v_evals.get("result", v_evals)
assert v_evals["rows"] == 1 and "intake" in v_evals["markdown"] and "10000" in v_evals["markdown"], v_evals

# 40b. sql_owner_words (counts, holds_lifted, holds_lifted_by_class, class filter).
r64_h1 = created(apply("set_hold", "r64-hold-1", {"subject": r64_host, "effect": "r64-h1", "until": "rehearsal"}), "hold")
r64_h2 = created(apply("set_hold", "r64-hold-2", {"subject": r64_host, "effect": "r64-h2", "until": "rehearsal"}), "hold")
for idx, h in enumerate((r64_h1, r64_h2), 1):
    lift_rq = created(apply("record_request", f"r64-lift-rq-{idx}", dict(r64_p, kind="answer", words=f"Lift hold {idx}.", record=f"rec-r64-l{idx}", said_at=utc(tick()))), "request")
    lift_ow = created(apply("grant_owner_word", f"r64-lift-ow-{idx}", {"request": lift_rq, "act_class": "hold_lift", "hold": h}), "owner_word")
    apply("lift_hold", f"r64-lift-{idx}", {"hold": h, "reason": f"Lifted hold {idx}.", "owner_word": lift_ow})
    lf = fields_of(h)
    assert lf["role"] == "lead" and lf["role_from"] == "rule", lf
    if idx == 1:
        words_one = fn("sql_owner_words", {"since": "2026-01-01T00:00:00Z", "until": "2027-01-01T00:00:00Z"}, "lead")
        assert {"count": 1, "key": "with_word", "measure": "holds_lifted"} in words_one, words_one
        assert {"count": 1, "key": "hold_lift/used", "measure": "words"} in words_one, words_one
words_64 = fn("sql_owner_words", {"since": "2026-01-01T00:00:00Z", "until": "2027-01-01T00:00:00Z"}, "lead")
assert [r for r in words_64 if r["measure"] == "holds_lifted_by_class"] == [
    {"count": 2, "key": "needs_word/with_word/rule", "measure": "holds_lifted_by_class"}], words_64
V33 = ("words", "holds_lifted", "installs_by_word")
assert [r for r in words_64 if r["measure"] in V33] == [
    {"count": 2, "key": "with_word", "measure": "holds_lifted"}, {"count": 2, "key": "hold_lift/used", "measure": "words"}], words_64
assert not [r for r in words_64 if r["measure"] == "installs_by_class"], words_64
words_need = fn("sql_owner_words", {"since": "2026-01-01T00:00:00Z", "until": "2027-01-01T00:00:00Z", "class": "needs_word"}, "lead")
assert words_need == words_64, (words_need, words_64)
words_none = fn("sql_owner_words", {"since": "2026-01-01T00:00:00Z", "until": "2027-01-01T00:00:00Z", "class": "no_word_needed"}, "lead")
assert words_none == [r for r in words_64 if r["measure"] in V33], words_none

# 40c. request_merge 10-row review_same_family table + 2 accepted Dependabot merges + invalid model_family.
def r64_admission_review(tag, pr, head, family, author_family, admitted):
    p = {"kind": "packet", "repository": "owner/repo", "pull_request": pr, "head": head,
         "model": "fixture-model", "effort": "high", "prompt": f"/tmp/{tag}.md", "prompt_sha256": "d" * 64, "round": 1}
    if author_family != "dependabot":
        p["intent"] = r64_intent
    for name, value in [("family", family), ("author_family", author_family), ("same_family_admitted", admitted)]:
        if value is not None:
            p[name] = value
    rev = created(apply("start_unit_review", f"{tag}-start", p, role="dispatch"), "review")
    apply("close_unit_review", f"{tag}-close", {"review": rev, "verdict": "accept", "report": f"/tmp/{tag}-r.md",
                                                "report_sha256": "e" * 64, "session": "rehearsal-reviewer"}, role="dispatch")
    assert fields_of(rev).get("same_family_admitted") == admitted, (tag, fields_of(rev))
    return rev

def r64_merge_body(tag, pr, head, rev):
    return {"action_type": "request_merge", "request_id": f"{tag}-mreq", "agent": "rehearsal", "session": "rehearsal-lead",
            "role": "lead", "parameters": {"trunk": r64_trunk, "repository": "owner/repo", "pull_request": pr, "head": head,
                                           "review": rev, "head_branch": f"feat/{tag}", "requested_by": "rehearsal-lead"}}

r64_cases = [
    ("anthropic", "anthropic", None, False),
    ("anthropic", "anthropic", False, False),
    ("anthropic", "anthropic", True, True),
    ("openai", "anthropic", None, True),
    ("openai", "anthropic", False, True),
    ("openai", "anthropic", True, True),
    (None, "anthropic", None, False),
    (None, "anthropic", True, False),
    ("anthropic", None, True, False),
    (None, None, True, False),
]
for i, (family, author_family, admitted, applied) in enumerate(r64_cases):
    tag, pr, head = f"adm-{i}", 300 + i, f"{0xadd000 + i:040x}"
    rev = r64_admission_review(tag, pr, head, family, author_family, admitted)
    if applied:
        made = created(apply("request_merge", f"{tag}-mreq", r64_merge_body(tag, pr, head, rev)["parameters"]), "merge")
        assert made["object_type"] == "merge", (tag, made)
    else:
        refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(),
                body=r64_merge_body(tag, pr, head, rev), failed="review_same_family")

assert schema["value_types"]["model_family"]["enum"] == ["anthropic", "google", "openai", "dependabot"], schema["value_types"]["model_family"]
for i, family in enumerate(["openai", "anthropic"]):
    tag, pr, head = f"dep-{i}", 490 + i, f"{0xdeb000 + i:040x}"
    rev = r64_admission_review(tag, pr, head, family, "dependabot", None)
    got = fields_of(rev)
    assert (got["author_family"], got["family"]) == ("dependabot", family), got
    made = created(apply("request_merge", f"{tag}-mreq", r64_merge_body(tag, pr, head, rev)["parameters"]), "merge")
    assert made["object_type"] == "merge", (tag, made)
for i, (family, author_family) in enumerate([("openai", "bot"), ("bot", "dependabot")]):
    refused(["action", "apply", "--client", "rehearsal"], "invalid_parameter", now=tick(),
            body={"action_type": "start_unit_review", "request_id": f"dep-bad-{i}", "agent": "rehearsal",
                  "session": "rehearsal-dispatch", "role": "dispatch",
                  "parameters": {"kind": "packet", "repository": "owner/repo", "pull_request": 495 + i,
                                 "head": f"{0xdec000 + i:040x}", "model": "fixture-model", "effort": "high",
                                 "prompt": f"/tmp/dep-bad-{i}.md", "prompt_sha256": "d" * 64, "round": 1,
                                 "family": family, "author_family": author_family}})

# 40d. start_unit_review subject_required + Dependabot start; close_unit_review session_required, writer_cannot_review, abandoned exceptions.
g1_base = {"model": "fixture-model", "effort": "high", "prompt": "/tmp/g1.md", "prompt_sha256": "d" * 64, "round": 1}
for kind_unlinked in ("packet", "integrated", "integration", "design"):
    refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="subject_required",
            body={"action_type": "start_unit_review", "request_id": f"g1-unlinked-{kind_unlinked}", "agent": "rehearsal",
                  "session": "rehearsal-dispatch", "role": "dispatch",
                  "parameters": dict(g1_base, kind=kind_unlinked, head="a" * 40, author_family="anthropic")})
g1_dep = created(apply("start_unit_review", "g1-dep-start",
                       dict(g1_base, kind="packet", head="b" * 40, repository="owner/repo", pull_request=540,
                            family="openai", author_family="dependabot"), role="dispatch"), "review")
apply("close_unit_review", "g1-dep-close", {"review": g1_dep, "verdict": "accept", "report": "/tmp/g1-dep.md",
                                            "report_sha256": "e" * 64}, role="dispatch")
g1_int_1 = created(apply("start_unit_review", "g1-int-1",
                         dict(g1_base, kind="packet", head="c" * 39 + "1", intent=r64_intent), role="dispatch"), "review")
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="session_required",
        body={"action_type": "close_unit_review", "request_id": "g1-int-1-nosess", "agent": "rehearsal",
              "session": "rehearsal-dispatch", "role": "dispatch",
              "parameters": {"review": g1_int_1, "verdict": "accept", "report": "/tmp/g1-i1.md", "report_sha256": "e" * 64}})
apply("close_unit_review", "g1-int-1-ok", {"review": g1_int_1, "verdict": "accept", "report": "/tmp/g1-i1.md",
                                           "report_sha256": "e" * 64, "session": "g1-reviewer"}, role="dispatch")
g1_int_2 = created(apply("start_unit_review", "g1-int-2",
                         dict(g1_base, kind="packet", head="c" * 39 + "2", intent=r64_intent), role="dispatch"), "review")
apply("close_unit_review", "g1-int-2-abn", {"review": g1_int_2, "verdict": "abandoned"}, role="dispatch")

# Seed unit with writers=["g1-writer"] via ins_head (add_unit and record_head were removed in work@65).
g1_u = oid("unit", "g1-unit")
r64_db = sqlite3.connect(str(STORE / "work.sqlite"))
ins_head(r64_db, "unit", "g1-unit", {"lane": "objective", "state": "running", "intent": r64_intent,
                                     "objective": "Review subject.", "writers": ["g1-writer"], "head": "c" * 39 + "3"})
r64_db.commit()
r64_db.close()
g1_ur = created(apply("start_unit_review", "g1-ur-1",
                      dict(g1_base, kind="packet", head="c" * 39 + "3", unit=g1_u), role="dispatch"), "review")
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="session_required",
        body={"action_type": "close_unit_review", "request_id": "g1-ur-nosess", "agent": "rehearsal",
              "session": "rehearsal-dispatch", "role": "dispatch",
              "parameters": {"review": g1_ur, "verdict": "accept", "unit": g1_u, "report": "/tmp/g1-u.md", "report_sha256": "e" * 64}})
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="writer_cannot_review",
        body={"action_type": "close_unit_review", "request_id": "g1-ur-writer", "agent": "rehearsal",
              "session": "rehearsal-dispatch", "role": "dispatch",
              "parameters": {"review": g1_ur, "verdict": "accept", "unit": g1_u, "session": "g1-writer",
                             "report": "/tmp/g1-u.md", "report_sha256": "e" * 64}})
apply("close_unit_review", "g1-ur-abn", {"review": g1_ur, "verdict": "abandoned", "unit": g1_u}, role="dispatch")
g1_ur_ok = created(apply("start_unit_review", "g1-ur-ok-start",
                         dict(g1_base, kind="packet", head="c" * 39 + "3", unit=g1_u), role="dispatch"), "review")
apply("close_unit_review", "g1-ur-ok-close", {"review": g1_ur_ok, "verdict": "accept", "unit": g1_u,
                                              "session": "rehearsal-reviewer", "report": "/tmp/g1-u-ok.md",
                                              "report_sha256": "e" * 64}, role="dispatch")

# request_merge accepts an accepted unit at its head (kept from v64 lines 442 and 578; unit seeded via ins_head).
acc_head = "7" * 40
u_acc = oid("unit", "r64-acc-unit")
r64_db = sqlite3.connect(str(STORE / "work.sqlite"))
ins_head(r64_db, "unit", "r64-acc-unit", {
    "lane": "objective", "class": "plain", "intent": r64_intent, "objective": "Accepted unit for merge.",
    "state": "accepted", "head": acc_head, "added_at": utc(NOW - 600), "amended_at": utc(NOW - 600),
    "rounds": 1, "writers": ["r64-writer"],
})
r64_db.commit()
r64_db.close()
acc_rev = created(apply("start_unit_review", "r64-unit-rev", dict(
    g1_base, kind="packet", repository="owner/repo", pull_request=500, head=acc_head,
    unit=u_acc, family="openai", author_family="anthropic",
), role="dispatch"), "review")
apply("close_unit_review", "r64-unit-rev-close", {
    "review": acc_rev, "verdict": "accept", "unit": u_acc, "session": "rehearsal-reviewer",
    "report": "/tmp/r64-u.md", "report_sha256": "e" * 64,
}, role="dispatch")
acc_merge = created(apply("request_merge", "r64-unit-mreq", {
    "trunk": r64_trunk, "repository": "owner/repo", "pull_request": 500, "head": acc_head,
    "review": acc_rev, "unit": u_acc, "intent": r64_intent, "head_branch": "feat/r64-unit",
    "requested_by": "rehearsal-dispatch",
}, role="dispatch"), "merge")
assert acc_merge["object_type"] == "merge", acc_merge

# 40e. start_run, close_run, record_session, extend_session with readbacks.
t_run = created(apply("start_run", "g1-tel-start", {
    "role": "implementer", "runtime": "claude", "model": "fixture-model", "trace_id": "trace-start-1",
}, role="dispatch"), "run")
assert fields_of(t_run)["trace_id"] == "trace-start-1", fields_of(t_run)
apply("close_run", "g1-tel-close", {"run": t_run, "state": "ok"}, role="dispatch")
assert fields_of(t_run)["state"] == "ok" and fields_of(t_run)["trace_id"] == "trace-start-1", fields_of(t_run)

t_now, t_end, t_end2 = utc(NOW - 60), utc(NOW - 30), utc(NOW - 10)
s_run = created(apply("record_session", "g1-tel-rec", {
    "session": "sess-tel-54", "role": "lead", "runtime": "claude", "model": "fixture-model",
    "started_at": t_now, "ended_at": t_end, "effort": "medium", "settled_usd_micros": 1250000, "trace_id": "trace-sess-1",
}, role="measure"), "run")
sf = fields_of(s_run)
assert sf["effort"] == "medium" and sf["settled_usd_micros"] == 1250000 and sf["trace_id"] == "trace-sess-1", sf
apply("extend_session", "g1-tel-ext", {
    "run": s_run, "ended_at": t_end2, "effort": "high", "settled_usd_micros": 2500000,
}, role="measure")
sf2 = fields_of(s_run)
assert sf2["effort"] == "high" and sf2["settled_usd_micros"] == 2500000 and sf2["trace_id"] == "trace-sess-1", sf2

# 40f. record_request and route_request with lane (omitted lane preserved).
r55 = created(apply("record_request", "w55-req", {
    "words": "Run Wave 3", "words_verified": True, "reading": "Wave 3 order",
    "kind": "order", "topic": "w55", "said_at": utc(NOW), "lane": "execution_order",
}), "request")
assert fields_of(r55)["lane"] == "execution_order", fields_of(r55)
apply("route_request", "w55-route", {"request": r55, "subject": r64_intent})
assert fields_of(r55)["lane"] == "execution_order", fields_of(r55)
apply("route_request", "w55-route-lane", {"request": r55, "subject": r64_intent, "lane": "owner_approval"})
assert fields_of(r55)["lane"] == "owner_approval", fields_of(r55)

# 40g. upsert_automation_rule (four refusals, two accepted writes).
ar55_a = oid("automation_rule", "w55-rule-a")
ar55_b = oid("automation_rule", "w55-rule-b")
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="self_dependency_forbidden",
        body={"action_type": "upsert_automation_rule", "request_id": "w55-ar-self", "agent": "rehearsal",
              "session": "rehearsal-dispatch", "role": "dispatch",
              "parameters": {"automation_rule": ar55_a, "event_kind": "merge", "condition": "true",
                             "effect_action": "deliver:run", "enabled": True, "cooldown_seconds": 60,
                             "depends_on_rule": ar55_a}})
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="cooldown_negative",
        body={"action_type": "upsert_automation_rule", "request_id": "w55-ar-neg", "agent": "rehearsal",
              "session": "rehearsal-dispatch", "role": "dispatch",
              "parameters": {"automation_rule": ar55_a, "event_kind": "merge", "condition": "true",
                             "effect_action": "deliver:run", "enabled": True, "cooldown_seconds": -5}})
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="depends_on_rule_unknown",
        body={"action_type": "upsert_automation_rule", "request_id": "w55-ar-unk", "agent": "rehearsal",
              "session": "rehearsal-dispatch", "role": "dispatch",
              "parameters": {"automation_rule": ar55_a, "event_kind": "merge", "condition": "true",
                             "effect_action": "deliver:run", "enabled": True, "cooldown_seconds": 60,
                             "depends_on_rule": oid("automation_rule", "w55-missing")}})
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="mode_enabled_mismatch",
        body={"action_type": "upsert_automation_rule", "request_id": "w55-ar-mm1", "agent": "rehearsal",
              "session": "rehearsal-dispatch", "role": "dispatch",
              "parameters": {"automation_rule": ar55_a, "event_kind": "merge", "condition": "true",
                             "effect_action": "deliver:run", "enabled": True, "cooldown_seconds": 60, "mode": "paused"}})
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="mode_enabled_mismatch",
        body={"action_type": "upsert_automation_rule", "request_id": "w55-ar-mm2", "agent": "rehearsal",
              "session": "rehearsal-dispatch", "role": "dispatch",
              "parameters": {"automation_rule": ar55_a, "event_kind": "merge", "condition": "true",
                             "effect_action": "deliver:run", "enabled": False, "cooldown_seconds": 60, "mode": "active"}})
apply("upsert_automation_rule", "rule-1", {"automation_rule": oid("automation_rule", "rule-v30"), "event_kind": "review_ready",
                                           "condition": "state == waiting_signal", "effect_action": "resume_session", "enabled": True, "cooldown_seconds": 60}, role="dispatch")
apply("upsert_automation_rule", "w55-ar-a-ok", {
    "automation_rule": ar55_a, "event_kind": "merge", "condition": "true",
    "effect_action": "deliver:run", "enabled": True, "cooldown_seconds": 60,
    "partition_key": "repo:lifecycle-platform/core", "mode": "active",
}, role="dispatch")
apply("upsert_automation_rule", "w55-ar-b-ok", {
    "automation_rule": ar55_b, "event_kind": "install", "condition": "true",
    "effect_action": "unit:used", "enabled": False, "cooldown_seconds": 30,
    "depends_on_rule": ar55_a, "paused_reason": "test_pause", "auto_paused_at": utc(NOW), "mode": "paused",
}, role="dispatch")
assert fields_of(ar55_b)["depends_on_rule"] == ar55_a and fields_of(ar55_b)["mode"] == "paused", fields_of(ar55_b)

# 40h. Export hiding of unit.notes and unit.stop_detail (unit seeded via ins_head).
notes_u = oid("unit", "r64-notes-u")
r64_db = sqlite3.connect(str(STORE / "work.sqlite"))
ins_head(r64_db, "unit", "r64-notes-u", {
    "lane": "objective", "state": "stopped", "intent": r64_intent, "objective": "Export hiding unit.",
    "writers": [], "notes": "Restricted unit notes.", "stop_detail": "Restricted stop detail.",
})
r64_db.commit()
r64_db.close()
u_plain, u_absent, u_exported = search_all("unit", None), search_all("unit", False), search_all("unit", True)
assert u_plain == u_absent, (u_plain, u_absent)
assert [k for k, _ in u_plain] == [k for k, _ in u_exported] and u_plain
for p in ("notes", "stop_detail"):
    assert any(p in f for _, f in u_plain), p
    assert not any(p in f for _, f in u_exported), p
for (k, f), (_, g) in zip(u_plain, u_exported):
    assert g == {n: v for n, v in f.items() if n not in ("notes", "stop_detail")}, k
ug_plain = list(fields_of_answer(ok(["get"], body={"id": notes_u})["result"]))
ug_exported = list(fields_of_answer(ok(["get"], body={"id": notes_u, "export": True})["result"]))
assert ug_plain and ug_exported
assert all(p in ug_plain[-1] for p in ("notes", "stop_detail")), ug_plain[-1]
assert not any(p in f for f in ug_exported for p in ("notes", "stop_detail")), ug_exported

# 40i. close_install duration_negative (isolated store with synthetic installed_binaries target).
INST_BIN = STORE.parent / "inst55-bin"
INST_BIN.write_bytes(b"synthetic installed binary\n")
INST_STORE = STORE.parent / "inst55_store"
INST_STORE.mkdir()
(INST_STORE / "roles.json").write_bytes((STORE / "roles.json").read_bytes())
inst_schema = json.loads(json.dumps(schema))
inst_schema["sources"]["installed_binaries"]["paths"] = [str(INST_BIN.resolve())]
INST_SCHEMA_FILE = STORE.parent / "inst55.schema.json"
INST_SCHEMA_FILE.write_text(json.dumps(inst_schema, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")

def inst_call(args, body=None, now=None):
    cmd = [ONT, "--sql-store", str(INST_STORE)] + (["--now", str(now)] if now is not None else []) + args
    done = subprocess.run(cmd, input=json.dumps(body) if body is not None else None, text=True, capture_output=True)
    return done.returncode, json.loads(done.stdout)

assert inst_call(["schema", "install", str(INST_SCHEMA_FILE)])[0] == 0
assert inst_call(["index", "--source", "installed_binaries"])[0] == 0
art_key = str(INST_BIN.resolve())
rc, s_res = inst_call(["action", "apply", "--client", "rehearsal"], now=tick(), body={
    "action_type": "start_install", "request_id": "w55-inst-s", "agent": "rehearsal",
    "session": "rehearsal-deliver", "role": "deliver",
    "parameters": {
        "target": oid("installed_artifact", art_key), "kind": "rollback",
        "repository": "park-kyungchan/lifecycle-platform", "commit": "d" * 40,
        "from": "0" * 40, "attempt": 1, "by": "rehearsal",
    },
})
assert rc == 0 and s_res["status"] == "ok", (rc, s_res)
inst55_id = created(s_res["result"], "install")
rc, neg_res = inst_call(["action", "apply", "--client", "rehearsal"], now=tick(), body={
    "action_type": "close_install", "request_id": "w55-inst-neg", "agent": "rehearsal",
    "session": "rehearsal-deliver", "role": "deliver",
    "parameters": {
        "install": inst55_id, "outcome": "installed", "to": "ok",
        "duration_seconds": -1, "deliver_wait_seconds": 0, "build_seconds": 0,
    },
})
assert rc == 2 and neg_res["code"] == "submission_criteria" and "duration_negative" in neg_res["failed"], (rc, neg_res)
rc, ok_res = inst_call(["action", "apply", "--client", "rehearsal"], now=tick(), body={
    "action_type": "close_install", "request_id": "w55-inst-ok", "agent": "rehearsal",
    "session": "rehearsal-deliver", "role": "deliver",
    "parameters": {
        "install": inst55_id, "outcome": "installed", "to": "ok",
        "duration_seconds": 120, "deliver_wait_seconds": 20, "build_seconds": 100,
    },
})
assert rc == 0 and ok_res["status"] == "ok", (rc, ok_res)
rc, get_res = inst_call(["get"], body={"id": inst55_id})
inst_fields = {k: v.get("value") for k, v in get_res["result"]["objects"][0]["observations"][-1]["fields"].items()}
assert inst_fields["duration_seconds"] == 120 and inst_fields["build_seconds"] == 100, inst_fields

# 40j. sql_units_owing_use (isolated store; unit rows seeded via ins_head since add_unit/merge_unit/record_use were removed).
STORE = STORE.parent / "store-v64-owing"
STORE.mkdir(mode=0o700)
(STORE / "roles.json").write_bytes((STORE.parent / "store-v64-restored" / "roles.json").read_bytes())
ok(["schema", "install", str(SCHEMA)])
ow_req = created(apply("record_request", "ow-req", dict(r64_p, words="Owing use rehearsal.")), "request")
def r64_owing_intent(key):
    i = oid("intent", key)
    apply("draft_intent", key + "-draft", {"intent": i, "origin": ow_req, "outcome": "An intent of the v41 rehearsal.", "first_user": "Rehearsal."})
    crit = created(apply("add_criterion", key + "-crit", {"intent": i, "statement": "Its unit was used.", "check": "bash ontology/rehearsal.sh /usr/local/bin/ont"}), "criterion")
    yes = created(apply("record_request", key + "-yes", dict(r64_p, kind="answer", words="Confirmed.", said_at=utc(NOW + 6))), "request")
    apply("route_request", key + "-route", {"request": yes, "subject": i})
    apply("confirm_intent", key + "-confirm", {"intent": i, "by": yes})
    return i, crit

intent_met, crit_met = r64_owing_intent("rehearsal-v41-met")
intent_ret, _ = r64_owing_intent("rehearsal-v41-retired")
ow_db = sqlite3.connect(str(STORE / "work.sqlite"))
ow_base = {"state": "merged", "class": "plain", "use": "Run the v41 rehearsal.", "writers": [],
           "objective": "A unit that owes a use.", "merged_commit": "a" * 40, "ended_at": utc(NOW)}
ins_head(ow_db, "unit", "ow-met", dict(ow_base, lane="objective", intent=intent_met))
ins_head(ow_db, "unit", "ow-retired", dict(ow_base, lane="objective", intent=intent_ret))
ins_head(ow_db, "unit", "ow-none", dict(ow_base, lane="small"))
ins_head(ow_db, "unit", "ow-absent", dict(ow_base, lane="small", intent=oid("intent", "rehearsal-v41-absent")))
ins_head(ow_db, "unit", "ow-used", dict(ow_base, lane="small", used_at=utc(NOW)))
ow_db.commit()
ow_db.close()

def owing():
    rows = fn("sql_units_owing_use", {}, "watch")
    assert rows == sorted(rows, key=lambda r: (r["ended_at"], r["unit_key"])), rows
    return {r["unit_key"]: r["intent_key"] for r in rows}

ow = owing()
assert ow.get("ow-met") == "rehearsal-v41-met" and ow.get("ow-retired") == "rehearsal-v41-retired", ow
assert ow.get("ow-none") == "" and ow.get("ow-absent") == "rehearsal-v41-absent", ow
assert "ow-used" not in ow, ow
apply("check_criterion", "ow-met-check", {"criterion": crit_met, "state": "pass", "evidence": "Rehearsal."})
apply("close_intent", "ow-met-close", {"intent": intent_met, "reason": "Met in the rehearsal."})
apply("retire_intent", "ow-retired-retire", {"intent": intent_ret, "reason": "Retired in the rehearsal."})
ow_after = owing()
assert "ow-met" not in ow_after and "ow-retired" not in ow_after, ow_after
assert ow_after == {k: v for k, v in ow.items() if k not in ("ow-met", "ow-retired")}, (ow, ow_after)
print("v64 kept-rules rehearsal: ok")
PY
